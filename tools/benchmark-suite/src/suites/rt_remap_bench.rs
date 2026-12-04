use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOADS: [&str; 5] = [
    "raytracing/rt_remap_unchanged",
    "raytracing/rt_remap_sparse_changes",
    "raytracing/rt_remap_streaming_invalidations",
    "raytracing/rt_remap_growth_shrinkage",
    "raytracing/rt_remap_overlapping_submissions",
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
    use std::collections::{BTreeMap, VecDeque};
    use std::hint::black_box;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use crate::env::current_rss_bytes;
    use crate::suites::make_micro_result;
    use remap::{RemapRun, RemapUse, Snapshot, TableCache};

    const BURY_LAG: u64 = 128;

    #[derive(Clone)]
    struct SimPool {
        inner: Arc<Mutex<SimPoolInner>>,
    }

    struct SimPoolInner {
        spare: Vec<(u64, Vec<[u64; 2]>)>,
        spare_bytes: u64,
        live_buffers: usize,
        active_bytes: u64,
        peak_retained_bytes: u64,
        upload_allocs: u64,
        pool_takes: u64,
        retired: VecDeque<(u64, Box<dyn Send>)>,
        next_va: u64,
    }

    struct SimPiece {
        bucket: u64,
        data: Option<Vec<[u64; 2]>>,
        pool: SimPool,
    }

    impl Drop for SimPiece {
        fn drop(&mut self) {
            let Some(data) = self.data.take() else {
                return;
            };
            let mut inner = self.pool.inner.lock().unwrap();
            inner.spare_bytes += self.bucket;
            inner.spare.push((self.bucket, data));
            while inner.spare_bytes > remap::REMAP_TABLE_SPARE_BYTES {
                let (b, _) = inner.spare.remove(0);
                inner.spare_bytes -= b;
                inner.active_bytes -= b;
                inner.live_buffers -= 1;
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
                    live_buffers: 0,
                    active_bytes: 0,
                    peak_retained_bytes: 0,
                    upload_allocs: 0,
                    pool_takes: 0,
                    retired: VecDeque::new(),
                    next_va: 0x1_0000_0000,
                })),
            }
        }

        fn alloc(&self, bytes: u64) -> (SimPiece, u64, *mut u8, u64) {
            let bucket = bytes.max(64 << 10).next_power_of_two();
            let mut inner = self.inner.lock().unwrap();
            inner.pool_takes += 1;
            let mut data = if let Some(pos) = inner.spare.iter().rposition(|(b, _)| *b == bucket) {
                let (b, buf) = inner.spare.swap_remove(pos);
                inner.spare_bytes -= b;
                buf
            } else {
                inner.live_buffers += 1;
                inner.upload_allocs += 1;
                inner.active_bytes += bucket;
                let active = inner.active_bytes;
                inner.peak_retained_bytes = inner.peak_retained_bytes.max(active);
                vec![[0u64; 2]; (bucket / 16) as usize]
            };
            let gpu_va = inner.next_va;
            inner.next_va += bucket;
            let ptr = data.as_mut_ptr().cast::<u8>();
            (
                SimPiece {
                    bucket,
                    data: Some(data),
                    pool: self.clone(),
                },
                gpu_va,
                ptr,
                bucket,
            )
        }

        fn retire_piece(&self, sub: u64, p: SimPiece) {
            self.inner
                .lock()
                .unwrap()
                .retired
                .push_back((sub, Box::new(p)));
        }

        fn retire_snap(&self, sub: u64, s: Arc<Snapshot<SimPiece, SimRefs>>) {
            self.inner
                .lock()
                .unwrap()
                .retired
                .push_back((sub, Box::new(s)));
        }

        fn retire_refs(&self, sub: u64, r: Arc<SimRefs>) {
            self.inner
                .lock()
                .unwrap()
                .retired
                .push_back((sub, Box::new(r)));
        }

        fn bury(&self, finished: u64) {
            loop {
                let item = {
                    let mut inner = self.inner.lock().unwrap();
                    let ready = inner
                        .retired
                        .front()
                        .is_some_and(|(sub, _)| sub.saturating_add(BURY_LAG) <= finished);
                    if ready {
                        inner.retired.pop_front()
                    } else {
                        None
                    }
                };
                if let Some((_, obj)) = item {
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
    }

    struct StepSpec {
        version: u64,
        live_idx: usize,
        run_idx: usize,
        finished: u64,
        probes: [(u64, Option<u64>); 3],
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
        };
        let mut ledger: BTreeMap<u64, u64> = match scenario {
            Scenario::GrowthShrinkage => (1..=512u64)
                .map(|i| (i * 0x1000, 0x8000_0000 + i * 0x100))
                .collect(),
            _ => (1..=scale)
                .map(|i| (i * 0x1000, 0x8000_0000 + i * 0x100))
                .collect(),
        };
        let to_vec = |m: &BTreeMap<u64, u64>| -> Vec<(u64, u64)> {
            m.iter().map(|(&k, &v)| (k, v)).collect()
        };
        let probes_for = |m: &BTreeMap<u64, u64>| -> [(u64, Option<u64>); 3] {
            let first = m.keys().next().copied().unwrap_or(0x1000);
            let last = m.keys().next_back().copied().unwrap_or(0x1000);
            [
                (first, m.get(&first).copied()),
                (last, m.get(&last).copied()),
                (0xDEAD_BEEF_0000, None),
            ]
        };

        let mut versions = vec![to_vec(&ledger)];
        let mut version = 1u64;
        let mut cur_probes = probes_for(&ledger);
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
                Scenario::StreamingInvalidations => {
                    if step % 2 == 0 {
                        for j in 0..256u64 {
                            let id = scale + step * 256 + j + 1;
                            ledger.insert(id * 0x1000, 0xA000_0000 + id * 0x100);
                        }
                    } else {
                        let remove_keys: Vec<u64> = ledger.keys().copied().take(256).collect();
                        for k in remove_keys {
                            ledger.remove(&k);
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
                cur_probes = probes_for(&ledger);
            }
            let run_idx = match scenario {
                Scenario::Unchanged => (step as usize) & 3,
                Scenario::OverlappingSubmissions => (step as usize) & 7,
                _ => (step as usize) & 1,
            };
            let finished =
                sub.saturating_sub(if matches!(scenario, Scenario::OverlappingSubmissions) {
                    6
                } else {
                    2
                });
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

    fn verify_step(
        use_table: &RemapUse<SimPiece, SimRefs>,
        cap: u32,
        probes: &[(u64, Option<u64>); 3],
        hasher: &mut blake3::Hasher,
    ) -> bool {
        let slice = match use_table {
            RemapUse::Shared(snap) => &snap.piece.data.as_ref().unwrap()[..cap as usize],
            RemapUse::Owned { piece, .. } => &piece.data.as_ref().unwrap()[..cap as usize],
        };
        let mut ok = true;
        for &(k, expected) in probes {
            let got = remap::remap_lookup(slice, k);
            ok &= got == expected;
            hasher
                .update(&k.to_le_bytes())
                .update(&got.unwrap_or(0).to_le_bytes());
        }
        ok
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
    ]
    .into_iter()
    .map(|(name, scenario)| {
        let init = Instant::now();
        let data = build_scenario(scenario, scale);
        let init_ms = init.elapsed().as_secs_f64() * 1e3;

        // Deterministic correctness & digest pass outside the timed measurement loop.
        let mut correct = true;
        let mut hasher = blake3::Hasher::new();
        {
            let pool = SimPool::new();
            let mut cache = TableCache::<SimPiece, SimRefs>::default();
            let mut runs: Vec<RemapRun<SimPiece, SimRefs>> =
                (0..8).map(|_| RemapRun::default()).collect();
            let mut tlas_refs: Vec<Option<Arc<SimRefs>>> = (0..4).map(|_| None).collect();
            for (idx, step) in data.steps.iter().enumerate() {
                let sub = idx as u64 + 1;
                let live_ref = &data.versions[step.live_idx];
                let cap = remap::table_cap(live_ref.len());
                let Some(used) = cache.prepare_remap(
                    step.version,
                    reuse,
                    || {
                        let live = live_ref.clone();
                        let hosts: Vec<u64> = live_ref.iter().map(|&(_, h)| h).collect();
                        (live, hosts, 0)
                    },
                    |named, hosts| SimRefs {
                        _blases: named.iter().map(|&i| hosts[i]).collect(),
                    },
                    |bytes| Some(pool.alloc(bytes)),
                    |r| pool.retire_refs(sub, r),
                    |s| pool.retire_snap(sub, s),
                ) else {
                    correct = false;
                    break;
                };
                correct &= verify_step(&used, cap, &step.probes, &mut hasher);
                let mut args = (0u64, 0u32);
                let (refs, _, _) = runs[step.run_idx].bind(
                    used,
                    sub,
                    step.finished,
                    |va, mask| args = (va, mask),
                    |p| pool.retire_piece(sub, p),
                    |s| pool.retire_snap(sub, s),
                    |r| pool.retire_refs(sub, r),
                );
                black_box(args);
                if let Some(old_tlas) = tlas_refs[idx & 3].replace(refs) {
                    pool.retire_refs(sub, old_tlas);
                }
                pool.bury(step.finished);
            }
            drop(cache);
            drop(runs);
            drop(tlas_refs);
            pool.bury(u64::MAX);
            let inner = pool.inner.lock().unwrap();
            correct &=
                inner.retired.is_empty() && inner.spare_bytes <= remap::REMAP_TABLE_SPARE_BYTES;
        }
        let digest = hasher.finalize().to_hex().to_string();

        let mut samples = Vec::with_capacity(measured);
        let mut last_copied = 0u64;
        let mut last_allocs = 0u64;
        let mut last_takes = 0u64;
        let mut last_hits = 0u64;
        let mut last_misses = 0u64;
        let mut last_peak_retained = 0u64;
        let mut last_end_retained = 0u64;
        let mut last_arg_writes = 0u64;
        let mut last_rewritten = 0u64;

        for pass in 0..warmup + measured {
            let pool = SimPool::new();
            let mut cache = TableCache::<SimPiece, SimRefs>::default();
            let mut runs: Vec<RemapRun<SimPiece, SimRefs>> =
                (0..8).map(|_| RemapRun::default()).collect();
            let mut tlas_refs: Vec<Option<Arc<SimRefs>>> = (0..4).map(|_| None).collect();
            let mut arg_writes = 0u64;
            let mut rewritten_cnt = 0u64;

            let started = Instant::now();
            for (idx, step) in data.steps.iter().enumerate() {
                let sub = idx as u64 + 1;
                let live_ref = &data.versions[step.live_idx];
                let Some(used) = cache.prepare_remap(
                    step.version,
                    reuse,
                    || {
                        let live = live_ref.clone();
                        let hosts: Vec<u64> = live_ref.iter().map(|&(_, h)| h).collect();
                        (live, hosts, 0)
                    },
                    |named, hosts| SimRefs {
                        _blases: named.iter().map(|&i| hosts[i]).collect(),
                    },
                    |bytes| Some(pool.alloc(bytes)),
                    |r| pool.retire_refs(sub, r),
                    |s| pool.retire_snap(sub, s),
                ) else {
                    correct = false;
                    break;
                };
                let mut args = (0u64, 0u32);
                let (refs, wrote, rewritten) = runs[step.run_idx].bind(
                    used,
                    sub,
                    step.finished,
                    |va, mask| args = (va, mask),
                    |p| pool.retire_piece(sub, p),
                    |s| pool.retire_snap(sub, s),
                    |r| pool.retire_refs(sub, r),
                );
                black_box(args);
                arg_writes += u64::from(wrote);
                rewritten_cnt += u64::from(rewritten);
                if let Some(old_tlas) = tlas_refs[idx & 3].replace(refs) {
                    pool.retire_refs(sub, old_tlas);
                }
                pool.bury(step.finished);
            }
            if pass >= warmup {
                samples.push(started.elapsed().as_secs_f64() * 1e3);
            }

            let stats = cache.stats;
            let peak_retained = pool.inner.lock().unwrap().peak_retained_bytes;
            drop(cache);
            drop(runs);
            drop(tlas_refs);
            pool.bury(u64::MAX);

            let inner = pool.inner.lock().unwrap();
            correct &=
                inner.retired.is_empty() && inner.spare_bytes <= remap::REMAP_TABLE_SPARE_BYTES;
            last_copied = stats.copied_bytes;
            last_allocs = inner.upload_allocs;
            last_takes = inner.pool_takes;
            last_hits = stats.snapshot_hits;
            last_misses = stats.snapshot_misses;
            last_peak_retained = peak_retained;
            last_end_retained = inner.active_bytes;
            last_arg_writes = arg_writes;
            last_rewritten = rewritten_cnt;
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
            (!correct).then(|| "RT remap table mismatch or leaked retired resource".into()),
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
            ("pool_takes".into(), last_takes.to_string()),
            ("peak_retained_bytes".into(), last_peak_retained.to_string()),
            ("end_retained_bytes".into(), last_end_retained.to_string()),
            ("indirect_arg_writes".into(), last_arg_writes.to_string()),
            ("rewritten_in_flight".into(), last_rewritten.to_string()),
            ("gpu_patch_dispatches".into(), "0".into()),
            ("gpu_extra_barriers".into(), "0".into()),
            (
                "production_type".into(),
                "crates/victory-gpu/src/hwrt/remap.rs::TableCache".into(),
            ),
        ]);
        result
    })
    .collect()
}
