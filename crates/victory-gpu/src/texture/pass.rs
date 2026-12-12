//! The passes over textures picked by index (`crate::draw::State::heap_textures`)
//! on a thread of their own, with host lists of their own. A pass ran on a
//! thread that records the frame, and the card waits for what that thread
//! records: its time was held to an allowance, and what did not fit waited
//! for later frames (title textures 1.5 s late on average, run
//! `play-20261202-150300`). The pass uses nothing of the list it records
//! into but a place for its uploads and for the notes of when a slot may
//! show its new texture.
//!
//! A list of the thread's goes to the card with the next submission of the
//! title, in the same call and ahead of the title's lists ([`take`],
//! `Host::send_late`): a call of its own would end in a drain of the card.
//! It is reset once that submission has finished.
//!
//! The pass before a bake stays in the list of the bake's draw, which must
//! find its sources uploaded.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};

use crate::host::HostList;

/// A list of the thread's, and the submission it went with (0: none yet).
pub(crate) struct Rider {
    list: HostList,
    sent: AtomicU64,
}

// SAFETY: as a title's host list: recorded by one thread, closed, then read
// by the thread that submits it, and reset by the first once it has run.
unsafe impl Send for Rider {}
unsafe impl Sync for Rider {}

impl Rider {
    pub(crate) fn list(&self) -> &HostList {
        &self.list
    }

    /// It went with submission `number`.
    pub(crate) fn sent(&self, number: u64) {
        self.sent.store(number, Relaxed);
        RETIREMENT.notify();
    }
}

/// The lists the thread has at most: enough to stay ahead of the GPU's
/// 2-3 frame submission pipeline during high-speed streaming bursts without
/// stalling in a 1 ms sleep loop.
const LISTS: usize = 12;

/// A full pool waits for either submission completion or late publication
/// of a rider's submission number. The same lock covers the wait predicate
/// and notifications; no host operation runs while it is held.
struct RetirementWake {
    lock: Mutex<()>,
    changed: Condvar,
}

impl RetirementWake {
    const fn new() -> Self {
        Self { lock: Mutex::new(()), changed: Condvar::new() }
    }

    fn notify(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.changed.notify_one();
    }

    fn wait_until(&self, mut ready: impl FnMut() -> bool) {
        let guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = self.changed.wait_while(guard, |_| !ready())
            .unwrap_or_else(|e| e.into_inner());
    }
}

static RETIREMENT: RetirementWake = RetirementWake::new();

/// Called after the host publishes its completed submission number.
pub(crate) fn submission_finished() {
    RETIREMENT.notify();
}

#[inline]
fn landed(sent: u64, finished: u64) -> bool {
    sent != 0 && sent <= finished
}

/// Keep both lists' order and backing allocations. At most twelve riders
/// exist, so the stable in-place extraction is bounded.
fn retire_landed<T>(
    flying: &mut Vec<T>,
    idle: &mut Vec<T>,
    mut is_landed: impl FnMut(&T) -> bool,
    mut reset: impl FnMut(&mut T),
) {
    for mut rider in flying.extract_if(.., |r| is_landed(r)) {
        reset(&mut rider);
        idle.push(rider);
    }
}

/// The passes in a row for one waking at most, each cut for time and
/// followed by the next at once.
const AGAIN: usize = 12;

/// The heaps whose pass is asked for: the title heap at an address, or
/// `None` for the heap of `crate::records::canon`.
static WANTED: (Mutex<Vec<Option<usize>>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

/// Closed lists that wait for a submission to go with, oldest first.
static READY: Mutex<Vec<Arc<Rider>>> = Mutex::new(Vec::new());

/// Asks for a pass over the textures of `heap` (a title heap's address;
/// `None`: the heap of `crate::records::canon`): once for each frame, by
/// whoever first records into it.
pub(crate) fn wake(heap: Option<usize>) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        // Without it no texture picked by index is ever uploaded.
        if let Err(e) = std::thread::Builder::new()
            .name("texture pass".into())
            .spawn(run)
        {
            crate::host::fail(format_args!("no thread for the texture passes: {e}"));
        }
    });
    let mut wanted = WANTED.0.lock().unwrap_or_else(|e| e.into_inner());
    if !wanted.contains(&heap) {
        wanted.push(heap);
    }
    WANTED.1.notify_one();
}

/// The lists that wait for a submission: the caller sends them ahead of its
/// own and tells each which submission that was ([`Rider::sent`]), or puts
/// them back ([`put_back`]).
pub(crate) fn take() -> Vec<Arc<Rider>> {
    std::mem::take(&mut *READY.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Lists taken and not sent after all: they wait again, ahead of the others.
pub(crate) fn put_back(riders: Vec<Arc<Rider>>) {
    READY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .splice(0..0, riders);
}

/// An open list for a pass: one that has run, reset; a new one while there
/// are fewer than [`LISTS`]; else the first to come back. `None` if the host
/// makes no list.
fn list(
    host: &crate::host::Host,
    idle: &mut Vec<Arc<Rider>>,
    flying: &mut Vec<Arc<Rider>>,
) -> Option<Arc<Rider>> {
    loop {
        let finished = crate::host::submissions().1;
        retire_landed(flying, idle, |r| landed(r.sent.load(Relaxed), finished), |r| {
            r.list.reset();
            r.sent.store(0, Relaxed);
        });
        if let Some(rider) = idle.pop() {
            return Some(rider);
        }
        if flying.len() < LISTS {
            let list = host.new_list().ok()?;
            return Some(Arc::new(Rider {
                list,
                sent: AtomicU64::new(0),
            }));
        }
        RETIREMENT.wait_until(|| {
            let finished = crate::host::submissions().1;
            flying.iter().any(|r| landed(r.sent.load(Relaxed), finished))
        });
    }
}

fn run() {
    let (mut idle, mut flying) = (Vec::with_capacity(LISTS), Vec::with_capacity(LISTS));
    loop {
        let wanted = {
            let mut wanted = WANTED.0.lock().unwrap_or_else(|e| e.into_inner());
            while wanted.is_empty() {
                wanted = WANTED.1.wait(wanted).unwrap_or_else(|e| e.into_inner());
            }
            std::mem::take(&mut *wanted)
        };
        let Some(host) = crate::host::host() else {
            continue;
        };
        // A title heap and the canon's may have one host heap: one pass.
        let mut passed: Vec<usize> = Vec::new();
        for heap in wanted {
            for _ in 0..AGAIN {
                let Some(rider) = list(host, &mut idle, &mut flying) else {
                    break;
                };
                let mut pass = |heap: &crate::descriptor::Heap,
                                of: &crate::descriptor::host::HostHeap| {
                    let at = std::ptr::from_ref(of) as usize;
                    if passed.contains(&at) {
                        return false;
                    }
                    let cut = crate::draw::State::heap_textures(&rider.list, heap, of);
                    if !cut {
                        passed.push(at);
                    }
                    cut
                };
                let cut = match heap {
                    None => {
                        let canon = crate::records::canon();
                        pass(canon.heap(), canon.host)
                    }
                    // The title's heap stays while its pass runs.
                    Some(at) => crate::descriptor::with_heap(at, |heap| {
                        heap.host().is_some_and(|of| pass(heap, of))
                    })
                    .unwrap_or(false),
                };
                rider.list.close();
                if rider.list.has_steps() {
                    rider.list.pre_refresh_textures();
                    READY
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(rider.clone());
                    flying.push(rider);
                } else {
                    rider.list.reset();
                    idle.push(rider);
                }
                if !cut {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod retirement_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[derive(Debug, PartialEq, Eq)]
    struct MockRider {
        id: usize,
        sent: u64,
        resets: usize,
    }

    fn reset(r: &mut MockRider) {
        r.sent = 0;
        r.resets += 1;
    }

    fn baseline(flying: &mut Vec<MockRider>, idle: &mut Vec<MockRider>, finished: u64) {
        let (done, still): (Vec<_>, Vec<_>) = std::mem::take(flying)
            .into_iter().partition(|r| landed(r.sent, finished));
        *flying = still;
        for mut r in done {
            reset(&mut r);
            idle.push(r);
        }
    }

    #[test]
    fn stable_retirement_all_masks_preserves_order() {
        for mask in 0..(1usize << LISTS) {
            let make = || (0..LISTS).map(|id| MockRider {
                id, sent: if mask & (1 << id) != 0 { 4 } else if id % 2 == 0 { 0 } else { 6 },
                resets: 0,
            }).collect::<Vec<_>>();
            let (mut old, mut new) = (make(), make());
            let (mut old_idle, mut new_idle) = (Vec::new(), Vec::with_capacity(LISTS));
            let capacity = new.capacity();
            baseline(&mut old, &mut old_idle, 4);
            retire_landed(&mut new, &mut new_idle, |r| landed(r.sent, 4), reset);
            assert_eq!(old, new);
            assert_eq!(old_idle, new_idle);
            assert_eq!(new.capacity(), capacity);
            assert_eq!(new_idle.capacity(), LISTS);
        }
    }

    #[test]
    fn wake_after_late_sent_and_after_completion() {
        for sent_first in [false, true] {
            let wake = RetirementWake::new();
            let sent = AtomicU64::new(0);
            let finished = AtomicU64::new(0);
            let (seen_tx, seen_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    wake.wait_until(|| {
                        let ready = landed(sent.load(Relaxed), finished.load(Relaxed));
                        if !ready { let _ = seen_tx.send(()); }
                        ready
                    });
                    done_tx.send(()).unwrap();
                });
                seen_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                if sent_first { sent.store(9, Relaxed); }
                else { finished.store(9, Relaxed); }
                wake.notify();
                seen_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                assert!(done_rx.try_recv().is_err());
                if sent_first { finished.store(9, Relaxed); }
                else { sent.store(9, Relaxed); }
                wake.notify();
                done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            });
            // A notification before the wait starts is also sufficient.
            wake.notify();
            wake.wait_until(|| landed(sent.load(Relaxed), finished.load(Relaxed)));
        }
    }

    fn retirement_trial(candidate: bool, count: usize, shape: usize, seed: usize) -> u64 {
        let mut flying = Vec::with_capacity(LISTS);
        let mut idle = Vec::with_capacity(LISTS);
        let mut expected = Vec::with_capacity(LISTS);
        let mut elapsed = 0u64;
        for round in 0..8192 {
            flying.clear();
            idle.clear();
            expected.clear();
            for id in 0..count {
                let sent = match shape {
                    0 => if id % 2 == 0 { 0 } else { 8 },
                    1 => if (id + round + seed) % 3 == 0 { 4 } else { 8 },
                    _ => 4,
                };
                if landed(sent, 4) { expected.push(id); }
                flying.push(MockRider { id, sent, resets: 0 });
            }
            let started = Instant::now();
            if candidate {
                retire_landed(&mut flying, &mut idle, |r| landed(r.sent, 4), reset);
            } else {
                baseline(&mut flying, &mut idle, 4);
            }
            elapsed += started.elapsed().as_nanos().max(1) as u64;
            assert_eq!(idle.len(), expected.len());
            assert!(idle.iter().zip(&expected).all(|(r, id)| r.id == *id && r.sent == 0 && r.resets == 1));
            assert_eq!(flying.len() + idle.len(), count);
            assert!(flying.iter().all(|r| !landed(r.sent, 4) && r.resets == 0));
            assert!(flying.windows(2).all(|w| w[0].id < w[1].id));
            std::hint::black_box(&flying);
            std::hint::black_box(&idle);
        }
        elapsed
    }

    #[test]
    #[ignore = "physical paired retirement phase"]
    fn rider_retirement_actual_ab_aa() {
        for count in [1usize, 4, 12] {
            for shape in 0..3 {
                for seed in 0..2 {
                    let sample = |candidate| {
                        let mut ns = [
                            retirement_trial(candidate, count, shape, seed),
                            retirement_trial(candidate, count, shape, seed),
                            retirement_trial(candidate, count, shape, seed),
                        ];
                        ns.sort_unstable();
                        ns[1]
                    };
                    sample(false);
                    sample(true);
                    for block in 0..13 {
                        let aa = block >= 10;
                        let order = if block % 2 == 0 {
                            [false, true, true, false]
                        } else { [true, false, false, true] };
                        for (leg, arm) in order.into_iter().enumerate() {
                            let ns = sample(arm && !aa);
                            println!("RIDER_PAIR count={count} shape={shape} seed={seed} block={block} family={} leg={leg} candidate={arm} ns={ns} exact=1",
                                if aa { "aa" } else { "ab" });
                        }
                    }
                }
            }
        }
    }

    // Event-driven and polling waits consume the same synthetic full-pool
    // state, with submission completion before/after sent publication.
    fn wait_trial(candidate: bool, order: usize, delay_us: u64) -> u64 {
        let wake = RetirementWake::new();
        let sent = AtomicU64::new(0);
        let finished = AtomicU64::new(0);
        let (started_tx, started_rx) = mpsc::sync_channel(0);
        let (published_tx, published_rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                started_tx.send(()).unwrap();
                let ready = || landed(sent.load(Relaxed), finished.load(Relaxed));
                if candidate { wake.wait_until(ready); }
                else {
                    while !ready() { std::thread::sleep(Duration::from_millis(1)); }
                }
                Instant::now()
            });
            started_rx.recv().unwrap();
            if order == 0 { sent.store(12, Relaxed); }
            else { finished.store(12, Relaxed); }
            if candidate { wake.notify(); }
            std::thread::sleep(Duration::from_micros(delay_us));
            let published = Instant::now();
            if order == 0 { finished.store(12, Relaxed); }
            else { sent.store(12, Relaxed); }
            if candidate { wake.notify(); }
            published_tx.send(published).unwrap();
            let observed = waiter.join().unwrap();
            observed.duration_since(published_rx.recv().unwrap()).as_nanos().max(1) as u64
        })
    }

    #[test]
    #[ignore = "physical paired full-pool wake screen"]
    fn rider_wake_actual_ab_aa() {
        for order in 0..2 {
            for delay in [100u64, 500, 1500] {
                for seed in 0..2u64 {
                    let sample = |candidate| {
                        let mut ns = (0..7).map(|i|
                            wait_trial(candidate, order, delay + (seed * 17 + i * 13) % 71)
                        ).collect::<Vec<_>>();
                        ns.sort_unstable();
                        ns[3]
                    };
                    sample(false);
                    sample(true);
                    for block in 0..13 {
                        let aa = block >= 10;
                        let order_arms = if block % 2 == 0 { [false, true, true, false] }
                            else { [true, false, false, true] };
                        for (leg, arm) in order_arms.into_iter().enumerate() {
                            let ns = sample(arm && !aa);
                            println!("RIDER_WAKE_PAIR order={order} delay={delay} seed={seed} block={block} family={} leg={leg} candidate={arm} ns={ns} exact=1",
                                if aa { "aa" } else { "ab" });
                        }
                    }
                }
            }
        }
    }
}
