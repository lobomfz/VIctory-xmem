use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOADS: [&str; 6] = [
    "raytracing/rt_remap_unchanged",
    "raytracing/rt_remap_sparse_changes",
    "raytracing/rt_remap_streaming_invalidations",
    "raytracing/rt_remap_growth_shrinkage",
    "raytracing/rt_remap_overlapping_submissions",
    "raytracing/rt_remap_sustained_streaming",
];

#[cfg(not(has_rt_remap_snapshots))]
pub(super) fn benches(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    WORKLOADS
        .iter()
        .map(|name| {
            super::make_unsupported_result(
                SuiteId::Raytracing,
                name,
                ctx.seed,
                false,
                "production RT remap snapshot cache unavailable",
            )
        })
        .collect()
}

#[cfg(has_rt_remap_snapshots)]
#[path = "../../../../crates/victory-gpu/src/hwrt/remap.rs"]
#[allow(dead_code)]
mod remap;

#[cfg(has_rt_remap_snapshots)]
pub(super) fn benches(ctx: &RunCtx<'_>) -> Vec<BenchmarkResult> {
    use std::collections::{BTreeMap, HashMap, VecDeque};
    use std::hint::black_box;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use crate::env::current_rss_bytes;
    use crate::suites::make_micro_result;
    use remap::{RemapRun, Snapshot, TableCache};

    const BURY_LAG: u64 = 128;
    // Match production `HwRtManager::tables` (`LEASE_SPARE = 256 MiB`) identically
    // across both modes so the benchmark isolates snapshot reuse.
    const POOL_SPARE_LIMIT: u64 = 256 << 20;

    #[derive(Clone)]
    struct SimPool {
        inner: Arc<Mutex<SimPoolInner>>,
    }

    struct SimPoolInner {
        spare: Vec<(u64, u64, Vec<[u64; 2]>)>,
        spare_bytes: u64,
        retired_bytes: u64,
        live_bytes: u64,
        peak_live_bytes: u64,
        peak_spare_bytes: u64,
        peak_retired_bytes: u64,
        upload_allocs: u64,
        pool_reuses: u64,
        retired: VecDeque<(u64, Option<(u64, u64)>, Box<dyn Send>)>,
        retired_buffers: HashMap<u64, usize>,
        // Live GPU-addressable upload buffers currently not yet destroyed (`gpu_va -> snapshot slice`).
        by_va: HashMap<u64, Arc<Mutex<Vec<[u64; 2]>>>>,
        next_va: u64,
    }

    struct SimPiece {
        gpu_va: u64,
        bucket: u64,
        buf: Option<Arc<Mutex<Vec<[u64; 2]>>>>,
        pool: SimPool,
    }

    impl Drop for SimPiece {
        fn drop(&mut self) {
            let Some(buf) = self.buf.take() else {
                return;
            };
            let data = std::mem::take(&mut *buf.lock().unwrap());
            let mut inner = self.pool.inner.lock().unwrap();
            inner.spare_bytes += self.bucket;
            inner.peak_spare_bytes = inner.peak_spare_bytes.max(inner.spare_bytes);
            inner.spare.push((self.bucket, self.gpu_va, data));
            while inner.spare_bytes > POOL_SPARE_LIMIT {
                let (b, va, _) = inner.spare.remove(0);
                inner.spare_bytes -= b;
                inner.live_bytes -= b;
                inner.by_va.remove(&va);
            }
        }
    }

    struct SimRefs {
        _blases: Vec<u64>,
    }

    impl SimPool {
        fn new() -> Self {
            Self {
                inner: Arc::new(Mutex::new(SimPoolInner {
                    spare: Vec::new(),
                    spare_bytes: 0,
                    retired_bytes: 0,
                    live_bytes: 0,
                    peak_live_bytes: 0,
                    peak_spare_bytes: 0,
                    peak_retired_bytes: 0,
                    upload_allocs: 0,
                    pool_reuses: 0,
                    retired: VecDeque::new(),
                    retired_buffers: HashMap::new(),
                    by_va: HashMap::new(),
                    next_va: 0x1_0000_0000,
                })),
            }
        }

        fn alloc_and_write(&self, entries: &[[u64; 2]]) -> (SimPiece, u64, u64) {
            let bytes = std::mem::size_of_val(entries) as u64;
            let bucket = bytes.max(64 << 10).next_power_of_two();
            let mut inner = self.inner.lock().unwrap();
            let (gpu_va, mut data) =
                if let Some(pos) = inner.spare.iter().rposition(|(b, ..)| *b == bucket) {
                    let (b, va, buf) = inner.spare.swap_remove(pos);
                    inner.spare_bytes -= b;
                    inner.pool_reuses += 1;
                    (va, buf)
                } else {
                    let va = inner.next_va;
                    inner.next_va += bucket;
                    inner.upload_allocs += 1;
                    inner.live_bytes += bucket;
                    let live = inner.live_bytes;
                    inner.peak_live_bytes = inner.peak_live_bytes.max(live);
                    (va, vec![[0u64; 2]; (bucket / 16) as usize])
                };
            data[..entries.len()].copy_from_slice(entries);
            let buf = Arc::new(Mutex::new(data));
            inner.by_va.insert(gpu_va, Arc::clone(&buf));
            (
                SimPiece {
                    gpu_va,
                    bucket,
                    buf: Some(buf),
                    pool: self.clone(),
                },
                gpu_va,
                bucket,
            )
        }

        fn retire_piece(&self, sub: u64, p: SimPiece) {
            self.retire(sub, Some((p.gpu_va, p.bucket)), p);
        }

        fn retire_snap(&self, sub: u64, s: Arc<Snapshot<SimPiece, SimRefs>>) {
            self.retire(sub, Some((s.gpu_va, s.bucket)), s);
        }

        fn retire(&self, sub: u64, buffer: Option<(u64, u64)>, item: impl Send + 'static) {
            let mut inner = self.inner.lock().unwrap();
            if let Some((va, bytes)) = buffer {
                // Cache and list references can retire the same snapshot
                // separately. Its address cannot be recycled until both drop.
                let count = inner.retired_buffers.entry(va).or_default();
                *count += 1;
                if *count == 1 {
                    inner.retired_bytes += bytes;
                    inner.peak_retired_bytes = inner.peak_retired_bytes.max(inner.retired_bytes);
                }
            }
            inner.retired.push_back((sub, buffer, Box::new(item)));
        }

        fn retire_refs(&self, sub: u64, r: Arc<SimRefs>) {
            self.retire(sub, None, r);
        }

        fn read_gpu_table(&self, gpu_va: u64, mask: u32, key: u64) -> Option<Option<u64>> {
            let buf = self.inner.lock().unwrap().by_va.get(&gpu_va).cloned()?;
            let guard = buf.lock().unwrap();
            let cap = mask as usize + 1;
            if guard.len() < cap {
                return None;
            }
            Some(remap::remap_lookup(&guard[..cap], key))
        }

        fn bury(&self, finished: u64) {
            loop {
                let item = {
                    let mut inner = self.inner.lock().unwrap();
                    let ready = inner
                        .retired
                        .front()
                        .is_some_and(|(sub, ..)| sub.saturating_add(BURY_LAG) <= finished);
                    if ready {
                        let (_, buffer, obj) = inner.retired.pop_front().unwrap();
                        if let Some((va, bytes)) = buffer {
                            let count = inner.retired_buffers.get_mut(&va).expect("retired buffer");
                            *count -= 1;
                            if *count == 0 {
                                inner.retired_buffers.remove(&va);
                                inner.retired_bytes -= bytes;
                            }
                        }
                        Some(obj)
                    } else {
                        None
                    }
                };
                if let Some(obj) = item {
                    drop(obj);
                } else {
                    break;
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    enum Scenario {
        Unchanged,
        SparseChanges,
        StreamingInvalidations,
        GrowthShrinkage,
        OverlappingSubmissions,
        SustainedStreaming,
    }

    struct StepSpec {
        version: u64,
        live_idx: usize,
        run_idx: usize,
        finished: u64,
        probes: [(u64, Option<u64>); 4],
    }

    struct ScenarioData {
        versions: Vec<Vec<(u64, u64)>>,
        steps: Vec<StepSpec>,
    }

    fn build_scenario(scenario: Scenario, scale: u64) -> ScenarioData {
        let remaps_per_pass: u64 = match scenario {
            Scenario::Unchanged => 24,
            Scenario::SparseChanges => 24,
            Scenario::StreamingInvalidations => 20,
            Scenario::GrowthShrinkage => 24,
            Scenario::OverlappingSubmissions => 32,
            // Exceeds BURY_LAG = 128 to exercise steady-state streaming and pool reuse.
            Scenario::SustainedStreaming => 192,
        };
        let mut ledger: BTreeMap<u64, u64> = match scenario {
            Scenario::GrowthShrinkage => (1..=512u64)
                .map(|i| (i * 0x1000, 0x8000_0000 + i * 0x100))
                .collect(),
            _ => (1..=scale)
                .map(|i| (i * 0x1000, 0x8000_0000 + i * 0x100))
                .collect(),
        };
        let mut retired_keys: Vec<u64> = Vec::new();
        let to_vec = |m: &BTreeMap<u64, u64>| -> Vec<(u64, u64)> {
            m.iter().map(|(&k, &v)| (k, v)).collect()
        };
        let probes_for = |m: &BTreeMap<u64, u64>, removed: &[u64]| -> [(u64, Option<u64>); 4] {
            let first = m.keys().next().copied().unwrap_or(0x1000);
            let mid = m.keys().nth(m.len() / 2).copied().unwrap_or(first);
            let last = m.keys().next_back().copied().unwrap_or(0x1000);
            let gone = removed.last().copied().unwrap_or(0xDEAD_BEEF_0000);
            [
                (first, m.get(&first).copied()),
                (mid, m.get(&mid).copied()),
                (last, m.get(&last).copied()),
                (gone, m.get(&gone).copied()),
            ]
        };

        let mut versions = vec![to_vec(&ledger)];
        let mut version = 1u64;
        let mut cur_probes = probes_for(&ledger, &retired_keys);
        let mut steps = Vec::with_capacity(remaps_per_pass as usize);

        for step in 0..remaps_per_pass {
            let sub = step + 1;
            let mut changed = false;
            match scenario {
                Scenario::Unchanged => {}
                Scenario::SparseChanges => {
                    if step > 0 && step % 4 == 0 {
                        let k = (step / 4) * 0x1000;
                        ledger.insert(k, 0x9000_0000 + step * 0x100);
                        let extra_k = (scale + step) * 0x1000;
                        ledger.insert(extra_k, 0x9000_0000 + extra_k);
                        changed = true;
                    }
                }
                Scenario::StreamingInvalidations | Scenario::SustainedStreaming => {
                    if step % 2 == 0 {
                        for j in 0..128u64 {
                            let id = scale + step * 128 + j + 1;
                            ledger.insert(id * 0x1000, 0xA000_0000 + id * 0x100);
                        }
                    } else {
                        let remove_keys: Vec<u64> = ledger.keys().copied().take(128).collect();
                        for k in remove_keys {
                            ledger.remove(&k);
                            retired_keys.push(k);
                        }
                    }
                    changed = true;
                }
                Scenario::GrowthShrinkage => {
                    if step < 12 && step % 3 == 0 {
                        let target = (scale * ((step / 3) + 1)) / 2;
                        for i in 513..=target {
                            ledger.insert(i * 0x1000, 0xB000_0000 + i * 0x100);
                        }
                        changed = true;
                    } else if step >= 12 && step % 3 == 0 {
                        let cut = ledger.len().saturating_sub(512);
                        let drop_keys: Vec<u64> =
                            ledger.keys().rev().copied().take(cut / 2 + 128).collect();
                        for k in drop_keys {
                            if ledger.len() > 512 {
                                ledger.remove(&k);
                                retired_keys.push(k);
                            }
                        }
                        changed = true;
                    }
                }
                Scenario::OverlappingSubmissions => {
                    if step == 8 || step == 16 || step == 24 {
                        let base = scale + step * 32;
                        for j in 0..32u64 {
                            ledger.insert((base + j) * 0x1000, 0xC000_0000 + j * 0x100);
                        }
                        changed = true;
                    }
                }
            }
            if changed {
                version += 1;
                versions.push(to_vec(&ledger));
                cur_probes = probes_for(&ledger, &retired_keys);
            }
            let run_idx = match scenario {
                Scenario::Unchanged => (step as usize) & 3,
                Scenario::OverlappingSubmissions | Scenario::SustainedStreaming => {
                    (step as usize) & 7
                }
                _ => (step as usize) & 1,
            };
            let finished = sub.saturating_sub(
                if matches!(
                    scenario,
                    Scenario::OverlappingSubmissions | Scenario::SustainedStreaming
                ) {
                    6
                } else {
                    2
                },
            );
            steps.push(StepSpec {
                version,
                live_idx: versions.len() - 1,
                run_idx,
                finished,
                probes: cur_probes,
            });
        }
        ScenarioData { versions, steps }
    }

    let reuse = remap::enabled(std::env::var_os("VICTORY_HW_RT_REMAP_SNAPSHOTS").as_deref());
    let (warmup, measured, scale) = ctx.micro_counts(2_048, 4_096, 8_192);
    let scale = scale as u64;

    [
        (WORKLOADS[0], Scenario::Unchanged),
        (WORKLOADS[1], Scenario::SparseChanges),
        (WORKLOADS[2], Scenario::StreamingInvalidations),
        (WORKLOADS[3], Scenario::GrowthShrinkage),
        (WORKLOADS[4], Scenario::OverlappingSubmissions),
        (WORKLOADS[5], Scenario::SustainedStreaming),
    ]
    .into_iter()
    .map(|(name, scenario)| {
        let init = Instant::now();
        let data = build_scenario(scenario, scale);
        let init_ms = init.elapsed().as_secs_f64() * 1e3;

        // Deterministic oracle + delayed-GPU-read correctness pass outside timing.
        let mut correct = true;
        let mut hasher = blake3::Hasher::new();
        {
            let pool = SimPool::new();
            let mut cache = TableCache::<SimPiece, SimRefs>::default();
            let mut runs: Vec<RemapRun<SimPiece, SimRefs>> =
                (0..8).map(|_| RemapRun::default()).collect();
            let list_args = std::cell::RefCell::new(vec![(0u64, 0u32); 8]);
            let mut tlas_refs: Vec<Option<Arc<SimRefs>>> = (0..4).map(|_| None).collect();
            let mut sim_finished = 0u64;
            let mut in_flight: VecDeque<(u64, usize, [(u64, Option<u64>); 4])> = VecDeque::new();

            for (idx, step) in data.steps.iter().enumerate() {
                let sub = idx as u64 + 1;
                let live_ref = &data.versions[step.live_idx];
                let Some(used) = cache.prepare_remap(
                    step.version,
                    reuse,
                    |buf| {
                        buf.extend_from_slice(live_ref);
                        let hosts: Vec<u64> = live_ref.iter().map(|&(_, h)| h).collect();
                        (hosts, 0)
                    },
                    |named, hosts| SimRefs {
                        _blases: named.iter().map(|&i| hosts[i]).collect(),
                    },
                    |entries| Some(pool.alloc_and_write(entries)),
                    |r| pool.retire_refs(sub, r),
                    |s| pool.retire_snap(sub, s),
                ) else {
                    correct = false;
                    break;
                };
                let run_idx = step.run_idx;
                let out = runs[run_idx].bind(
                    used,
                    sub,
                    sim_finished,
                    |wait_sub| {
                        // Drain queued GPU reads up to `wait_sub` when bind waits for prior use.
                        while in_flight.front().is_some_and(|(s, ..)| *s <= wait_sub) {
                            let (s, r_idx, probes) = in_flight.pop_front().unwrap();
                            let (va, mask) = list_args.borrow()[r_idx];
                            for &(k, expected) in &probes {
                                let got = pool.read_gpu_table(va, mask, k).flatten();
                                correct &= got == expected;
                                hasher
                                    .update(&k.to_le_bytes())
                                    .update(&got.unwrap_or(0).to_le_bytes());
                            }
                            sim_finished = sim_finished.max(s);
                        }
                    },
                    |va, mask| list_args.borrow_mut()[run_idx] = (va, mask),
                    |p| pool.retire_piece(sub, p),
                    |s| pool.retire_snap(sub, s),
                    |r| pool.retire_refs(sub, r),
                );
                in_flight.push_back((sub, run_idx, step.probes));
                if let Some(old_tlas) = tlas_refs[idx & 3].replace(out.refs) {
                    pool.retire_refs(sub, old_tlas);
                }
                while in_flight.front().is_some_and(|(s, ..)| *s <= step.finished) {
                    let (s, r_idx, probes) = in_flight.pop_front().unwrap();
                    let (va, mask) = list_args.borrow()[r_idx];
                    for &(k, expected) in &probes {
                        let got = pool.read_gpu_table(va, mask, k).flatten();
                        correct &= got == expected;
                        hasher
                            .update(&k.to_le_bytes())
                            .update(&got.unwrap_or(0).to_le_bytes());
                    }
                    sim_finished = sim_finished.max(s);
                }
                pool.bury(sim_finished);
            }
            // Flush remaining in-flight GPU reads and test OOM fallback preservation.
            while let Some((s, r_idx, probes)) = in_flight.pop_front() {
                let (va, mask) = list_args.borrow()[r_idx];
                for &(k, expected) in &probes {
                    let got = pool.read_gpu_table(va, mask, k).flatten();
                    correct &= got == expected;
                    hasher
                        .update(&k.to_le_bytes())
                        .update(&got.unwrap_or(0).to_le_bytes());
                }
                sim_finished = sim_finished.max(s);
            }
            let saved_arg = list_args.borrow()[0];
            let saved_refs = runs[0].current_refs();
            let oom = cache.prepare_remap(
                u64::MAX,
                reuse,
                |buf| {
                    buf.push((0x9999_0000, 0xD000_0000));
                    (vec![0xD000_0000], 0)
                },
                |_, h| SimRefs { _blases: h.clone() },
                |_| None,
                |_| {},
                |_| {},
            );
            correct &= oom.is_none()
                && list_args.borrow()[0] == saved_arg
                && runs[0].current_refs().is_some() == saved_refs.is_some();

            drop(cache);
            drop(runs);
            drop(tlas_refs);
            pool.bury(u64::MAX);
            let inner = pool.inner.lock().unwrap();
            correct &= inner.retired.is_empty()
                && inner.retired_buffers.is_empty()
                && inner.retired_bytes == 0
                && inner.peak_retired_bytes <= inner.peak_live_bytes
                && inner.spare_bytes <= POOL_SPARE_LIMIT;
        }
        let digest = hasher.finalize().to_hex().to_string();

        let mut samples = Vec::with_capacity(measured);
        let mut last_copied = 0u64;
        let mut last_allocs = 0u64;
        let mut last_reuses = 0u64;
        let mut last_hits = 0u64;
        let mut last_misses = 0u64;
        let mut last_live_peak = 0u64;
        let mut last_spare_peak = 0u64;
        let mut last_retired_peak = 0u64;
        let mut last_end_live = 0u64;
        let mut last_arg_writes = 0u64;
        let mut last_waited = 0u64;
        let mut last_conflicts = 0u64;

        for pass in 0..warmup + measured {
            let pool = SimPool::new();
            let mut cache = TableCache::<SimPiece, SimRefs>::default();
            let mut runs: Vec<RemapRun<SimPiece, SimRefs>> =
                (0..8).map(|_| RemapRun::default()).collect();
            let mut list_args: Vec<(u64, u32)> = vec![(0, 0); 8];
            let mut tlas_refs: Vec<Option<Arc<SimRefs>>> = (0..4).map(|_| None).collect();
            let mut arg_writes = 0u64;
            let mut waited_cnt = 0u64;
            let mut conflict_cnt = 0u64;

            let started = Instant::now();
            for (idx, step) in data.steps.iter().enumerate() {
                let sub = idx as u64 + 1;
                let live_ref = &data.versions[step.live_idx];
                let Some(used) = cache.prepare_remap(
                    step.version,
                    reuse,
                    |buf| {
                        buf.extend_from_slice(live_ref);
                        let hosts: Vec<u64> = live_ref.iter().map(|&(_, h)| h).collect();
                        (hosts, 0)
                    },
                    |named, hosts| SimRefs {
                        _blases: named.iter().map(|&i| hosts[i]).collect(),
                    },
                    |entries| Some(pool.alloc_and_write(entries)),
                    |r| pool.retire_refs(sub, r),
                    |s| pool.retire_snap(sub, s),
                ) else {
                    correct = false;
                    break;
                };
                let run_idx = step.run_idx;
                let out = runs[run_idx].bind(
                    used,
                    sub,
                    step.finished,
                    |_| {},
                    |va, mask| list_args[run_idx] = (va, mask),
                    |p| pool.retire_piece(sub, p),
                    |s| pool.retire_snap(sub, s),
                    |r| pool.retire_refs(sub, r),
                );
                black_box(list_args[run_idx]);
                arg_writes += u64::from(out.args_written);
                waited_cnt += u64::from(out.waited_prior);
                conflict_cnt += u64::from(out.same_sub_conflict);
                if let Some(old_tlas) = tlas_refs[idx & 3].replace(out.refs) {
                    pool.retire_refs(sub, old_tlas);
                }
                pool.bury(step.finished);
            }
            if pass >= warmup {
                samples.push(started.elapsed().as_secs_f64() * 1e3);
            }

            let stats = cache.stats;
            drop(cache);
            drop(runs);
            drop(tlas_refs);
            pool.bury(u64::MAX);

            let inner = pool.inner.lock().unwrap();
            correct &= inner.retired.is_empty() && inner.spare_bytes <= POOL_SPARE_LIMIT;
            last_copied = stats.copied_bytes;
            last_allocs = inner.upload_allocs;
            last_reuses = inner.pool_reuses;
            last_hits = stats.snapshot_hits;
            last_misses = stats.snapshot_misses;
            last_live_peak = inner.peak_live_bytes;
            last_spare_peak = inner.peak_spare_bytes;
            last_retired_peak = inner.peak_retired_bytes;
            last_end_live = inner.live_bytes;
            last_arg_writes = arg_writes;
            last_waited = waited_cnt;
            last_conflicts = conflict_cnt;
        }

        let mut result = make_micro_result(
            SuiteId::Raytracing,
            name,
            ctx.seed,
            false,
            init_ms,
            0.0,
            warmup,
            samples,
            data.steps.len() as u64,
            None,
            correct,
            digest,
            (!correct).then(|| {
                "RT remap oracle mismatch, premature arg mutation, or leaked buffer".into()
            }),
            None,
            None,
            None,
            None,
            current_rss_bytes(),
            None,
        );
        result.extra.extend([
            ("reuse_snapshots".into(), reuse.to_string()),
            ("snapshot_hits".into(), last_hits.to_string()),
            ("snapshot_misses".into(), last_misses.to_string()),
            ("copied_bytes".into(), last_copied.to_string()),
            ("upload_allocs".into(), last_allocs.to_string()),
            ("pool_reuses".into(), last_reuses.to_string()),
            ("live_bytes_peak".into(), last_live_peak.to_string()),
            ("spare_bytes_peak".into(), last_spare_peak.to_string()),
            ("retired_bytes_peak".into(), last_retired_peak.to_string()),
            ("end_live_bytes".into(), last_end_live.to_string()),
            ("indirect_arg_writes".into(), last_arg_writes.to_string()),
            ("waited_prior".into(), last_waited.to_string()),
            ("same_sub_conflicts".into(), last_conflicts.to_string()),
            ("modeled_gpu_patch_dispatches".into(), "0".into()),
            ("modeled_gpu_extra_barriers".into(), "0".into()),
            (
                "production_type".into(),
                "crates/victory-gpu/src/hwrt/remap.rs::TableCache".into(),
            ),
        ]);
        result
    })
    .collect()
}
