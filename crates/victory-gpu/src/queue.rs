//! Command queues. What the title gives a queue (submissions, signals,
//! waits, presents, page mappings) goes into the line of a thread of ours
//! ([`behind`]), which sends it to the host GPU in the title's order.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUEUE, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

#[cfg(windows)]
mod behind;

const QUEUE_IIDS: [Iid; 4] = [
    guid(
        0x0ec870a6,
        0x5d7e,
        0x4c22,
        [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDesc {
    kind: u32,
    priority: i32,
    flags: u32,
    nodes: u32,
}

/// The title reads the list type right after the header.
#[repr(C)]
struct Queue {
    object: Object,
    kind: u32,
    desc: QueueDesc,
}
const _: () = assert!(std::mem::offset_of!(Queue, kind) == 0x10);

/// Before a submission of ours that is waited for, or a wait for flights by
/// a thread of the title's: what the title gave its queues before goes to the
/// card first ([`behind`]).
#[cfg(windows)]
pub(crate) fn before_sync() {
    behind::drain();
}

/// Something a queue may stand at in the line moved: a fence, a memory
/// value, a list translated ([`crate::list::thin`]).
#[cfg(windows)]
pub(crate) fn line_moved() {
    behind::wake();
}

/// This thread does work the line waits for: it does not wait for the line.
#[cfg(windows)]
pub(crate) fn no_drain_here() {
    behind::no_drain_here();
}

/// Submissions the title made that the host has not begun ([`behind`]).
#[cfg(windows)]
pub(crate) fn queued() -> u64 {
    behind::queued()
}

/// For the frame-rate line.
#[cfg(windows)]
pub(crate) fn behind_line(frames: f64) {
    crate::list::thin::line(frames);
    behind::line(frames);
}

/// Whether a queue may pass `wait`: memory holds the value, or it will once
/// the submissions in the air have run (`crate::host::late_met`).
#[cfg(windows)]
fn value_met(wait: &crate::list::ValueWait) -> bool {
    wait.met() || crate::host::late_met(wait)
}

fn queue<'a>(this: This) -> &'a Queue {
    // SAFETY: called from queue methods only.
    unsafe { &*this.cast::<Queue>() }
}

pub(crate) extern "system" fn create(
    _: This,
    desc: *const QueueDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "command queue");
    let queue = Box::new(Queue {
        object: if crate::device::newer() {
            Object::new(&NEWER_FUNCTIONS)
        } else {
            Object::new(&FUNCTIONS)
        },
        kind: desc.kind,
        desc,
    });
    object::hand_out(QUEUE, queue, iid, &QUEUE_IIDS, out)
}

/// The console's queue description: an engine or pipe and a queue on it
/// in place of PC's priority and node mask.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDescX {
    kind: u32,
    flags: u32,
    engine_or_pipe: u32,
    queue: u32,
}

/// Device method `CreateCommandQueueX`. The host picks engines itself, so
/// the queue is created as on PC.
pub(crate) extern "system" fn create_x(
    this: This,
    desc: *const QueueDescX,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&x) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(desc = ?x, "console command queue");
    let desc = QueueDesc {
        kind: x.kind,
        priority: 0,
        flags: x.flags,
        nodes: 1,
    };
    create(this, &desc, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUEUE,
        iid,
        object::is(iid, &QUEUE_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Queue>(this)
}

/// A submission: into the line, behind what the queue was given before it
/// ([`behind::submit`]).
extern "system" fn execute(this: This, count: u32, lists: *const This) {
    if lists.is_null() {
        return;
    }
    let _called = crate::timeline::span("the title's ExecuteCommandLists");
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::timeline::title_thread();
    #[cfg(windows)]
    if crate::host::host().is_some() {
        // SAFETY: the title passes `count` lists.
        let lists = unsafe { std::slice::from_raw_parts(lists, count as usize) };
        behind::submit(this, lists);
        return;
    }
    let _ = this;
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::warn!(count, "command lists submitted; no host GPU runs them");
    }
}

/// The start of a present plane: frame token, then the plane's resources.
#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const This,
}
/// Retail PresentX adds source-rectangle and destination pointers, a color
/// space and seven option words after the common prefix. Older callers pass
/// only the prefix for single-plane presents.
#[cfg(windows)]
#[repr(C)]
struct RetailPlane {
    prefix: Plane,
    source_rects: *const (),
    destination: *const (),
    color_space: u32,
    options: [u32; 7],
}
#[cfg(windows)]
const _: () = assert!(size_of::<RetailPlane>() == 72);

/// Says once that the title presents more than one plane and what the second
/// one is (it is shown over the first).
#[cfg(windows)]
fn planes_seen(planes: u32, parameters: *const Plane) {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        let second = overlay_resource(parameters);
        tracing::info!(
            planes,
            second = ?second,
            second_known = second.is_some_and(|r| crate::resource::host_resource(r).is_some()),
            "the title presents more than one plane"
        );
    }
}

#[cfg(windows)]
fn overlay_resource(parameters: *const Plane) -> Option<This> {
    // Read only the second prefix at the 72-byte retail PresentX stride. A
    // caller using a different layout can still present its base plane safely.
    let second = parameters
        .cast::<RetailPlane>()
        .wrapping_add(1)
        .cast::<u8>();
    let mut prefix = [0; size_of::<Plane>()];
    if !crate::host::read_into(second, &mut prefix) {
        return None;
    }
    // SAFETY: the prefix has the C layout above and its bytes were copied.
    let plane = unsafe { prefix.as_ptr().cast::<Plane>().read_unaligned() };
    let mut pointer = [0; size_of::<This>()];
    if plane.count == 0
        || plane.resources.is_null()
        || !crate::host::read_into(plane.resources.cast(), &mut pointer)
    {
        return None;
    }
    let resource = usize::from_ne_bytes(pointer) as This;
    crate::resource::is_resource(resource).then_some(resource)
}
/// Submission tagged with the frame it belongs to `(count, lists, frame
/// token, flags)`; frames are paced elsewhere, so it runs as a plain one.
extern "system" fn execute_x(this: This, count: u32, lists: *const This, _token: u64, _flags: u32) {
    execute(this, count, lists);
}
/// Signal with sync settings for the top and bottom of the pipe: a plain
/// signal, behind what the queue was given before it.
extern "system" fn signal2_x(
    this: This,
    fence: This,
    value: u64,
    _bottom: *const u8,
    _top: *const u8,
) -> HRESULT {
    signal(this, fence, value)
}
/// Markers and events only matter to profilers.
extern "system" fn marker(_: This) {}
extern "system" fn signal(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _called = crate::timeline::span("the title's queue Signal");
    #[cfg(windows)]
    {
        behind::signal(this, fence, value);
        S_OK
    }
    #[cfg(not(windows))]
    {
        let _ = this;
        crate::fence::signal(fence, value)
    }
}
/// From here on the queue runs nothing it is given until `fence` reaches
/// `value`: how the console orders work between queues (the title's
/// compute queue waits for the depth the graphics queue draws). The wait
/// goes into the line ([`behind::wait`]): what the queue is given next
/// stays behind it until a signal or a list's bottom-of-pipe write gets
/// the fence there.
extern "system" fn wait(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _called = crate::timeline::span("the title's queue Wait");
    #[cfg(windows)]
    {
        let now = crate::fence::completed(fence);
        // Whether the title uses this at all (the first calls).
        {
            static CALLS: AtomicU64 = AtomicU64::new(0);
            if CALLS.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::info!(
                    kind = queue(this).kind,
                    now,
                    value,
                    "a queue is told to wait for a fence"
                );
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || {
            format!(
                "WAIT queue kind {} for fence {fence:?} value {value} (now {now})",
                queue(this).kind
            )
        });
        behind::wait(this, fence, value);
    }
    #[cfg(not(windows))]
    let _ = (this, value);
    S_OK
}
/// Ticks per second of GPU timestamps (see [`Written::GpuTimestamp`]).
extern "system" fn timestamp_frequency(_: This, out: *mut u64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    unsafe { out.write(TIMESTAMP_FREQUENCY) };
    S_OK
}
const TIMESTAMP_FREQUENCY: u64 = 100_000_000;

/// What a list's bottom-of-pipe write stores when the list has run.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Written {
    Value(u64),
    /// A native binary query result, resolved after GPU completion.
    #[cfg(windows)]
    NativeBinary(u64),
    /// The GPU clock: [`TIMESTAMP_FREQUENCY`] ticks per second since the
    /// process started (our GPU work is done on the CPU's timeline).
    GpuTimestamp,
    /// The CPU's performance counter.
    SystemTimestamp,
}

impl Written {
    /// Stores the low `bytes` (4 or 8) of the value at `at`.
    pub(crate) fn write(self, at: *mut u8, bytes: usize) {
        let value = match self {
            Written::Value(v) => v,
            #[cfg(windows)]
            Written::NativeBinary(token)=>crate::query::guest::value(token),
            Written::GpuTimestamp => {
                static START: std::sync::OnceLock<crate::clock::Instant> =
                    std::sync::OnceLock::new();
                let elapsed = START.get_or_init(crate::clock::Instant::now).elapsed();
                let now =
                    (elapsed.as_nanos() / (1_000_000_000 / u128::from(TIMESTAMP_FREQUENCY))) as u64;
                #[cfg(all(windows, feature = "diagnostics"))]
                crate::host::spans::stamped(at as usize, now);
                stamp(now, at as usize)
            }
            Written::SystemTimestamp => system_timestamp(),
        };
        #[cfg(all(windows, feature = "diagnostics"))]
        crate::timeline::told("written when its list had run", at as usize, value);
        // SAFETY: the title names writable GPU memory (unified with ours).
        unsafe {
            if bytes == 4 {
                at.cast::<u32>().write_unaligned(value as u32);
            } else {
                at.cast::<u64>().write_unaligned(value);
            }
        }
    }
}

/// The timestamp written at `at` when the clock says `now`. The title asks
/// for four GPU timestamps a frame, in pairs of 16 bytes, the start in the
/// second eight and the end in the first; a start is never 0.
fn stamp(now: u64, at: usize) -> u64 {
    if at & 8 != 0 { now.max(1) } else { now }
}

fn system_timestamp() -> u64 {
    #[cfg(windows)]
    {
        let mut count = 0;
        // SAFETY: a valid out pointer.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut count) };
        count as u64
    }
    #[cfg(not(windows))]
    0
}

/// Frames presented so far.
static FRAMES: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
pub(crate) fn presented() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

/// Shows the first plane's first resource in our window.
///
/// shortcut: one plane, no scaling or placement, the source expected in
/// the common state.
extern "system" fn present(
    this: This,
    planes: u32,
    plane_parameters: *const Plane,
    _parameters: *const u8,
) -> HRESULT {
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::copystat::present_begins();
    let called = crate::timeline::span("the title's Present");
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::timeline::title_thread();
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if frame.is_power_of_two() {
        let (draws, dispatches) = crate::list::take_counts();
        #[cfg(windows)]
        let (drawn, dispatched) = {
            static DRAWN: AtomicU64 = AtomicU64::new(0);
            static DISPATCHED: AtomicU64 = AtomicU64::new(0);
            let since = |last: &AtomicU64, now: u64| now - last.swap(now, Ordering::Relaxed);
            (
                since(&DRAWN, crate::draw::drawn()),
                since(&DISPATCHED, crate::draw::dispatched()),
            )
        };
        #[cfg(not(windows))]
        let (drawn, dispatched) = (0, 0);
        tracing::info!(
            frame,
            draws,
            drawn,
            dispatches,
            dispatched,
            "frame presented (since the last line: draws and dispatches, and those run on the host)"
        );
        #[cfg(windows)]
        if frame >= 256 {
            let (hits, misses) = crate::shader_cache::counts();
            tracing::info!(hits, misses, "shaders from the cache and translated so far");
        }
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    {
        crate::capture::frame_drew(frame, crate::draw::drawn());
        if crate::capture::listed(frame) {
            before_sync();
            crate::capture::dump_targets(frame);
        }
        if crate::capture::trace_reads(frame) {
            before_sync();
            crate::capture::trace_read(frame);
        }
    }
    // The present goes into the line of what the queues were given: a wait
    // of a queue's still not met when its turn comes is passed (it is not
    // kept across frames).
    #[cfg(windows)]
    {
        const COPY_SOURCE: u32 = 0x800;
        let base_res = if planes > 0
            // SAFETY: the title passes `planes` plane descriptions.
            && let Some(plane) = unsafe { plane_parameters.as_ref() }
            && plane.count > 0
            && !plane.resources.is_null()
        {
            // SAFETY: the plane lists `count` resources.
            Some(unsafe { *plane.resources })
        } else {
            None
        };
        let take_copy = |resource: This| {
            crate::resource::host_copy(resource).map(|copy| {
                let state = crate::resource::host_transition(resource, COPY_SOURCE)
                    .map_or(COPY_SOURCE, |(_, before)| before);
                crate::resource::host_transition(resource, state);
                // (Lists not translated yet leave it in no state yet: the
                // one it is in when its turn in the line comes.)
                let state = u32::MAX;
                (resource as usize, copy, state)
            })
        };
        let texture = base_res.and_then(take_copy);
        let overlay = (planes > 1 && !plane_parameters.is_null())
            .then(|| {
                planes_seen(planes, plane_parameters);
                overlay_resource(plane_parameters)
            })
            .flatten()
            .filter(|&over_res| base_res != Some(over_res))
            .and_then(take_copy);
        let resource = texture.as_ref().map_or(0, |t| t.0);
        behind::present(
            this,
            texture.map(|(_, copy, state)| (copy, state)),
            overlay.map(|(_, copy, state)| (copy, state)),
            Shown { frame, resource },
        );
    }
    #[cfg(not(windows))]
    let _ = (this, planes, plane_parameters);
    called.end();
    #[cfg(all(windows, feature = "diagnostics"))]
    frame_ends();
    S_OK
}

/// Diagnostics: the title's present is over.
#[cfg(all(windows, feature = "diagnostics"))]
fn frame_ends() {
    crate::timeline::presented();
    crate::faultbook::frame();
}

/// The frame a present shows, and the title's resource it shows.
#[cfg(windows)]
#[derive(Clone, Copy)]
struct Shown {
    frame: u64,
    resource: usize,
}

/// Shows `texture` (with optional `overlay` plane blended over it) in our window.
#[cfg(windows)]
fn show_planes(
    texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    state: u32,
    overlay: Option<(&windows::Win32::Graphics::Direct3D12::ID3D12Resource, u32)>,
    what: Shown,
) {
    let Some(host) = crate::host::host() else {
        return;
    };
    let shown = host.present_planes(texture, state, overlay, what.frame);
    #[cfg(feature = "diagnostics")]
    blinks(what.frame, what.resource as This, state, shown);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (shown, what.resource);
}

/// Diagnostics: logs a presented frame that is black after one that was
/// not, with what was presented and how many draws ran since.
#[cfg(all(windows, feature = "diagnostics"))]
fn blinks(frame: u64, resource: This, state: u32, shown: Option<bool>) {
    static LAST: std::sync::Mutex<(bool, u64, u64)> = std::sync::Mutex::new((false, 0, 0));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let drawn = crate::draw::drawn();
    let black = shown.unwrap_or(false);
    let draws = crate::draw::take_frame();
    if black && !last.0 {
        last.2 += 1;
        tracing::warn!(
            frame,
            resource = ?resource,
            state = format_args!("{state:#x}"),
            draws = drawn - last.1,
            copied = shown.is_some(),
            black_frames = last.2,
            levels = ?crate::capture::recent_levels(),
            "a black frame after a frame that was not"
        );
        for d in draws {
            tracing::warn!("black frame {frame}: {d}");
        }
        AFTER.store(frame + 6, Ordering::Relaxed);
    }
    // Six frames on: the levels around it (a fade or a single drop).
    static AFTER: AtomicU64 = AtomicU64::new(0);
    if AFTER.load(Ordering::Relaxed) == frame {
        tracing::warn!(frame, levels = ?crate::capture::recent_levels(), "levels after the black frame");
    }
    *last = (black, drawn, last.2);
}

/// A run of destination pages: how they are mapped (0 pool pages from
/// `start` on, 1 pool page `start` each, 2 unmapped, 3 left as they are)
/// and how many.
#[repr(C)]
pub(crate) struct PageRange {
    kind: u32,
    start: u32,
    count: u32,
}

/// The ranges mapped from a destination address on.
#[repr(C)]
pub(crate) struct PageBatch {
    destination: u64,
    count: u32,
    ranges: *const PageRange,
}

/// Bytes per mapped page.
const PAGE: u64 = 64 << 10;

/// `CopyPageMappingsBatchX(count, batches, pool, pool pages, flags)`: maps
/// pages of a pool (memory the title mapped physical pages into) at the
/// batches' addresses. The title streams textures into pool pages
/// and maps them into its tiled heap this way (title+0xf2c470, ranges of
/// one constant page or of unmapped pages). Done at once: every earlier
/// submission has run.
extern "system" fn copy_page_mappings(
    this: This,
    count: u32,
    batches: *const PageBatch,
    pool: u64,
    pool_pages: u32,
    _flags: u32,
) -> HRESULT {
    let Some(plan) = crate::resource::page_planner() else {
        return E_INVALIDARG;
    };
    if batches.is_null() && count > 0 {
        return E_INVALIDARG;
    }
    let _called = crate::timeline::span("the title's CopyPageMappings");
    let batches = (count > 0).then(|| {
        // SAFETY: the title passes `count` batches.
        unsafe { std::slice::from_raw_parts(batches, count as usize) }
    });
    let mut ok = true;
    let mut gathered: Vec<(u64, u64, u64)> = Vec::new();
    let mut map = |to: u64, from: u64, len: u64| {
        gathered.push((to, from, len));
        true
    };
    for b in batches.into_iter().flatten() {
        if b.ranges.is_null() {
            continue;
        }
        // SAFETY: each batch holds `count` ranges.
        let ranges = unsafe { std::slice::from_raw_parts(b.ranges, b.count as usize) };
        let mut at = b.destination;
        for r in ranges {
            let len = u64::from(r.count) * PAGE;
            let inside = |pages: u32| r.start.checked_add(pages).is_some_and(|e| e <= pool_pages);
            let source = pool + u64::from(r.start) * PAGE;
            ok &= match r.kind {
                0 if inside(r.count) => map(at, source, len),
                1 if inside(1) => (0..u64::from(r.count)).all(|k| map(at + k * PAGE, source, PAGE)),
                2 => map(at, 0, len),
                3 => true,
                _ => false,
            };
            at += len;
        }
    }
    if !ok {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(pool = format_args!("{pool:#x}"), "a page mapping failed")
        });
    }
    let planned = plan(&gathered);
    let apply: Box<dyn FnOnce() + Send> = Box::new(move || {
        let done = match crate::host::host() {
            Some(host) => host.queue_drained(planned),
            None => planned(),
        };
        if !done {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a page mapping failed"));
        }
    });
    if let Err(apply) = behind::map(this, apply) {
        apply();
    }
    S_OK
}

extern "system" fn desc(this: This, out: *mut QueueDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(queue(this).desc) };
    }
}

/// The queue methods by their slot in older titles' queues (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, queue 26 (12 as on PC,
/// then console ones).
const METHODS: [(usize, *const ()); 15] = [
    (0, query as *const ()),
    (2, release as *const ()),
    (7, object::parent_device as *const ()), // 0x38
    (10, execute as *const ()),              // 0x50
    (11, marker as *const ()),               // 0x58 set marker
    (12, marker as *const ()),               // 0x60 begin event
    (13, marker as *const ()),               // 0x68 end event
    (14, signal as *const ()),               // 0x70
    (15, wait as *const ()),                 // 0x78
    (16, timestamp_frequency as *const ()),  // 0x80
    (26, desc as *const ()),                 // 0xd0
    (29, copy_page_mappings as *const ()),   // 0xe8 page mapping batch
    (30, present as *const ()),              // 0xf0
    (33, execute_x as *const ()),            // 0x108
    (32, signal2_x as *const ()),            // 0x100
];

/// Newer titles' queues have two more methods before Signal, which moved
/// from 0x70 to 0x80: every slot from 0x70 on is two later (taken here as
/// starting exactly at 0x70, the methods before it kept in place).
/// Inferred from the title's calls: Signal 0x80 `(fence,
/// value)`, timestamp frequency 0x90 (title+0x24841a6), suspend and resume
/// 0xb8/0xc0, PresentX 0x100, the frame-token submission 0x118 `(count,
/// lists, token, flags)` (title+0x24821dd).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 14 { slot + 2 } else { slot }
}

const fn queue_table(newer: bool) -> [*const (); 36] {
    let mut f = object::d3d12_object(object::missing_table::<QUEUE, 36>());
    let mut i = 0;
    while i < METHODS.len() {
        let (slot, method) = METHODS[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    f
}

static FUNCTIONS: Table<36> = Table(queue_table(false));
static NEWER_FUNCTIONS: Table<36> = Table(queue_table(true));

#[cfg(all(test,windows))]
pub(crate) fn dr50_submit_wait(list:This) {
    use crate::object::slot;
    let null=std::ptr::null();
    let mut q=null;
    assert_eq!(create(null,&QueueDesc {kind:0,priority:0,flags:0,nodes:0},&QUEUE_IIDS[0],&mut q),S_OK);
    let mut fence=null;
    assert_eq!(crate::fence::create(null,0,0,&crate::fence::FENCE_IIDS[0],&mut fence),S_OK);
    slot::<extern "system" fn(This,u32,*const This)>(q,0x50)(q,1,&list);
    assert_eq!(slot::<extern "system" fn(This,This,u64)->HRESULT>(q,tests::signal_slot(q))(q,fence,1),S_OK);
    before_sync();
    crate::host::settle_for_fence();
    assert_eq!(crate::fence::completed(fence),1);
    for o in [q,fence] {assert_eq!(slot::<extern "system" fn(This)->u32>(o,0x10)(o),0);}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    /// Where a queue's signal is: newer layouts have it two slots later.
    /// Another test may switch layouts while this one runs, so the queue's
    /// own table decides.
    pub(super) fn signal_slot(q: This) -> usize {
        // SAFETY: one of our queues; its first field is the table.
        let table = unsafe { *q.cast::<*const *const ()>() };
        if table == NEWER_FUNCTIONS.0.as_ptr() {
            0x80
        } else {
            0x70
        }
    }

    #[test]
    fn queue_signals_complete_at_once() {
        let null = std::ptr::null();
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q = null;
        assert_eq!(create(null, &desc, &QUEUE_IIDS[0], &mut q), S_OK);
        // SAFETY: the title reads the type at +0x10.
        assert_eq!(unsafe { q.cast::<u8>().add(0x10).cast::<u32>().read() }, 0);
        let mut fence = null;
        let fence_iid = &crate::fence::FENCE_IIDS[0];
        assert_eq!(
            crate::fence::create(null, 0, 0, fence_iid, &mut fence),
            S_OK
        );
        let signal = slot::<extern "system" fn(This, This, u64) -> HRESULT>(q, signal_slot(q));
        assert_eq!(signal(q, fence, 7), S_OK);
        assert_eq!(
            slot::<extern "system" fn(This) -> u64>(fence, 0x40)(fence),
            7
        );
        assert_eq!(slot::<extern "system" fn(This) -> u32>(q, 0x10)(q), 0);
    }

    /// The title's compute queue: `{COMPUTE, 0, pipe 1, queue 0}`.
    #[test]
    fn console_queues_are_created_as_on_pc() {
        let null = std::ptr::null();
        let desc = QueueDescX {
            kind: 2,
            flags: 0,
            engine_or_pipe: 1,
            queue: 0,
        };
        let mut q = null;
        assert_eq!(create_x(null, &desc, &QUEUE_IIDS[0], &mut q), S_OK);
        assert_eq!(queue(q).desc.kind, 2);
        let none = std::ptr::null();
        assert_eq!(create_x(null, none, &QUEUE_IIDS[0], &mut q), E_INVALIDARG);
    }

    #[test]
    fn newer_queues_have_their_methods_two_slots_later() {
        let (old, new) = (queue_table(false), queue_table(true));
        assert_eq!(old[10], new[10]); // submission stays at 0x50
        assert_eq!(old[14], new[16]); // signal 0x70 → 0x80
        assert_eq!(old[30], new[32]); // present 0xf0 → 0x100
        assert_eq!(new[35], execute_x as *const ()); // 0x118
    }

    #[cfg(windows)]
    #[test]
    fn dr46_guest_binary_queue_retirement() {
        let null=std::ptr::null();
        let hidden=u64::from(!crate::query::guest::enabled());
        let heap=crate::query::guest::test_heap(4);
        let buffer=crate::resource::test_buffer(128);
        let (data,_)=crate::resource::buffer_bytes(buffer).unwrap();
        let (list,allocator)=crate::list::dr46_thin_guest_list();
        let mut q=null;
        assert_eq!(create(null,&QueueDesc{kind:0,priority:0,flags:0,nodes:0},&QUEUE_IIDS[0],&mut q),S_OK);
        let mut fence=null;
        assert_eq!(crate::fence::create(null,0,0,&crate::fence::FENCE_IIDS[0],&mut fence),S_OK);
        let begin=slot::<extern "system" fn(This,This,u32,u32)>(list,0xe0);
        let end=slot::<extern "system" fn(This,This,u32,u32)>(list,0xe8);
        let resolve=slot::<extern "system" fn(This,This,u32,u32,u32,This,u64)>(list,0xf0);
        let close=slot::<extern "system" fn(This)->HRESULT>(list,0x48);
        let reset=slot::<extern "system" fn(This,This,This)->HRESULT>(list,0x50);
        let submit=slot::<extern "system" fn(This,u32,*const This)>(q,0x50);
        let signal=slot::<extern "system" fn(This,This,u64)->HRESULT>(q,signal_slot(q));
        let release=|o:This|slot::<extern "system" fn(This)->u32>(o,0x10)(o);
        unsafe {data.write_bytes(0xa5,128);}
        begin(list,heap,1,0);end(list,heap,1,0);
        resolve(list,heap,1,0,1,buffer,8);
        resolve(list,heap,1,1,1,buffer,16);
        assert_eq!(close(list),S_OK);
        submit(q,1,&list);
        assert_eq!(signal(q,fence,1),S_OK);
        // Reset the guest front immediately. The detached recording must
        // retain its own query heap, readback and ordered result tokens.
        assert_eq!(reset(list,allocator,null),S_OK);
        begin(list,heap,1,2);end(list,heap,1,2);
        resolve(list,heap,1,2,1,buffer,24);
        resolve(list,heap,1,0,1,buffer,32); // no producer in this recording
        assert_eq!(close(list),S_OK);
        submit(q,1,&list);
        assert_eq!(signal(q,fence,2),S_OK);
        assert_eq!(release(list),0);
        assert_eq!(release(heap),0);
        before_sync();
        crate::host::settle_for_fence();
        assert_eq!(crate::fence::completed(fence),2);
        for (i,v) in [hidden,1,hidden,1].into_iter().enumerate() {
            assert_eq!(unsafe {data.add(8+i*8).cast::<u64>().read_unaligned()},v);
        }
        assert!(unsafe {std::slice::from_raw_parts(data.add(40),88)}.iter().all(|v|*v==0xa5));
        if crate::query::guest::enabled() {crate::host::dr52_wait_query_retirement(buffer);}
        for o in [buffer,allocator,q,fence] {assert_eq!(release(o),0);}
        println!("DR46_GUEST_BINARY actual queue submit/reset/release/fence and safety-lag retirement exact");
    }

    #[cfg(windows)]
    #[test]
    fn dr50_guest_binary_duplicate_submit_release() {
        if !crate::query::guest::enabled() {return;}
        let null=std::ptr::null();
        let heap=crate::query::guest::test_heap(4);
        let buffer=crate::resource::test_buffer(32);
        let (data,_)=crate::resource::buffer_bytes(buffer).unwrap();
        let (list,allocator)=crate::list::dr46_thin_guest_list();
        let mut q=null;
        assert_eq!(create(null,&QueueDesc {kind:0,priority:0,flags:0,nodes:0},&QUEUE_IIDS[0],&mut q),S_OK);
        let mut fence=null;
        assert_eq!(crate::fence::create(null,0,0,&crate::fence::FENCE_IIDS[0],&mut fence),S_OK);
        unsafe {data.write_bytes(0xa5,32);}
        slot::<extern "system" fn(This,This,u32,u32)>(list,0xe0)(list,heap,1,0);
        slot::<extern "system" fn(This,This,u32,u32)>(list,0xe8)(list,heap,1,0);
        slot::<extern "system" fn(This,This,u32,u32,u32,This,u64)>(list,0xf0)(list,heap,1,0,1,buffer,8);
        assert_eq!(slot::<extern "system" fn(This)->HRESULT>(list,0x48)(list),S_OK);
        before_sync();
        crate::host::settle_for_fence();
        let before=crate::host::submissions().0;
        slot::<extern "system" fn(This,u32,*const This)>(q,0x50)(q,2,[list,list].as_ptr());
        let release=|o:This|slot::<extern "system" fn(This)->u32>(o,0x10)(o);
        assert_eq!(release(list),0);
        assert_eq!(release(heap),0);
        assert_eq!(slot::<extern "system" fn(This,This,u64)->HRESULT>(q,signal_slot(q))(q,fence,1),S_OK);
        before_sync();
        crate::host::settle_for_fence();
        assert_eq!(crate::fence::completed(fence),1);
        assert_eq!(crate::host::submissions().0-before,2);
        assert_eq!(unsafe {data.add(8).cast::<u64>().read_unaligned()},0);
        assert!(unsafe {std::slice::from_raw_parts(data,8)}.iter().all(|b|*b==0xa5));
        assert!(unsafe {std::slice::from_raw_parts(data.add(16),16)}.iter().all(|b|*b==0xa5));
        crate::host::dr52_wait_query_retirement(buffer);
        for o in [buffer,allocator,q,fence] {assert_eq!(release(o),0);}
        println!("DR50_GUEST_DUPLICATE two retired submissions, early release and safety-lag retirement exact");
    }

    #[cfg(windows)]
    #[test]
    fn dr51_guest_binary_split_wait_replay() {
        if !crate::query::guest::enabled() {return;}
        let heap=crate::query::guest::test_heap(4);
        let buffer=crate::resource::test_buffer(64);
        let (data,_)=crate::resource::buffer_bytes(buffer).unwrap();
        let (list,allocator)=crate::list::dr46_thin_guest_list();
        let begin=slot::<extern "system" fn(This,This,u32,u32)>(list,0xe0);
        let end=slot::<extern "system" fn(This,This,u32,u32)>(list,0xe8);
        let resolve=slot::<extern "system" fn(This,This,u32,u32,u32,This,u64)>(list,0xf0);
        let wait=slot::<extern "system" fn(This,u64,u32,u64)>(list,0x240);
        let release=|o:This|slot::<extern "system" fn(This)->u32>(o,0x10)(o);
        unsafe {data.write_bytes(0xa5,64);}
        begin(list,heap,1,0);end(list,heap,1,0);
        resolve(list,heap,1,0,1,buffer,8);
        resolve(list,heap,1,0,1,buffer,16);
        wait(list,unsafe {data.add(8)} as u64,3,0);
        begin(list,heap,1,1);end(list,heap,1,1);
        resolve(list,heap,1,1,1,buffer,24);
        resolve(list,heap,1,3,1,buffer,8);
        assert_eq!(slot::<extern "system" fn(This)->HRESULT>(list,0x48)(list),S_OK);
        for occurrence in 0..3 {
            unsafe {data.write_bytes(0xa5,64);}
            dr50_submit_wait(list);
            for (offset,expected) in [(8,1u64),(16,0),(24,0)] {
                assert_eq!(unsafe {data.add(offset).cast::<u64>().read_unaligned()},expected);
            }
            assert!(unsafe {std::slice::from_raw_parts(data,8)}.iter().all(|b|*b==0xa5));
            assert!(unsafe {std::slice::from_raw_parts(data.add(32),32)}.iter().all(|b|*b==0xa5));
            if occurrence==0 {
                // Both translated parts must own the destination after the
                // title releases its reference, including subsequent replays.
                assert_eq!(release(buffer),2);
            }
        }
        for o in [list,heap,allocator] {assert_eq!(release(o),0);}
        println!("DR51_GUEST_SPLIT_REPLAY three exact native wait/overlap executions, early destination release");
    }

    #[cfg(windows)]
    #[test]
    fn dr51_guest_binary_early_destination_before_close() {
        if !crate::query::guest::enabled() {return;}
        let heap=crate::query::guest::test_heap(4);
        let native=crate::resource::test_buffer(64);
        let fallback=crate::resource::test_buffer(64);
        let (native_data,_)=crate::resource::buffer_bytes(native).unwrap();
        let (fallback_data,_)=crate::resource::buffer_bytes(fallback).unwrap();
        let (list,allocator)=crate::list::dr46_thin_guest_list();
        let begin=slot::<extern "system" fn(This,This,u32,u32)>(list,0xe0);
        let end=slot::<extern "system" fn(This,This,u32,u32)>(list,0xe8);
        let resolve=slot::<extern "system" fn(This,This,u32,u32,u32,This,u64)>(list,0xf0);
        let release=|o:This|slot::<extern "system" fn(This)->u32>(o,0x10)(o);
        // The small stream is still held by the front, not the translator.
        // Include adjacent plain fallback resolves before the native query.
        resolve(list,std::ptr::null(),0,0,1,fallback,0);
        resolve(list,std::ptr::null(),0,0,1,fallback,8);
        begin(list,heap,1,0);end(list,heap,1,0);
        resolve(list,heap,1,0,1,native,0);
        assert_eq!(release(fallback),1);
        assert_eq!(release(native),1);
        assert_eq!(slot::<extern "system" fn(This)->HRESULT>(list,0x48)(list),S_OK);
        for _ in 0..3 {
            unsafe {native_data.write_bytes(0xa5,64);fallback_data.write_bytes(0xa5,64);}
            dr50_submit_wait(list);
            assert_eq!(unsafe {native_data.cast::<u64>().read_unaligned()},0);
            for offset in [0,8] {
                assert_eq!(unsafe {fallback_data.add(offset).cast::<u64>().read_unaligned()},1<<20);
            }
            assert!(unsafe {std::slice::from_raw_parts(native_data.add(8),56)}.iter().all(|b|*b==0xa5));
            assert!(unsafe {std::slice::from_raw_parts(fallback_data.add(16),48)}.iter().all(|b|*b==0xa5));
        }
        for o in [list,heap,allocator] {assert_eq!(release(o),0);}
        println!("DR51_QUERY_FRONT_OWNER native and plain fallback early release exact");
    }

    #[test]
    fn timestamps_and_values_are_written() {
        let mut at = [0u64; 2];
        Written::Value(0x1_0000_0002).write(at.as_mut_ptr().cast(), 4);
        assert_eq!(at[0], 2);
        Written::GpuTimestamp.write(at[1..].as_mut_ptr().cast(), 8);
        let first = at[1];
        std::thread::sleep(std::time::Duration::from_millis(2));
        Written::GpuTimestamp.write(at[1..].as_mut_ptr().cast(), 8);
        assert!(at[1] > first);
    }
}
