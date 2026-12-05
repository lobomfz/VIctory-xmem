use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use crate::adapter::AdapterOutcome;
use crate::env::current_rss_bytes;
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_error_result, make_micro_result, make_unsupported_result};

pub fn run(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    let mut results = vec![
        bench_worker_pool_and_fences(ctx),
        bench_xasync_and_d3d12x_fence(ctx),
        super::asking_ranges_bench::bench(ctx),
        super::barrier_plan_bench::bench(ctx),
        bench_gpu_barrier_and_fence(ctx),
    ];
    results.extend(super::clean_watch_bench::bench(ctx));
    results
}

/// Cross-platform producer-consumer work queue + atomic fence signaling
/// measuring synchronization and condvar wake overhead without artificial delays.
pub fn run_worker_fence_sync(tasks: usize, workers: usize) -> (usize, u64, f64) {
    struct QueueState {
        pending: VecDeque<usize>,
        closed: bool,
    }
    let state = Arc::new((
        Mutex::new(QueueState {
            pending: VecDeque::with_capacity(tasks),
            closed: false,
        }),
        Condvar::new(),
    ));
    let done = Arc::new(AtomicUsize::new(0));
    let fence = Arc::new(AtomicU64::new(0));
    let done_wake = Arc::new((Mutex::new(false), Condvar::new()));

    let mut handles = Vec::with_capacity(workers);
    for _ in 0..workers {
        let st = Arc::clone(&state);
        let d = Arc::clone(&done);
        let f = Arc::clone(&fence);
        let dw = Arc::clone(&done_wake);
        handles.push(std::thread::spawn(move || loop {
            let item = {
                let mut guard = st.0.lock().unwrap();
                loop {
                    if let Some(x) = guard.pending.pop_front() {
                        break Some(x);
                    }
                    if guard.closed {
                        break None;
                    }
                    guard = st.1.wait(guard).unwrap();
                }
            };
            let Some(x) = item else { break };
            let prev = d.fetch_add(1, Ordering::AcqRel) + 1;
            f.fetch_max(prev as u64, Ordering::Release);
            let _ = x.wrapping_mul(0x9e37_79b9);
            if prev == tasks {
                let mut fin = dw.0.lock().unwrap();
                *fin = true;
                dw.1.notify_all();
            }
        }));
    }

    let sync_start = Instant::now();
    {
        let mut guard = state.0.lock().unwrap();
        for i in 0..tasks {
            guard.pending.push_back(i);
        }
        guard.closed = true;
        state.1.notify_all();
    }
    {
        let mut fin = done_wake.0.lock().unwrap();
        while !*fin {
            fin = done_wake.1.wait(fin).unwrap();
        }
    }
    let sync_ms = sync_start.elapsed().as_secs_f64() * 1000.0;
    for h in handles {
        let _ = h.join();
    }
    (done.load(Ordering::Acquire), fence.load(Ordering::Acquire), sync_ms)
}

fn bench_worker_pool_and_fences(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let (warmup, measured, tasks) = ctx.micro_counts(256, 1024, 2048);
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4))
        .unwrap_or(2);

    for _ in 0..warmup {
        let (done, fence, _) = run_worker_fence_sync(tasks, workers);
        if done != tasks || fence != tasks as u64 {
            return make_error_result(
                SuiteId::Sync,
                "sync/worker_pool_and_fences",
                ctx.seed,
                false,
                format!("warmup sync mismatch: done={done}, fence={fence}"),
            );
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut sync_samples = Vec::with_capacity(measured);
    let mut correctness_ok = true;
    let mut last_fence = 0u64;
    for _ in 0..measured {
        let t = Instant::now();
        let (done, fence, sync_ms) = run_worker_fence_sync(tasks, workers);
        samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        sync_samples.push(sync_ms);
        last_fence = fence;
        if done != tasks || fence != tasks as u64 {
            correctness_ok = false;
        }
    }

    let avg_sync = sync_samples.iter().sum::<f64>() / sync_samples.len().max(1) as f64;
    make_micro_result(
        SuiteId::Sync,
        "sync/worker_pool_and_fences",
        ctx.seed,
        false,
        0.0,
        0.0,
        warmup,
        samples_ms,
        tasks as u64,
        None,
        correctness_ok,
        format!("tasks={tasks}:fence={last_fence}"),
        (!correctness_ok).then(|| "worker pool fence mismatch".to_owned()),
        Some(avg_sync),
        None,
        None,
        Some(tasks as u64),
        current_rss_bytes(),
        None,
    )
}

fn bench_xasync_and_d3d12x_fence(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let (warmup, measured, tasks) = ctx.micro_counts(128, 512, 1024);

    for _ in 0..warmup {
        match ctx.adapter.sync_fence_and_queue(tasks, 4) {
            AdapterOutcome::Unsupported(reason) => {
                return make_unsupported_result(
                    SuiteId::Sync,
                    "sync/xasync_and_d3d12x_fence",
                    ctx.seed,
                    false,
                    reason,
                );
            }
            AdapterOutcome::Ok(Err(e)) => {
                return make_error_result(
                    SuiteId::Sync,
                    "sync/xasync_and_d3d12x_fence",
                    ctx.seed,
                    false,
                    format!("sync/queue warmup failed: {e:#}"),
                );
            }
            AdapterOutcome::Ok(Ok(_)) => {}
        }
    }

    let mut samples_ms = Vec::with_capacity(measured);
    let mut sync_samples = Vec::with_capacity(measured);
    let mut correctness_ok = true;
    let mut last_signals = 0u64;

    for _ in 0..measured {
        let t = Instant::now();
        match ctx.adapter.sync_fence_and_queue(tasks, 4) {
            AdapterOutcome::Unsupported(reason) => {
                return make_unsupported_result(
                    SuiteId::Sync,
                    "sync/xasync_and_d3d12x_fence",
                    ctx.seed,
                    false,
                    reason,
                );
            }
            AdapterOutcome::Ok(Ok(out)) => {
                samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                sync_samples.push(out.sync_ms);
                last_signals = out.fence_signals;
                if out.tasks_completed != tasks {
                    correctness_ok = false;
                }
            }
            AdapterOutcome::Ok(Err(e)) => {
                return make_error_result(
                    SuiteId::Sync,
                    "sync/xasync_and_d3d12x_fence",
                    ctx.seed,
                    false,
                    format!("sync/queue error: {e:#}"),
                );
            }
        }
    }

    let avg_sync = sync_samples.iter().sum::<f64>() / sync_samples.len().max(1) as f64;
    make_micro_result(
        SuiteId::Sync,
        "sync/xasync_and_d3d12x_fence",
        ctx.seed,
        false,
        0.0,
        0.0,
        warmup,
        samples_ms,
        tasks as u64,
        None,
        correctness_ok,
        format!("tasks={tasks}:signals={last_signals}"),
        (!correctness_ok).then(|| "task completion count mismatch".to_owned()),
        Some(avg_sync),
        None,
        None,
        Some(tasks as u64),
        current_rss_bytes(),
        None,
    )
}

fn bench_gpu_barrier_and_fence(ctx: &RunCtx<'_>) -> BenchmarkResult {
    make_unsupported_result(
        SuiteId::Sync,
        "sync/gpu_barrier_and_fence",
        ctx.seed,
        true,
        if ctx.gpu.available {
            "standalone D3D12 command queue barrier/fence benchmark requires Windows host device"
        } else {
            &ctx.gpu.reason
        },
    )
}
