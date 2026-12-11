//! An optionally batched recorder for a host's D3D12 list.
//!
//! With `VICTORY_BATCH_LEGACY_TRANSITIONS=1`, consecutive plain transitions
//! of distinct resources share one call. Any other recorded command flushes
//! those transitions first. Deferred indirect executions end the batch.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

/// Barriers held. Their resources are borrowed: the list's states hold the
/// textures (`HostList::transition`), and the title's barriers name what
/// the title keeps alive until the list has run.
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
    /// Something is held: barriers, or an indirect execution.
    any: AtomicBool,
    held: Mutex<Held>,
    /// An indirect execution held back for the next ones to join
    /// (`crate::indirect::merge`).
    run: Mutex<Option<crate::indirect::merge::Held>>,
}

impl Rec {
    pub(crate) fn new(list: ID3D12GraphicsCommandList) -> Self {
        Self {
            list,
            precise: std::sync::OnceLock::new(),
            any: AtomicBool::new(false),
            held: Mutex::new(Held(Vec::new())),
            run: Mutex::new(None),
        }
    }

    /// Holds an indirect execution back: it is recorded at the next use of
    /// the list for anything else, with the records that joined it by then.
    pub(crate) fn hold(&self, run: crate::indirect::merge::Held) {
        if batch_transitions() {
            let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            self.emit_transitions(&mut held);
        }
        *self.run.lock().unwrap_or_else(|e| e.into_inner()) = Some(run);
        self.any.store(true, Relaxed);
    }

    /// One record more for the execution held back, which is recorded with
    /// `signature` from here on. `false` if none is held (it was recorded).
    pub(crate) fn join(&self, signature: ID3D12CommandSignature) -> bool {
        match self.run.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(run) => {
                run.signature = signature;
                run.records += 1;
                true
            }
            None => false,
        }
    }

    /// What is held is recorded now.
    pub(crate) fn settle(&self) {
        if self.any.load(Relaxed) {
            self.flush();
        }
    }

    /// Drop pending commands when the list is reset.
    pub(crate) fn forget(&self) {
        *self.run.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if batch_transitions() {
            self.held.lock().unwrap_or_else(|e| e.into_inner()).0.clear();
            self.any.store(false, Relaxed);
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
        if self.any.load(Relaxed) {
            self.flush();
        }
        Some(list)
    }

    /// The list's identity, for diagnostics: nothing held is recorded.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn key(&self) -> usize {
        use windows::core::Interface;
        self.list.as_raw() as usize
    }

    /// Records `barriers` now, or holds them for the next use of the list.
    ///
    /// # Safety
    /// As `ResourceBarrier`'s: an open list, live resources.
    pub(crate) unsafe fn barriers(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        if barriers.is_empty() {
            return;
        }
        if batch_transitions()
            && let [barrier] = barriers
            && barrier.Type == D3D12_RESOURCE_BARRIER_TYPE_TRANSITION
            && barrier.Flags == D3D12_RESOURCE_BARRIER_FLAG_NONE
        {
            // SAFETY: the caller keeps the transition's resource alive.
            unsafe { self.hold_transition(barrier) };
            return;
        }
        if self.any.load(Relaxed) {
            self.flush();
        }
        // SAFETY: the caller's.
        unsafe { self.list.ResourceBarrier(barriers) };
    }

    unsafe fn hold_transition(&self, barrier: &D3D12_RESOURCE_BARRIER) {
        use windows::core::Interface;
        let resource = |barrier: &D3D12_RESOURCE_BARRIER| {
            // SAFETY: only transitions enter this batch.
            unsafe {
                barrier
                    .Anonymous
                    .Transition
                    .pResource
                    .as_ref()
                    .map(Interface::as_raw)
            }
        };
        if self.any.load(Relaxed) {
            self.record_indirect();
        }
        let incoming = resource(barrier);
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if held.0.len() == 16 || held.0.iter().any(|barrier| resource(barrier) == incoming) {
            self.emit_transitions(&mut held);
        }
        // SAFETY: the transition description borrows its resource pointer.
        held.0.push(unsafe { std::ptr::read(barrier) });
        self.any.store(true, Relaxed);
        STATS[0].fetch_add(1, Relaxed);
    }

    /// Flush the current recording before the next list command.
    fn flush(&self) {
        self.any.store(false, Relaxed);
        self.record_indirect();
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        self.emit_transitions(&mut held);
    }

    fn record_indirect(&self) {
        if let Some(run) = self.run.lock().unwrap_or_else(|e| e.into_inner()).take() {
            run.record(&self.list);
        }
    }

    fn emit_transitions(&self, held: &mut Held) {
        if held.0.is_empty() {
            return;
        }
        // SAFETY: the barriers were asked for on this open list, in order;
        // their resources are alive (`Held`).
        unsafe { self.list.ResourceBarrier(&held.0) };
        held.0.clear();
        STATS[1].fetch_add(1, Relaxed);
    }
}

impl std::ops::Deref for Rec {
    type Target = ID3D12GraphicsCommandList;

    /// The list, with what is held recorded first.
    fn deref(&self) -> &ID3D12GraphicsCommandList {
        if self.any.load(Relaxed) {
            self.flush();
        }
        &self.list
    }
}

fn batch_transitions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_BATCH_LEGACY_TRANSITIONS"))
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
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
    use windows::core::Interface;

    #[test]
    #[ignore = "requires a hardware D3D12 device"]
    fn consecutive_transitions_flush_before_copies() {
        let host = super::super::host().expect("a D3D12 device");
        const BYTES: usize = 4096;
        let (source, source_map) = host.shared_buffer(BYTES as u64).unwrap();
        let (middle, middle_map) = host.shared_buffer(BYTES as u64).unwrap();
        let (target, target_map) = host.shared_buffer(BYTES as u64).unwrap();
        let bytes: Vec<u8> = (0..BYTES).map(|i| (i * 13 + i / 256) as u8).collect();
        let list = host.new_list().unwrap();
        let r = &list.list;
        let counts = || STATS.each_ref().map(|n| n.load(Relaxed));
        let before = counts();
        let transition = super::super::transition;
        let common = D3D12_RESOURCE_STATE_COMMON;
        let read = D3D12_RESOURCE_STATE_COPY_SOURCE;
        let write = D3D12_RESOURCE_STATE_COPY_DEST;
        // SAFETY: the three buffers are mapped and live through the fence.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), source_map, BYTES);
            std::ptr::write_bytes(middle_map, 0, BYTES);
            std::ptr::write_bytes(target_map, 0, BYTES);

            r.barriers(&[transition(&source, common, read)]);
            r.barriers(&[transition(&middle, common, write)]);
            r.CopyBufferRegion(&middle, 0, &source, 0, BYTES as u64);
            r.barriers(&[transition(&middle, write, common)]);
            r.barriers(&[transition(&middle, common, read)]);
            r.barriers(&[transition(&target, common, write)]);
            r.CopyBufferRegion(&target, 0, &middle, 0, BYTES as u64);

            list.close();
            let command: ID3D12CommandList = r.cast().unwrap();
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            host.queue.ExecuteCommandLists(&[Some(command)]);
            host.queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            WaitForSingleObject(event, INFINITE);
            CloseHandle(event).unwrap();
            assert!(host.device.GetDeviceRemovedReason().is_ok());
            assert_eq!(std::slice::from_raw_parts(target_map, BYTES), &bytes);
        }
        let after = counts();
        let delta = [after[0] - before[0], after[1] - before[1]];
        assert_eq!(delta, if batch_transitions() { [5, 3] } else { [0, 0] });
    }
}
