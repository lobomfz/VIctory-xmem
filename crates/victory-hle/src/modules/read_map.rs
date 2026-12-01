//! Learns which parts of the game's files the title streams, and reads them
//! into the host's file cache before the title asks again, so a slow disk
//! (a hard drive above all) is read in long sweeps while the title is quiet
//! rather than in scattered reads while it waits.
//!
//! Nothing is picked by hand: every file read through DirectStorage is
//! noted in 1 MiB pieces: the order the title first reads them in, how many
//! bytes of each it read, in how many sessions, and which burst of reads it
//! came in. A burst (reads with no pause over 1.5 s, at most 256 pieces) is
//! a group: what the title loads together, such as one part of the world.
//! The map is kept between sessions (`VICTORY_READ_MAP`, a file; unset
//! turns all of this off).
//!
//! While playing, a worker reads, in this order:
//! 1. the rest of every group the title has just started reading (the
//!    latest first), whatever order it comes back to them in;
//! 2. ahead on the previous session's path: when the title reads what the
//!    previous session read at place `p`, the places after `p`;
//! 3. the most used pieces of every session (sessions times bytes).
//!
//! It only reads while no title read is waiting or running, a batch at a
//! time, the batch sorted by place on disk.
//!
//! A player's own map is the one kept and saved. Until there is one, the
//! map shipped with the emulator (`VICTORY_READ_MAP_DEFAULT`, learned the
//! same way and kept in the repo as `config/read-map.txt`) is read from
//! instead, and the player's own map starts from it.
//!
//! `VICTORY_PREFETCH_MB` caps what one session reads ahead (default 40960).
//! Every minute the log says how the title's first reads of pieces went:
//! already read ahead, known but not read yet, or new.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const CHUNK: u64 = 1 << 20;
/// How far, in pieces, the worker reads ahead on the previous path during play.
const LEAD: usize = 3072;
/// How far, in pieces, the worker pre-warms from the start of the previous path
/// right after boot (before the title's heavy streaming begins).
const BOOT_LEAD: usize = 4096;
/// Pieces in one offset-sorted batch (larger batches coalesce more sequential
/// HDD runs per file).
const BATCH: usize = 128;
/// How long the title's reads must have been quiet before we read freely.
const QUIET: Duration = Duration::from_millis(15);
/// Maximum time the prefetcher may be starved by continuous title reads
/// (e.g. loading screens) before sneaking in one sorted sequential run.
const STARVE_MS: u64 = 250;
/// Full sessions (see `FULL_SESSION_MS`) a piece may go unread before it
/// leaves the map.
const FORGET_AFTER: u32 = 8;
const SAVE_EVERY: Duration = Duration::from_secs(180);
/// A session shorter than this (a boot to test something, then quit) adds
/// what it read but does not age the rest or replace the previous path:
/// otherwise a few quick restarts make the path "the boot" and forget the
/// world the long sessions learned.
const FULL_SESSION_MS: u64 = 10 * 60 * 1000;
/// A pause in first reads this long ends a group.
const GROUP_GAP_MS: u32 = 1500;
const GROUP_MOST: usize = 256;
/// Keep at most this many recently triggered groups queued (drops stale ones on fast travel).
const MAX_WANTED_GROUPS: usize = 8;
/// Skip one-off tiny reads (< 64 KiB, 1 session) in tier-3 background prefetch.
const SPARSE_MIN_BYTES: u32 = 64 * 1024;
const NO_GROUP: u32 = u32::MAX;

type Piece = (u16, u32);

#[derive(Clone, Copy)]
struct Past {
    uses: u32,
    age: u32,
    group: u32,
    bytes: u32,
}

/// How the title's first reads of pieces went.
#[derive(Default)]
struct Tally {
    ours: u64,
    ours_ms: f64,
    known: u64,
    known_ms: f64,
    new: u64,
    new_ms: f64,
}

struct Map {
    names: Vec<Box<str>>,
    ids: HashMap<Box<str>, u16>,
    /// This session: pieces in first-read order, when (ms since start).
    order: Vec<(Piece, u32)>,
    /// This session: bytes read of each piece.
    seen: HashMap<Piece, u32>,
    /// The previous session's path, and where each piece is on it.
    path: Vec<Piece>,
    on_path: HashMap<Piece, usize>,
    /// Every piece the map knows.
    past: HashMap<Piece, Past>,
    /// Pieces of each group, in their first-read order.
    groups: HashMap<u32, Vec<Piece>>,
    /// Groups to read, latest first, with how far each is read.
    wanted: VecDeque<(u32, usize)>,
    queued: HashSet<u32>,
    /// The most used pieces, most first (built at load).
    most_used: Vec<Piece>,
    /// Read by the title or by us this session; and by us.
    cached: HashSet<Piece>,
    ours: HashSet<Piece>,
    /// Furthest place on `path` the title has reached; next place to read.
    reached: usize,
    next_on_path: usize,
    next_most_used: usize,
    tally: Tally,
    dirty: bool,
}

struct ReadMap {
    file: String,
    budget: u64,
    map: Mutex<Map>,
    wake: Condvar,
}

/// Title reads in flight, when the last one ended (ms since start), and
/// total bytes prefetched by the background worker (lock-free).
static READING: AtomicI64 = AtomicI64::new(0);
static LAST_READ: AtomicU64 = AtomicU64::new(0);
static READ_AHEAD_BYTES: AtomicU64 = AtomicU64::new(0);

fn since_start() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn lock(rm: &ReadMap) -> std::sync::MutexGuard<'_, Map> {
    rm.map.lock().unwrap_or_else(|e| e.into_inner())
}

fn get() -> Option<&'static ReadMap> {
    static MAP: OnceLock<Option<ReadMap>> = OnceLock::new();
    MAP.get_or_init(|| {
        let file = std::env::var("VICTORY_READ_MAP").ok().filter(|f| !f.is_empty())?;
        let budget = std::env::var("VICTORY_PREFETCH_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(40960)
            << 20;
        let (map, from) = match load(&file) {
            Some(map) => (map, file.clone()),
            None => match std::env::var("VICTORY_READ_MAP_DEFAULT").ok().filter(|f| !f.is_empty()) {
                Some(default) => (load(&default).unwrap_or_else(empty), default),
                None => (empty(), file.clone()),
            },
        };
        tracing::info!(
            file = from,
            pieces = map.past.len(),
            groups = map.groups.len(),
            path = map.path.len(),
            budget_mb = budget >> 20,
            "read map: loaded"
        );
        victory_gpu::read_map_loaded(map.past.len() as u64);
        Some(ReadMap { file, budget, map: Mutex::new(map), wake: Condvar::new() })
    })
    .as_ref()
}

/// The map starts its worker; called once DirectStorage is in use.
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let Some(rm) = get() else { return };
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("read ahead".into())
            .spawn(move || worker(rm));
    });
}

/// A number for a file's title path, for [`read`].
pub(crate) fn file_id(name: &str) -> u16 {
    let Some(rm) = get() else { return 0 };
    id_of(&mut lock(rm), name)
}

fn id_of(m: &mut Map, name: &str) -> u16 {
    if let Some(&id) = m.ids.get(name) {
        return id;
    }
    let id = m.names.len() as u16;
    m.names.push(name.into());
    m.ids.insert(name.into(), id);
    id
}

/// A title read starts.
pub(crate) fn reading() {
    READING.fetch_add(1, Ordering::Relaxed);
}

/// A title read of `len` bytes at `offset` of file `id` ended, after `took`.
pub(crate) fn read(id: u16, offset: u64, len: usize, ok: bool, took: Duration) {
    READING.fetch_sub(1, Ordering::Relaxed);
    let now = since_start();
    LAST_READ.store(now, Ordering::Relaxed);
    let Some(rm) = get() else { return };
    if !ok || len == 0 {
        return;
    }
    let ms = took.as_secs_f64() * 1e3;
    let mut m = lock(rm);
    let m = &mut *m;
    let end = offset + len as u64;
    let (first, last) = (offset / CHUNK, (end - 1) / CHUNK);
    // The read counts once in the tally, as its first new piece went.
    let mut counted = false;
    for c in first..=last {
        let piece = (id, c as u32);
        let bytes = (end.min((c + 1) * CHUNK) - offset.max(c * CHUNK)) as u32;
        match m.seen.get_mut(&piece) {
            Some(b) => *b = (*b + bytes).min(CHUNK as u32),
            None => {
                m.seen.insert(piece, bytes);
                m.order.push((piece, now as u32));
                m.dirty = true;
                if !counted {
                    counted = true;
                    let us = took.as_micros() as u64;
                    let total_pieces = (m.past.len() + m.seen.len()) as u64;
                    let t = &mut m.tally;
                    if m.ours.contains(&piece) {
                        t.ours += 1;
                        t.ours_ms += ms;
                        victory_gpu::read_map_hit(us, total_pieces);
                    } else if m.past.contains_key(&piece) {
                        t.known += 1;
                        t.known_ms += ms;
                        victory_gpu::read_map_miss(us, total_pieces);
                    } else {
                        t.new += 1;
                        t.new_ms += ms;
                        victory_gpu::read_map_miss(us, total_pieces);
                    }
                }
            }
        }
        m.cached.insert(piece);
        let mut wake = false;
        if let Some(past) = m.past.get(&piece) {
            if past.group != NO_GROUP && m.queued.insert(past.group) {
                m.wanted.push_front((past.group, 0));
                while m.wanted.len() > MAX_WANTED_GROUPS {
                    m.wanted.pop_back();
                }
                wake = true;
            }
        }
        if let Some(&p) = m.on_path.get(&piece) {
            if p + 1 > m.reached {
                m.reached = p + 1;
                m.next_on_path = m.next_on_path.max(m.reached);
                wake = true;
            }
        }
        if wake {
            rm.wake.notify_one();
        }
    }
}

fn quiet() -> bool {
    READING.load(Ordering::Relaxed) <= 0
        && since_start().saturating_sub(LAST_READ.load(Ordering::Relaxed)) >= QUIET.as_millis() as u64
}

/// The next batch to read: wanted groups, then ahead on the path, then the
/// most used.
fn next_batch(m: &mut Map) -> Vec<Piece> {
    let mut batch = Vec::with_capacity(BATCH);
    while batch.len() < BATCH {
        let Some((group, at)) = m.wanted.front_mut() else { break };
        let Some(pieces) = m.groups.get(&*group) else {
            m.wanted.pop_front();
            continue;
        };
        if *at >= pieces.len() {
            m.wanted.pop_front();
            continue;
        }
        let piece = pieces[*at];
        *at += 1;
        if m.cached.insert(piece) {
            batch.push(piece);
        }
    }
    let until = (m.reached + LEAD).max(BOOT_LEAD).min(m.path.len());
    while batch.len() < BATCH && m.next_on_path < until {
        let piece = m.path[m.next_on_path];
        m.next_on_path += 1;
        if m.cached.insert(piece) {
            batch.push(piece);
        }
    }
    if batch.is_empty() {
        while batch.len() < BATCH && m.next_most_used < m.most_used.len() {
            let piece = m.most_used[m.next_most_used];
            m.next_most_used += 1;
            if m.cached.insert(piece) {
                batch.push(piece);
            }
        }
    }
    m.ours.extend(batch.iter().copied());
    batch.sort_unstable();
    batch
}

fn report(m: &mut Map, spent: Duration) {
    let t = std::mem::take(&mut m.tally);
    let avg = |ms: f64, n: u64| if n == 0 { 0.0 } else { (ms / n as f64) as f32 };
    tracing::info!(
        first_reads_read_ahead = t.ours,
        ms_read_ahead = avg(t.ours_ms, t.ours),
        first_reads_known_not_yet = t.known,
        ms_known = avg(t.known_ms, t.known),
        first_reads_new = t.new,
        ms_new = avg(t.new_ms, t.new),
        read_ahead_mb = READ_AHEAD_BYTES.load(Ordering::Relaxed) >> 20,
        groups_waiting = m.wanted.len(),
        path_reached = m.reached,
        path = m.path.len(),
        most_used_done = m.next_most_used,
        reading_secs = spent.as_secs_f32(),
        "read map: last minute"
    );
}

fn worker(rm: &'static ReadMap) {
    let mut handles: HashMap<u16, Option<std::fs::File>> = HashMap::new();
    let mut names: Vec<Box<str>> = Vec::new();
    let mut buffer = vec![0u8; (8 * CHUNK) as usize];
    let mut saved = Instant::now();
    let mut reported = Instant::now();
    let mut batch: Vec<Piece> = Vec::new();
    let mut spent = Duration::ZERO;
    let mut last_work = Instant::now();
    loop {
        if saved.elapsed() >= SAVE_EVERY {
            save(rm);
            saved = Instant::now();
        }
        if reported.elapsed() >= Duration::from_secs(60) {
            report(&mut lock(rm), spent);
            reported = Instant::now();
        }
        if batch.is_empty() {
            let mut m = lock(rm);
            if READ_AHEAD_BYTES.load(Ordering::Relaxed) < rm.budget {
                batch = next_batch(&mut m);
                if names.len() < m.names.len() {
                    names.extend(m.names[names.len()..].iter().cloned());
                }
            }
            if batch.is_empty() {
                let _ = rm.wake.wait_timeout(m, Duration::from_secs(5));
                continue;
            }
        }
        let starved = last_work.elapsed() >= Duration::from_millis(STARVE_MS);
        if !quiet() && !starved {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        // Runs of neighbouring pieces of one file, one read each, while
        // the title stays quiet (or one sequential run when starved during
        // continuous loading). Zero mutex locking during disk I/O.
        let started = Instant::now();
        let mut i = 0;
        let mut ra_bytes = READ_AHEAD_BYTES.load(Ordering::Relaxed);
        victory_gpu::read_map_prefetch(ra_bytes, spent.as_millis() as u64, true);
        while i < batch.len() && (quiet() || (starved && i == 0)) {
            let (id, first) = batch[i];
            let mut n = 1;
            while i + n < batch.len() && n < 8 && batch[i + n] == (id, first + n as u32) {
                n += 1;
            }
            let name = &names[id as usize];
            let file = handles.entry(id).or_insert_with(|| open(name));
            let mut got = 0;
            if let Some(file) = file {
                use std::os::windows::fs::FileExt;
                let want = n * CHUNK as usize;
                while got < want {
                    match file.seek_read(&mut buffer[got..want], first as u64 * CHUNK + got as u64) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => got += k,
                    }
                }
            }
            ra_bytes = READ_AHEAD_BYTES.fetch_add(got as u64, Ordering::Relaxed) + got as u64;
            victory_gpu::read_map_prefetch(
                ra_bytes,
                (spent + started.elapsed()).as_millis() as u64,
                true,
            );
            i += n;
        }
        spent += started.elapsed();
        last_work = Instant::now();
        victory_gpu::read_map_prefetch(ra_bytes, spent.as_millis() as u64, false);
        // What the title's reads cut off is read next time round.
        batch.drain(..i);
    }
}

fn open(name: &str) -> Option<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let handle =
        super::files::CreateFileW(wide.as_ptr(), 0x8000_0000, 1, std::ptr::null(), 3, 0, std::ptr::null_mut());
    if handle as isize == -1 {
        tracing::debug!(name, "read map: a file could not be opened");
        return None;
    }
    // SAFETY: a handle just opened, ours alone.
    Some(unsafe { std::fs::File::from_raw_handle(handle as _) })
}

fn empty() -> Map {
    Map {
        names: Vec::new(),
        ids: HashMap::new(),
        order: Vec::new(),
        seen: HashMap::new(),
        path: Vec::new(),
        on_path: HashMap::new(),
        past: HashMap::new(),
        groups: HashMap::new(),
        wanted: VecDeque::new(),
        queued: HashSet::new(),
        most_used: Vec::new(),
        cached: HashSet::new(),
        ours: HashSet::new(),
        reached: 0,
        next_on_path: 0,
        next_most_used: 0,
        tally: Tally::default(),
        dirty: false,
    }
}

/// Text, one line each: `F id name`, then `C id piece uses age group bytes`
/// in the order of the last session's path, then the rest (older maps
/// have no group or bytes). `None` when there is no such file or it holds
/// no pieces.
fn load(file: &str) -> Option<Map> {
    let mut m = empty();
    let text = std::fs::read_to_string(file).ok()?;
    let mut ids: HashMap<u32, u16> = HashMap::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("F ") {
            let Some((old, name)) = rest.split_once(' ') else { continue };
            let Ok(old) = old.parse::<u32>() else { continue };
            let id = id_of(&mut m, name);
            ids.insert(old, id);
        } else if let Some(rest) = line.strip_prefix("C ") {
            let v: Vec<u32> = rest.split(' ').map_while(|x| x.parse().ok()).collect();
            if v.len() < 4 {
                continue;
            }
            let Some(&id) = ids.get(&v[0]) else { continue };
            let piece = (id, v[1]);
            let past = Past {
                uses: v[2],
                age: v[3],
                group: v.get(4).copied().unwrap_or(NO_GROUP),
                bytes: v.get(5).copied().unwrap_or(CHUNK as u32),
            };
            if m.past.insert(piece, past).is_some() {
                continue;
            }
            if past.group != NO_GROUP {
                m.groups.entry(past.group).or_default().push(piece);
            }
            if past.age == 0 {
                m.on_path.insert(piece, m.path.len());
                m.path.push(piece);
            }
        }
    }
    // Recency-decayed expected-value score: pieces read across multiple
    // sessions, recently, and with high byte density rank highest; skip
    // one-off sparse reads (< 64 KiB, 1 session) in background prefetch.
    let mut most: Vec<(Piece, Past)> = m
        .past
        .iter()
        .filter(|(_, v)| v.uses > 1 || v.bytes >= SPARSE_MIN_BYTES)
        .map(|(&p, &v)| (p, v))
        .collect();
    most.sort_unstable_by_key(|(p, v)| {
        let score = (v.uses as u64 * v.bytes as u64 * 16) / (16 + v.age as u64 * 8);
        (std::cmp::Reverse(score), v.age, *p)
    });
    m.most_used = most.into_iter().map(|(p, _)| p).collect();
    (!m.past.is_empty()).then_some(m)
}

fn save(rm: &ReadMap) {
    // Snapshot compact data under the lock, then release before sorting &
    // formatting so title DirectStorage reads are never stalled by saves.
    let (names, order_rows, mut rest) = {
        let mut m = lock(rm);
        if !m.dirty {
            return;
        }
        m.dirty = false;
        let names = m.names.clone();
        let order_rows: Vec<(Piece, u32, u32, u32)> = m
            .order
            .iter()
            .map(|&(piece, at)| {
                let uses = m.past.get(&piece).map_or(0, |p| p.uses) + 1;
                let bytes = m.seen[&piece];
                (piece, at, uses, bytes)
            })
            .collect();
        let rest: Vec<(Piece, Past)> = m
            .past
            .iter()
            .filter(|(p, v)| !m.seen.contains_key(*p) && v.age < FORGET_AFTER)
            .map(|(&p, &v)| (p, v))
            .collect();
        (names, order_rows, rest)
    };
    let mut out = String::with_capacity(40 * (order_rows.len() + rest.len()) + 4096);
    use std::fmt::Write;
    for (id, name) in names.iter().enumerate() {
        let _ = writeln!(out, "F {id} {name}");
    }
    // This session's bursts are groups 0..; older groups follow,
    // numbered anew.
    let (mut group, mut size, mut last) = (0u32, 0usize, None::<u32>);
    for &(piece, at, uses, bytes) in &order_rows {
        if last.is_some_and(|l| at.saturating_sub(l) > GROUP_GAP_MS) || size == GROUP_MOST {
            group += 1;
            size = 0;
        }
        size += 1;
        last = Some(at);
        let _ = writeln!(out, "C {} {} {uses} 0 {group} {bytes}", piece.0, piece.1);
    }
    let aging = u32::from(since_start() >= FULL_SESSION_MS);
    let mut renumbered: HashMap<u32, u32> = HashMap::new();
    rest.sort_unstable_by_key(|(p, v)| (v.age, v.group, *p));
    for (piece, v) in rest {
        let g = if v.group == NO_GROUP {
            NO_GROUP
        } else {
            let next = group + 1 + renumbered.len() as u32;
            *renumbered.entry(v.group).or_insert(next)
        };
        let _ = writeln!(
            out,
            "C {} {} {} {} {g} {}",
            piece.0,
            piece.1,
            v.uses,
            v.age + aging,
            v.bytes
        );
    }
    let temp = format!("{}.new", rm.file);
    if std::fs::write(&temp, out).and_then(|()| std::fs::rename(&temp, &rm.file)).is_err() {
        tracing::warn!(file = rm.file, "read map: could not be saved");
    }
}
