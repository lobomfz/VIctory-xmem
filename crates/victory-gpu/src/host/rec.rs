//! A host list's D3D12 list, with barrier calls optionally joined
//! (`VICTORY_BARRIER_OPT=1` with `join` enabled).
//!
//! The state changes the host asks for (`crate::list::ensure_state`,
//! `HostList::settle`, `clear_rtv`, `alias_copy`) and the title's own barriers
//! wait here instead of going to the list at once; they go, in the order they
//! were asked for, in one call, at the next use of the list for anything else
//! (`Deref`, `precise`, `Close`, or a conflicting transition on the same
//! resource).

use std::sync::Mutex;
use std::sync::atomic::{
    AtomicBool,
    Ordering::{Acquire, Relaxed, Release},
};

use windows::Win32::Graphics::Direct3D12::*;

/// Barriers held. Their resources are borrowed: the list's states hold the
/// textures (`HostList::transition`, `HostList::settle`), and the title's
/// barriers name what the title keeps alive until the list has run.
struct Held(Vec<D3D12_RESOURCE_BARRIER>);

// SAFETY: borrowed interface pointers of free-threaded objects.
unsafe impl Send for Held {}

/// Since the last frame-rate line: barrier calls asked for while held, and
/// calls made of them.
pub(crate) static STATS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub(crate) struct Rec {
    list: ID3D12GraphicsCommandList,
    precise: std::sync::OnceLock<Option<ID3D12GraphicsCommandList7>>,
    any: AtomicBool,
    held: Mutex<Held>,
}

impl Rec {
    pub(crate) fn new(list: ID3D12GraphicsCommandList) -> Self {
        Self {
            list,
            precise: std::sync::OnceLock::new(),
            any: AtomicBool::new(false),
            held: Mutex::new(Held(Vec::new())),
        }
    }

    pub(crate) fn precise(&self) -> Option<&ID3D12GraphicsCommandList7> {
        use windows::core::Interface;
        let list = self
            .precise
            .get_or_init(|| {
                if crate::waits::precise() {
                    self.list.cast().ok()
                } else {
                    None
                }
            })
            .as_ref()?;
        if self.any.load(Acquire) {
            self.flush();
        }
        Some(list)
    }

    /// Records `barriers` now, or holds them for the next use of the list when
    /// `VICTORY_BARRIER_OPT=1` with `join` is active.
    ///
    /// # Safety
    /// As `ResourceBarrier`'s: an open list, live resources.
    pub(crate) unsafe fn barriers(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        if barriers.is_empty() {
            return;
        }
        if !crate::waits::join_enabled() {
            if self.any.load(Acquire) {
                self.flush();
            }
            // SAFETY: the caller's.
            unsafe { self.list.ResourceBarrier(barriers) };
            crate::waits::record_rec_asked();
            crate::waits::record_rec_emitted();
            return;
        }
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let (flushed, dedup) = coalesce_push(
            &mut held.0,
            barriers,
            |batch| {
                // SAFETY: the barriers were asked for on this open list, in order;
                // their resources are alive (`Held`).
                unsafe { self.list.ResourceBarrier(batch) };
            },
            |b| unsafe { std::ptr::read(b) },
            named_resources,
            is_same_global_or_uav,
        );
        if flushed {
            STATS[1].fetch_add(1, Relaxed);
            crate::waits::record_rec_emitted();
        }
        STATS[0].fetch_add(1, Relaxed);
        crate::waits::record_rec_asked();
        crate::waits::record_rec_dedup(dedup);
        self.any.store(!held.0.is_empty(), Release);
    }

    /// What is held goes to the list, in one call.
    fn flush(&self) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        self.any.store(false, Release);
        if held.0.is_empty() {
            return;
        }
        // SAFETY: the barriers were asked for on this open list, in order;
        // their resources are alive (`Held`).
        unsafe { self.list.ResourceBarrier(&held.0) };
        held.0.clear();
        STATS[1].fetch_add(1, Relaxed);
        crate::waits::record_rec_emitted();
    }
}

/// Core barrier coalescing step (generic so unit tests exercise the exact same
/// conflict-flush and adjacent-UAV-dedup logic without a live GPU).
///
/// Returns `(flushed_existing, deduped_count)`.
fn coalesce_push<B>(
    held: &mut Vec<B>,
    incoming: &[B],
    mut emit: impl FnMut(&[B]),
    mut clone_barrier: impl FnMut(&B) -> B,
    named: impl Fn(&B) -> [Option<usize>; 2],
    same_global_or_uav: impl Fn(&B, &B) -> bool,
) -> (bool, u64) {
    let mut flushed = false;
    // Flush if any resource touched by an incoming transition/aliasing/UAV
    // barrier is already present in the held batch, preserving strict
    // same-resource transition order.
    if !held.is_empty() && has_resource_conflict(held, incoming, &named) {
        emit(held);
        held.clear();
        flushed = true;
    }
    let mut dedup = 0u64;
    for b in incoming {
        if held.last().is_some_and(|prev| same_global_or_uav(prev, b)) {
            dedup += 1;
            continue;
        }
        held.push(clone_barrier(b));
    }
    (flushed, dedup)
}

fn has_resource_conflict<B>(
    held: &[B],
    incoming: &[B],
    named: &impl Fn(&B) -> [Option<usize>; 2],
) -> bool {
    for inc in incoming {
        for r in named(inc).into_iter().flatten() {
            for h in held {
                if named(h).into_iter().flatten().any(|hr| hr == r) {
                    return true;
                }
            }
        }
    }
    false
}

/// All non-null resource interface pointers named by a barrier (up to two, for
/// `ALIASING` which has `pResourceBefore` and `pResourceAfter`).
fn named_resources(b: &D3D12_RESOURCE_BARRIER) -> [Option<usize>; 2] {
    use windows::core::Interface;
    let raw = |r: Option<&ID3D12Resource>| r.map(|res| res.as_raw() as usize);
    // SAFETY: the union's member matches `b.Type`; a borrowed pointer read.
    unsafe {
        match b.Type {
            D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => {
                [raw(b.Anonymous.Transition.pResource.as_ref()), None]
            }
            D3D12_RESOURCE_BARRIER_TYPE_ALIASING => [
                raw(b.Anonymous.Aliasing.pResourceBefore.as_ref()),
                raw(b.Anonymous.Aliasing.pResourceAfter.as_ref()),
            ],
            D3D12_RESOURCE_BARRIER_TYPE_UAV => [raw(b.Anonymous.UAV.pResource.as_ref()), None],
            _ => [None, None],
        }
    }
}

/// Whether two adjacent barriers are identical UAV barriers (same resource or
/// both wildcard NULL) or identical global wildcard aliasing barriers.
fn is_same_global_or_uav(a: &D3D12_RESOURCE_BARRIER, b: &D3D12_RESOURCE_BARRIER) -> bool {
    if a.Type != b.Type || a.Flags != b.Flags {
        return false;
    }
    match a.Type {
        D3D12_RESOURCE_BARRIER_TYPE_UAV => named_resources(a)[0] == named_resources(b)[0],
        D3D12_RESOURCE_BARRIER_TYPE_ALIASING => {
            named_resources(a) == [None, None] && named_resources(b) == [None, None]
        }
        _ => false,
    }
}

impl std::ops::Deref for Rec {
    type Target = ID3D12GraphicsCommandList;

    /// The list, with what is held recorded first.
    fn deref(&self) -> &ID3D12GraphicsCommandList {
        if self.any.load(Acquire) {
            self.flush();
        }
        &self.list
    }
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    let [asked, made] = [0, 1].map(|i| STATS[i].swap(0, Relaxed) as f64 / frames);
    if asked > 0.0 {
        tracing::info!("barrier calls per frame: {asked:.0} asked for, {made:.0} made of them");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum FakeBarrier {
        Transition(usize, u32, u32),
        Aliasing(Option<usize>, Option<usize>),
        Uav(Option<usize>),
    }

    fn fake_named(b: &FakeBarrier) -> [Option<usize>; 2] {
        match *b {
            FakeBarrier::Transition(r, _, _) => [Some(r), None],
            FakeBarrier::Aliasing(before, after) => [before, after],
            FakeBarrier::Uav(r) => [r, None],
        }
    }

    fn fake_same_global_or_uav(a: &FakeBarrier, b: &FakeBarrier) -> bool {
        match (*a, *b) {
            (FakeBarrier::Uav(x), FakeBarrier::Uav(y)) => x == y,
            (FakeBarrier::Aliasing(None, None), FakeBarrier::Aliasing(None, None)) => true,
            _ => false,
        }
    }

    fn push_fake(
        held: &mut Vec<FakeBarrier>,
        emitted: &mut Vec<Vec<FakeBarrier>>,
        inc: &[FakeBarrier],
    ) -> (bool, u64) {
        coalesce_push(
            held,
            inc,
            |batch| emitted.push(batch.to_vec()),
            |b| *b,
            fake_named,
            fake_same_global_or_uav,
        )
    }

    #[test]
    fn coalesces_disjoint_transitions_and_flushes_same_resource_in_order() {
        let mut held = Vec::new();
        let mut emitted: Vec<Vec<FakeBarrier>> = Vec::new();

        // Two disjoint textures coalesce into one held batch.
        assert_eq!(
            push_fake(&mut held, &mut emitted, &[FakeBarrier::Transition(0x1000, 1, 2)]),
            (false, 0)
        );
        assert_eq!(
            push_fake(&mut held, &mut emitted, &[FakeBarrier::Transition(0x2000, 1, 4)]),
            (false, 0)
        );
        assert!(emitted.is_empty());
        assert_eq!(held.len(), 2);

        // Second transition on resource 0x1000 MUST flush first to preserve order!
        assert_eq!(
            push_fake(&mut held, &mut emitted, &[FakeBarrier::Transition(0x1000, 2, 8)]),
            (true, 0)
        );
        assert_eq!(emitted.len(), 1);
        assert_eq!(
            emitted[0],
            vec![
                FakeBarrier::Transition(0x1000, 1, 2),
                FakeBarrier::Transition(0x2000, 1, 4),
            ]
        );
        assert_eq!(held, vec![FakeBarrier::Transition(0x1000, 2, 8)]);

        // Aliasing barrier referencing pResourceBefore = 0x1000 also flushes first!
        assert_eq!(
            push_fake(
                &mut held,
                &mut emitted,
                &[FakeBarrier::Aliasing(Some(0x1000), Some(0x3000))]
            ),
            (true, 0)
        );
        assert_eq!(emitted.len(), 2);
        assert_eq!(emitted[1], vec![FakeBarrier::Transition(0x1000, 2, 8)]);
        assert_eq!(held, vec![FakeBarrier::Aliasing(Some(0x1000), Some(0x3000))]);

        // Transition on pResourceAfter = 0x3000 flushes the aliasing barrier first!
        assert_eq!(
            push_fake(&mut held, &mut emitted, &[FakeBarrier::Transition(0x3000, 0, 1)]),
            (true, 0)
        );
        assert_eq!(emitted.len(), 3);
        assert_eq!(
            emitted[2],
            vec![FakeBarrier::Aliasing(Some(0x1000), Some(0x3000))]
        );
        assert_eq!(held, vec![FakeBarrier::Transition(0x3000, 0, 1)]);
    }

    #[test]
    fn deduplicates_adjacent_identical_uav_and_global_aliasing_barriers() {
        let mut held = Vec::new();
        let mut emitted: Vec<Vec<FakeBarrier>> = Vec::new();

        assert_eq!(
            push_fake(&mut held, &mut emitted, &[FakeBarrier::Uav(None)]),
            (false, 0)
        );
        assert_eq!(
            push_fake(
                &mut held,
                &mut emitted,
                &[FakeBarrier::Uav(None), FakeBarrier::Uav(None)]
            ),
            (false, 2)
        );
        assert_eq!(held, vec![FakeBarrier::Uav(None)]);

        assert_eq!(
            push_fake(&mut held, &mut emitted, &[FakeBarrier::Aliasing(None, None)]),
            (false, 0)
        );
        assert_eq!(
            push_fake(&mut held, &mut emitted, &[FakeBarrier::Aliasing(None, None)]),
            (false, 1)
        );
        assert_eq!(
            held,
            vec![FakeBarrier::Uav(None), FakeBarrier::Aliasing(None, None)]
        );
        assert!(emitted.is_empty());
    }
}
