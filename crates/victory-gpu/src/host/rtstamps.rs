//! Diagnostics: how long the card works on each compute dispatch, by its own
//! timestamps (`VICTORY_RT_STAMPS=1`, diagnostics builds; for the ray-tracing port
//! (`crate::port_rt`)). A timestamp goes in front of and behind every
//! dispatch the title records (direct and indirect), and the pair is read
//! back some frames later. The sums are kept by pipeline and by kind: a stage
//! of the ray-tracing structure builder, a program that walks the structures
//! (it reads title memory by address), and the others.
//!
//! What a pair measures: from the moment the work ahead of the first stamp
//! was done to the moment the dispatch's was. Work of other queues that runs
//! at the same time is in it; a dispatch that overlaps the one ahead of it is
//! counted from the end of that one. Sums of many dispatches are the card's
//! time on them to within that.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::Host;

/// Pairs of stamps in the ring: they are read long before they come round.
const PAIRS: usize = 1 << 17;

/// What kind of dispatch a pair is of.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Kind {
    /// A stage of the structure builder.
    Builder,
    /// A program that reads title memory by address (walks the structures).
    Walks,
    /// Any other compute dispatch.
    Other,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Builder => "the structure builder",
            Kind::Walks => "programs that walk the structures",
            Kind::Other => "other dispatches",
        }
    }
}

struct Ring {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// The mapping of `back`: two tick counts a pair.
    data: usize,
    ticks_per_ms: f64,
}

// SAFETY: free-threaded objects, and a mapping read and cleared behind a lock.
unsafe impl Send for Ring {}
// SAFETY: as above.
unsafe impl Sync for Ring {}

static RING: std::sync::OnceLock<Option<Ring>> = std::sync::OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(0);

/// A pair of stamps asked for and not read yet.
struct Pending {
    pair: usize,
    kind: Kind,
    /// The pipeline (its state object's address) and its name.
    pso: usize,
    frame: u64,
    weight: u64,
}

#[derive(Default)]
struct Sums {
    pending: Vec<Pending>,
    names: HashMap<usize, String>,
    /// By kind: dispatches, ticks.
    kinds: HashMap<Kind, (u64, u64)>,
    /// By pipeline: its kind, dispatches, ticks.
    pipelines: HashMap<usize, (Kind, u64, u64)>,
    /// Pairs never written (their list did not run).
    lost: u64,
}

static SUMS: Mutex<Option<Sums>> = Mutex::new(None);

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_STAMPS").is_some_and(|v| v == "1"))
}

fn ring() -> Option<&'static Ring> {
    RING.get_or_init(|| {
        let host = super::host()?;
        host.make_rt_ring(PAIRS)
            .inspect_err(|e| tracing::warn!(error = %e, "no stamps around dispatches"))
            .ok()
    })
    .as_ref()
}

impl Host {
    fn make_rt_ring(&self, pairs: usize) -> windows::core::Result<Ring> {
        // Reject unsupported timestamps before allocating or mapping the ring.
        let frequency = unsafe { self.queue.GetTimestampFrequency()? };
        if frequency == 0 { return Err(windows::core::Error::empty()); }
        // SAFETY: plain object creation; the mapping holds `pairs` pairs.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            self.device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 2 * pairs as u32,
                    NodeMask: 0,
                },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let back = self
                .read_back_buffer(16 * pairs as u64)
                .ok_or_else(windows::core::Error::empty)?;
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data))?;
            std::ptr::write_bytes(data.cast::<u8>(), 0, 16 * pairs);
            Ok(Ring {
                heap,
                back,
                data: data as usize,
                ticks_per_ms: frequency as f64 / 1000.0,
            })
        }
    }
}

/// The first stamp of a dispatch about to be recorded into `list`; the pair's
/// place, for [`after`].
pub(crate) fn before(list: &ID3D12GraphicsCommandList) -> Option<usize> {
    if !on() {
        return None;
    }
    start(list)
}

fn start(list: &ID3D12GraphicsCommandList) -> Option<usize> {
    let ring = ring()?;
    let pair = (NEXT.fetch_add(1, Relaxed) as usize) % PAIRS;
    // SAFETY: an open list; the query is inside the heap.
    unsafe { list.EndQuery(&ring.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * pair as u32) };
    Some(pair)
}

pub(crate) struct Scope<'a>(
    Option<(&'a ID3D12GraphicsCommandList, usize, &'static str, u64)>,
    #[allow(dead_code)] Option<super::tiles::Scope>,
);

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        if let Some((list, pair, label, weight)) = self.0 {
            after_weighted(
                list,
                Some(pair),
                Kind::Other,
                label.as_ptr() as usize,
                label,
                weight,
            );
        }
    }
}

pub(crate) fn port<'a>(
    get: impl FnOnce() -> &'a ID3D12GraphicsCommandList,
    label: &'static str,
) -> Option<Scope<'a>> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let timed =
        *ON.get_or_init(|| std::env::var_os("VICTORY_PORT_TIMES").is_some_and(|v| v == "1"));
    if !timed && !super::tiles::open() {
        return None;
    }
    let list = get();
    let tile = super::tiles::scope(list, label);
    let pair = if timed { start(list) } else { None };
    (pair.is_some() || tile.is_some())
        .then(|| Scope(pair.map(|pair| (list, pair, label, 1)), tile))
}

pub(crate) fn sample<'a>(
    get: impl FnOnce() -> &'a ID3D12GraphicsCommandList,
    label: &'static str,
) -> Option<Scope<'a>> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_PASS_SAMPLE").is_some_and(|v| v == "1")) {
        return None;
    }
    let mut x = SEQ.fetch_add(1, Relaxed);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    if x >> 59 != 0 {
        return None;
    }
    let list = get();
    start(list).map(|pair| Scope(Some((list, pair, label, 32)), None))
}

/// The second stamp of the dispatch just recorded, and its pair read back.
pub(crate) fn after(
    list: &ID3D12GraphicsCommandList,
    pair: Option<usize>,
    kind: Kind,
    pso: usize,
    name: &str,
) {
    after_weighted(list, pair, kind, pso, name, 1);
}

fn after_weighted(
    list: &ID3D12GraphicsCommandList,
    pair: Option<usize>,
    kind: Kind,
    pso: usize,
    name: &str,
    weight: u64,
) {
    let (Some(pair), Some(ring)) = (pair, RING.get().and_then(Option::as_ref)) else {
        return;
    };
    // SAFETY: an open list; queries and destination inside heap and buffer
    // (a read-back buffer is always a copy's destination).
    unsafe {
        list.EndQuery(&ring.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * pair as u32 + 1);
        list.ResolveQueryData(
            &ring.heap,
            D3D12_QUERY_TYPE_TIMESTAMP,
            2 * pair as u32,
            2,
            &ring.back,
            16 * pair as u64,
        );
    }
    let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
    let sums = sums.get_or_insert_with(Default::default);
    if !sums.names.contains_key(&pso) {
        sums.names.insert(pso, name.to_owned());
    }
    sums.pending.push(Pending {
        pair,
        weight,
        kind,
        pso,
        frame: crate::frame::current(),
    });
    if sums.pending.len() % 4096 == 0 {
        read(ring, sums, crate::frame::current());
    }
}

/// Reads the pairs of frames that have run.
fn read(ring: &Ring, sums: &mut Sums, now: u64) {
    let pending = std::mem::take(&mut sums.pending);
    for p in pending {
        if p.frame + 3 > now {
            sums.pending.push(p);
            continue;
        }
        // SAFETY: inside the mapping; the card writes whole words.
        let (start, end) = unsafe {
            let at = (ring.data as *mut u64).add(2 * p.pair);
            (at.read_volatile(), at.add(1).read_volatile())
        };
        if start == 0 || end == 0 {
            if p.frame + 30 > now {
                sums.pending.push(p);
            } else {
                sums.lost += 1;
            }
            continue;
        }
        // SAFETY: as above.
        unsafe {
            let at = (ring.data as *mut u64).add(2 * p.pair);
            at.write_volatile(0);
            at.add(1).write_volatile(0);
        }
        let took = end.saturating_sub(start).saturating_mul(p.weight);
        let k = sums.kinds.entry(p.kind).or_default();
        *k = (k.0 + p.weight, k.1 + took);
        let e = sums.pipelines.entry(p.pso).or_insert((p.kind, 0, 0));
        *e = (e.0, e.1 + p.weight, e.2 + took);
    }
}

/// For the frame-rate line: the sums since the last one, per frame.
pub(crate) fn line(frames: f64) {
    let Some(ring) = RING.get().and_then(Option::as_ref) else {
        return;
    };
    let mut guard = SUMS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(sums) = guard.as_mut() else {
        return;
    };
    read(ring, sums, crate::frame::current());
    let ms = |ticks: u64| ticks as f64 / ring.ticks_per_ms / frames;
    let mut kinds: Vec<String> = [Kind::Builder, Kind::Walks, Kind::Other]
        .iter()
        .map(|k| {
            let (n, t) = sums.kinds.get(k).copied().unwrap_or_default();
            format!("{} {:.1} ms in {:.0}", k.name(), ms(t), n as f64 / frames)
        })
        .collect();
    kinds.push(format!(
        "{:.1} pairs not written",
        sums.lost as f64 / frames
    ));
    tracing::info!(
        "renderer port RT: the card's time on dispatches per frame, by their own stamps (VICTORY_RT_STAMPS=1): {}",
        kinds.join(", ")
    );
    let mut top: Vec<(usize, (Kind, u64, u64))> = sums.pipelines.drain().collect();
    top.sort_unstable_by_key(|(_, (_, _, t))| std::cmp::Reverse(*t));
    for (pso, (kind, n, t)) in top.into_iter().take(12) {
        let name = sums.names.get(&pso).map_or("?", String::as_str);
        tracing::info!(
            "renderer port RT: dispatches by their own stamps per frame: {:.2} ms in {:.1} ({}) {name}",
            ms(t),
            n as f64 / frames,
            kind.name()
        );
    }
    sums.kinds.clear();
    sums.lost = 0;
}


// Mesh timestamps use a separate pool. A slot belongs to a recording until
// its final fence/reset, not to an arbitrary number of elapsed frames.
static MESH_RING: std::sync::OnceLock<Option<Ring>> = std::sync::OnceLock::new();
const MESH_PAIRS: usize = 8192;
const MESH_KEYS: usize = 4096;

#[derive(Default)]
struct MeshCosts {
    next: usize,
    free: Vec<usize>,
    totals: HashMap<String, (u64, u64, u64, u64)>,
    full: u64,
    repeated: u64,
    abandoned: u64,
    invalid: u64,
    key_overflow: u64,
}

static MESH_COSTS: std::sync::OnceLock<Mutex<MeshCosts>> = std::sync::OnceLock::new();

fn mesh_costs() -> &'static Mutex<MeshCosts> {
    MESH_COSTS.get_or_init(|| Mutex::new(MeshCosts::default()))
}

impl MeshCosts {
    fn reserve(&mut self) -> Option<usize> {
        if let Some(pair) = self.free.pop() {
            return Some(pair);
        }
        if self.next == MESH_PAIRS {
            self.full += 1;
            return None;
        }
        let pair = self.next;
        self.next += 1;
        Some(pair)
    }
}

pub(crate) fn mesh_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MESH_COSTS").is_some_and(|v| v == "1"))
}

pub(crate) struct MeshStamp {
    ring: &'static Ring,
    pair: usize,
    key: String,
    indirect: bool,
    requested: u32,
    completed: AtomicU64,
}

impl MeshStamp {
    fn complete(&self) { self.completed.fetch_add(1, Relaxed); }
}

impl Drop for MeshStamp {
    fn drop(&mut self) {
        let mut costs = mesh_costs().lock().unwrap_or_else(|e| e.into_inner());
        match self.completed.load(Relaxed) {
            0 => costs.abandoned += 1,
            1 => {
                // The callback owns this lease through the last execution.
                // Read only when the recording is retired, never by frame age.
                let (start, end) = unsafe {
                    let at = (self.ring.data as *const u64).add(2 * self.pair);
                    (at.read_volatile(), at.add(1).read_volatile())
                };
                if start == 0 || end < start {
                    costs.invalid += 1;
                } else if costs.totals.len() < MESH_KEYS || costs.totals.contains_key(&self.key) {
                    let entry = costs.totals.entry(std::mem::take(&mut self.key)).or_default();
                    entry.0 += 1;
                    entry.1 = entry.1.saturating_add(end - start);
                    entry.2 += u64::from(self.indirect);
                    entry.3 = entry.3.saturating_add(u64::from(self.requested));
                } else {
                    costs.key_overflow += 1;
                }
            }
            // Multiple executions reuse the same query destinations. Their
            // individual intervals cannot be recovered from this recording.
            _ => costs.repeated += 1,
        }
        costs.free.push(self.pair);
    }
}

pub(crate) fn mesh_before(
    list: &super::HostList,
    pipeline: &str,
    shaders: &str,
    indirect: bool,
    requested: u32,
) -> Option<MeshStamp> {
    if !mesh_on() {
        return None;
    }
    let ring = MESH_RING.get_or_init(|| super::host()?.make_rt_ring(MESH_PAIRS)
        .inspect_err(|e| tracing::warn!(error = %e, "mesh timestamps unavailable"))
        .ok()).as_ref()?;
    let pair = mesh_costs().lock().unwrap_or_else(|e| e.into_inner()).reserve()?;
    // The pair is not reused until its old recording has been released.
    unsafe {
        let at = (ring.data as *mut u64).add(2 * pair);
        at.write_volatile(0);
        at.add(1).write_volatile(0);
        list.list.EndQuery(&ring.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * pair as u32);
    }
    Some(MeshStamp {
        ring,
        pair,
        key: format!("{pipeline} {shaders}"),
        indirect,
        requested,
        completed: AtomicU64::new(0),
    })
}

pub(crate) fn mesh_after(list: &super::HostList, stamp: Option<MeshStamp>) {
    let Some(stamp) = stamp else { return };
    unsafe {
        list.list.EndQuery(&stamp.ring.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * stamp.pair as u32 + 1);
        list.list.ResolveQueryData(
            &stamp.ring.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * stamp.pair as u32,
            2, &stamp.ring.back, 16 * stamp.pair as u64,
        );
    }
    // The list keeps the closure (and therefore the slot) until reset/drop.
    list.after_gpu(move || stamp.complete());
}

pub(crate) fn mesh_line() {
    let Some(ring) = MESH_RING.get().and_then(Option::as_ref) else { return };
    let mut costs = mesh_costs().lock().unwrap_or_else(|e| e.into_inner());
    let mut top: Vec<_> = costs.totals.drain().collect();
    if top.is_empty() && costs.full == 0 && costs.repeated == 0 && costs.abandoned == 0 && costs.invalid == 0 && costs.key_overflow == 0 {
        return;
    }
    let (full, repeated, abandoned, invalid, key_overflow) = (costs.full, costs.repeated, costs.abandoned, costs.invalid, costs.key_overflow);
    costs.full = 0;
    costs.repeated = 0;
    costs.abandoned = 0;
    costs.invalid = 0;
    costs.key_overflow = 0;
    drop(costs);
    let total = top.iter().fold(0u64, |sum, (_, (_, ticks, _, _))| sum.saturating_add(*ticks));
    top.sort_unstable_by_key(|(_, (_, ticks, _, _))| std::cmp::Reverse(*ticks));
    tracing::info!(
        retired_gpu_ms = total as f64 / ring.ticks_per_ms,
        pipelines = top.len(), pool_full = full, repeated, abandoned, invalid, key_overflow,
        "mesh cost profile: retired single-execution recordings; aggregate GPU intervals, not frame time"
    );
    for (rank, (key, (calls, ticks, indirect, requested))) in top.into_iter().take(50).enumerate() {
        tracing::info!(
            rank = rank + 1, pipeline = %key, calls, indirect, requested_groups_or_max_commands = requested,
            gpu_ms = ticks as f64 / ring.ticks_per_ms,
            "mesh cost profile"
        );
    }
}

#[cfg(test)]
mod mesh_cost_tests {
    use super::*;
    #[test]
    #[ignore = "requires WARP and VICTORY_MESH_COSTS=1"]
    fn mesh_recording_retirement_exact() {
        assert!(mesh_on());
        let host = super::super::host().expect("WARP device");
        let record = |name: &str| {
            let list = host.new_list().expect("command list");
            let stamp = mesh_before(&list, name, "oracle", false, 1).expect("stamp");
            let pair = stamp.pair;
            mesh_after(&list, Some(stamp));
            list.close();
            (list, pair)
        };
        let (single, pair) = record("single");
        let (abandoned, other) = record("abandoned");
        assert_ne!(pair, other);
        host.execute(&[&single]);
        {
            let costs = mesh_costs().lock().unwrap();
            assert!(!costs.free.contains(&pair));
            assert!(!costs.free.contains(&other));
            assert!(costs.totals.is_empty());
        }
        abandoned.reset();
        single.reset();
        {
            let costs = mesh_costs().lock().unwrap();
            assert_eq!(costs.abandoned, 1);
            assert_eq!(costs.invalid, 0);
            assert_eq!(costs.totals.get("single oracle").unwrap().0, 1);
            assert!(costs.free.contains(&pair));
            assert!(costs.free.contains(&other));
        }
        let (repeat, reused) = record("repeat");
        assert_eq!(reused, pair);
        host.execute(&[&repeat]);
        host.execute(&[&repeat]);
        assert!(!mesh_costs().lock().unwrap().free.contains(&reused));
        repeat.reset();
        {
            let costs = mesh_costs().lock().unwrap();
            assert_eq!(costs.repeated, 1);
            assert!(costs.free.contains(&reused));
            assert!(!costs.totals.contains_key("repeat oracle"));
        }
        println!("MESH_RETIREMENT_EXACT single=1 abandoned=1 repeated=1 reused=1");
    }

    #[test]
    #[ignore = "paired WARP timestamp recording and retirement cost"]
    fn mesh_timestamp_paired_cost() {
        use std::{hint::black_box,time::Instant};
        assert!(mesh_on());
        let host=super::super::host().expect("WARP");
        const CALLS: usize=128;
        let run=|enabled:bool| {
            let list=host.new_list().expect("command list");
            let start=Instant::now();
            for i in 0..CALLS {
                let stamp=if black_box(enabled) { mesh_before(&list,"paired","oracle",i%2==0,3) } else {None};
                assert_eq!(stamp.is_some(),enabled);
                mesh_after(&list,stamp);
            }
            list.close();
            let record_ns=start.elapsed().as_nanos();
            host.execute(&[&list]);
            let execute_ns=start.elapsed().as_nanos();
            list.reset();
            let retire_ns=start.elapsed().as_nanos();
            let mut costs=mesh_costs().lock().unwrap();
            let entry=costs.totals.remove("paired oracle");
            if enabled {
                let (calls,_,indirect,requested)=entry.expect("retired report");
                assert_eq!((calls,indirect,requested),(CALLS as u64,CALLS as u64/2,CALLS as u64*3));
            } else { assert!(entry.is_none()); }
            assert_eq!(costs.invalid,0);
            assert_eq!(costs.full,0);
            assert_eq!(costs.abandoned,0);
            assert_eq!(costs.repeated,0);
            assert_eq!(costs.free.len(),costs.next);
            (record_ns,execute_ns,retire_ns)
        };
        run(false);run(true);
        for block in 0..8 {
            let order=if block%2==0 {[false,true,true,false]} else {[true,false,false,true]};
            for (position,enabled) in order.into_iter().enumerate() {
                let (record_ns,execute_ns,retire_ns)=run(enabled);
                println!("MESH_PROFILE_COST block={block} position={position} enabled={enabled} calls={CALLS} record_ns={record_ns} execute_ns={execute_ns} retire_ns={retire_ns} oracle=exact");
            }
        }
    }

    #[test]
    #[ignore = "process-local disabled profiler"]
    fn mesh_timestamp_disabled_cost() {
        use std::{hint::black_box,time::Instant};
        assert!(!mesh_on());
        let host=super::super::host().expect("WARP");
        let list=host.new_list().expect("command list");
        for block in 0..8 {
            let order=if block%2==0 {[false,true,true,false]} else {[true,false,false,true]};
            for (position,check) in order.into_iter().enumerate() {
                let start=Instant::now();
                for _ in 0..1_000_000 {
                    if black_box(check) {
                        let stamp=if mesh_on() {mesh_before(&list,"disabled","oracle",false,1)} else {None};
                        mesh_after(&list,black_box(stamp));
                    } else {black_box(());}
                }
                println!("MESH_DISABLED_COST block={block} position={position} check={check} rounds=1000000 ns={} oracle=exact",start.elapsed().as_nanos());
            }
        }
        assert!(MESH_RING.get().is_none());
        assert!(MESH_COSTS.get().is_none());
        list.close();
    }

    #[test]
    fn bounded_slot_pool_reuses_only_released_pairs() {
        let mut costs = MeshCosts::default();
        for pair in 0..MESH_PAIRS {
            assert_eq!(costs.reserve(), Some(pair));
        }
        assert_eq!(costs.reserve(), None);
        costs.free.push(23);
        assert_eq!(costs.reserve(), Some(23));
        assert_eq!(costs.reserve(), None);
        assert_eq!(costs.full, 2);
    }
}
