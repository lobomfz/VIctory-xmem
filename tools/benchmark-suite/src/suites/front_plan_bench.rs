use std::collections::BTreeMap;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use crate::env::current_rss_bytes;
use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::{RunCtx, make_micro_result};

const WORKLOAD: &str = "memory/submission_front_plan";

#[cfg(has_front_plan)]
#[path = "../../../../crates/victory-gpu/src/host/front_plan.rs"]
#[allow(dead_code)]
mod front_plan;

#[cfg(not(has_front_plan))]
mod front_plan {
    use std::sync::Arc;

    #[derive(Clone, Default)]
    pub(crate) struct ListFront<S, T> {
        pub(crate) copies: Vec<(usize, S, usize, usize)>,
        pub(crate) textures: Vec<(usize, T)>,
    }

    impl<S, T> ListFront<S, T> {
        pub(crate) fn is_empty(&self) -> bool {
            self.copies.is_empty() && self.textures.is_empty()
        }
    }

    pub(crate) struct CachedFront<S, T>(Option<(usize, Arc<ListFront<S, T>>)>);

    impl<S, T> Default for CachedFront<S, T> {
        fn default() -> Self {
            Self(None)
        }
    }

    impl<S, T> CachedFront<S, T> {
        pub(crate) fn prepare(
            &mut self,
            steps: usize,
            front: ListFront<S, T>,
            shared_empty: &Arc<ListFront<S, T>>,
        ) {
            let arc = if front.is_empty() {
                shared_empty.clone()
            } else {
                Arc::new(front)
            };
            self.0 = Some((steps, arc));
        }

        pub(crate) fn get(&self, steps: usize) -> Option<Arc<ListFront<S, T>>> {
            let (recorded, front) = self.0.as_ref()?;
            (*recorded == steps).then(|| front.clone())
        }
    }

    pub(crate) enum FrontStep<'a, S, T> {
        Refresh(usize, &'a S, usize, usize),
        Texture(usize, &'a T),
    }

    pub(crate) fn build_list_front<'a, S: Clone + 'a, T: Clone + 'a>(
        steps: impl Iterator<Item = FrontStep<'a, S, T>>,
    ) -> ListFront<S, T> {
        use std::collections::HashMap;
        let mut copies: Vec<(usize, S, usize, usize)> = Vec::new();
        let mut copy_at: HashMap<usize, usize> = HashMap::new();
        let mut textures: Vec<(usize, T)> = Vec::new();
        let mut seen_tex: HashMap<usize, ()> = HashMap::new();
        for step in steps {
            match step {
                FrontStep::Refresh(key, buf, from, len) => {
                    let to = from + len;
                    if let Some(&idx) = copy_at.get(&key) {
                        copies[idx].2 = copies[idx].2.min(from);
                        copies[idx].3 = copies[idx].3.max(to);
                    } else {
                        copy_at.insert(key, copies.len());
                        copies.push((key, buf.clone(), from, to));
                    }
                }
                FrontStep::Texture(key, tex) => {
                    if seen_tex.insert(key, ()).is_none() {
                        textures.push((key, tex.clone()));
                    }
                }
            }
        }
        ListFront { copies, textures }
    }

    pub(crate) fn join_list_fronts<'a, S: Clone + 'a, T: 'a>(
        fronts: impl Iterator<Item = &'a ListFront<S, T>>,
    ) -> Vec<(S, usize, usize)> {
        use std::collections::HashMap;
        let mut out: Vec<(S, usize, usize)> = Vec::new();
        let mut at: HashMap<usize, usize> = HashMap::new();
        for front in fronts {
            for &(key, ref buf, from, to) in &front.copies {
                if from < to {
                    if let Some(&idx) = at.get(&key) {
                        out[idx].1 = out[idx].1.min(from);
                        out[idx].2 = out[idx].2.max(to);
                    } else {
                        at.insert(key, out.len());
                        out.push((buf.clone(), from, to));
                    }
                }
            }
        }
        out
    }

    pub(crate) fn resolve_fronts<S, T>(
        cached: Vec<Option<Arc<ListFront<S, T>>>>,
        wide: bool,
        mut build_missing: impl FnMut(&[usize]) -> Vec<ListFront<S, T>>,
    ) -> Option<Vec<Arc<ListFront<S, T>>>> {
        if cached.iter().any(Option::is_none) && wide {
            return None;
        }
        let missing: Vec<usize> = cached
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.is_none().then_some(i))
            .collect();
        let mut rebuilt = if missing.is_empty() {
            Vec::new().into_iter()
        } else {
            build_missing(&missing).into_iter()
        };
        Some(
            cached
                .into_iter()
                .map(|c| c.unwrap_or_else(|| Arc::new(rebuilt.next().expect("rebuilt"))))
                .collect(),
        )
    }
}

use front_plan::{
    CachedFront, FrontStep, ListFront, build_list_front, join_list_fronts, resolve_fronts,
};

#[derive(Clone)]
enum RawStep {
    Refresh {
        key: usize,
        buf: u64,
        from: usize,
        to: usize,
    },
    Texture {
        key: usize,
        tex: u32,
    },
}

fn fold_spans(
    spans: impl Iterator<Item = (usize, u64, usize, usize)>,
) -> Vec<(usize, u64, usize, usize)> {
    let mut joined: Vec<(usize, u64, usize, usize)> = Vec::new();
    let mut at = BTreeMap::new();
    for (key, buf, from, to) in spans {
        let next = joined.len();
        let idx = *at.entry(key).or_insert(next);
        if idx == next {
            joined.push((key, buf, from, to));
        } else {
            joined[idx].2 = joined[idx].2.min(from);
            joined[idx].3 = joined[idx].3.max(to);
        }
    }
    joined.retain(|&(_, _, from, to)| from < to);
    joined
}

fn reference_wide_join(lists: &[Vec<RawStep>]) -> Vec<(u64, usize, usize)> {
    let spans = lists.iter().flat_map(|list| {
        fold_spans(list.iter().filter_map(|step| match *step {
            RawStep::Refresh { key, buf, from, to } => Some((key, buf, from, to)),
            RawStep::Texture { .. } => None,
        }))
    });
    fold_spans(spans)
        .into_iter()
        .map(|(_, buf, from, to)| (buf, from, to))
        .collect()
}

fn build_front(steps: &[RawStep]) -> ListFront<u64, u32> {
    build_list_front(steps.iter().map(|s| match *s {
        RawStep::Refresh {
            key,
            ref buf,
            from,
            to,
        } => FrontStep::Refresh(key, buf, from, to - from),
        RawStep::Texture { key, ref tex } => FrontStep::Texture(key, tex),
    }))
}

pub fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    let init_t = Instant::now();
    let enabled = cfg!(has_front_plan)
        && std::env::var_os("VICTORY_RECORD_REFRESH_FRONT").is_some_and(|v| v == "1");
    let (warmup, measured, list_steps) = ctx.micro_counts(256, 512, 1024);
    let list_count = 16usize;

    let lists: Vec<Vec<RawStep>> = (0..list_count)
        .map(|l| {
            (0..list_steps)
                .map(|s| {
                    if s % 5 == 0 {
                        RawStep::Texture {
                            key: (l * 3 + s) % 24,
                            tex: (1000 + (l * 3 + s) % 24) as u32,
                        }
                    } else if s % 9 == 0 {
                        // Zero-length refresh span (`from == to`) for Kal0s-design parity.
                        let key = (l + s) % 16;
                        RawStep::Refresh {
                            key,
                            buf: 0x1000_0000 + (key as u64) * 4096,
                            from: 4096,
                            to: 4096,
                        }
                    } else {
                        let key = (l * 5 + s) % 20;
                        let from = (s % 4) * 256;
                        RawStep::Refresh {
                            key,
                            buf: 0x1000_0000 + (key as u64) * 4096,
                            from,
                            to: from + 512,
                        }
                    }
                })
                .collect()
        })
        .collect();

    let expected_combined = reference_wide_join(&lists);
    let init_ms = init_t.elapsed().as_secs_f64() * 1000.0;

    let mut samples_ms = Vec::with_capacity(measured);
    let mut digest = blake3::Hasher::new();
    let mut correctness_ok = true;
    let mut cache_hits = 0u64;
    let mut list_scans = 0u64;
    let shared_empty = Arc::new(ListFront::<u64, u32>::default());
    let mut empty_cache = CachedFront::<u64, u32>::default();
    empty_cache.prepare(0, ListFront::default(), &shared_empty);
    let shared_empty_reused = empty_cache
        .get(0)
        .is_some_and(|empty_arc| Arc::ptr_eq(&empty_arc, &shared_empty));
    let zero_front = build_front(&[RawStep::Refresh {
        key: 99,
        buf: 0xDEAD_0000,
        from: 4096,
        to: 4096,
    }]);
    let zero_len_filtered = join_list_fronts(std::iter::once(&zero_front)).is_empty();
    correctness_ok &= shared_empty_reused && zero_len_filtered;

    for pass in 0..warmup + measured {
        let mut caches: Vec<CachedFront<u64, u32>> =
            (0..list_count).map(|_| CachedFront::default()).collect();
        let t = Instant::now();
        let mut pass_hits = 0u64;
        let mut pass_scans = 0u64;

        // Include recording once and four submissions. Invalidate one summary
        // before the third submission so the final two submissions rebuild it.
        if enabled {
            for (cache, steps) in caches.iter_mut().zip(&lists) {
                cache.prepare(steps.len(), build_front(steps), &shared_empty);
                pass_scans += 1;
            }
        }
        for replay in 0..4usize {
            if replay == 2 && enabled {
                caches[0] = CachedFront::default();
            }
            let joined = if enabled {
                let cached: Vec<Option<Arc<ListFront<u64, u32>>>> = caches
                    .iter()
                    .zip(&lists)
                    .map(|(cache, steps)| cache.get(steps.len()))
                    .collect();
                pass_hits += cached.iter().filter(|c| c.is_some()).count() as u64;
                let fronts = resolve_fronts(cached, true, |missing| {
                    pass_scans += missing.len() as u64;
                    missing
                        .iter()
                        .map(|&idx| build_front(&lists[idx]))
                        .collect()
                })
                .expect("wide resolution rebuilds missing lists");
                join_list_fronts(fronts.iter().map(Arc::as_ref))
            } else {
                pass_scans += list_count as u64;
                let fronts: Vec<_> = black_box(&lists)
                    .iter()
                    .map(|steps| build_front(steps))
                    .collect();
                join_list_fronts(fronts.iter())
            };
            correctness_ok &= joined == expected_combined;
        }
        let elapsed = t.elapsed().as_secs_f64() * 1000.0;

        if pass >= warmup {
            samples_ms.push(elapsed);
            cache_hits += pass_hits;
            list_scans += pass_scans;
            digest.update(&(expected_combined.len() as u64).to_le_bytes());
            for &(buf, from, to) in &expected_combined {
                digest.update(&buf.to_le_bytes());
                digest.update(&(from as u64).to_le_bytes());
                digest.update(&(to as u64).to_le_bytes());
            }
        }
    }

    // Rejected check: mutated step count misses cache cleanly (`get == None`).
    let mut probe_cache = CachedFront::<u64, u32>::default();
    probe_cache.prepare(3, build_front(&lists[0][..3]), &shared_empty);
    let invalidated = probe_cache.get(4).is_none();
    correctness_ok &= invalidated;
    let mut rej_hash = blake3::Hasher::new();
    rej_hash.update(&[u8::from(invalidated)]);

    let mut res = make_micro_result(
        SuiteId::Memory,
        WORKLOAD,
        ctx.seed,
        false,
        init_ms,
        0.0,
        warmup,
        samples_ms,
        (list_count * list_steps * 4) as u64,
        None,
        correctness_ok,
        digest.finalize().to_hex()[..16].to_owned(),
        (!correctness_ok).then(|| "submission front plan parity or cache check failed".to_owned()),
        None,
        None,
        None,
        None,
        current_rss_bytes(),
        None,
    );
    res.workload_version = 2;
    res.extra.extend([
        ("front_cache_enabled".into(), enabled.to_string()),
        ("has_front_plan".into(), cfg!(has_front_plan).to_string()),
        ("lists_per_submission".into(), list_count.to_string()),
        ("steps_per_list".into(), list_steps.to_string()),
        ("cache_hits".into(), cache_hits.to_string()),
        ("list_scans".into(), list_scans.to_string()),
        ("shared_empty_reused".into(), shared_empty_reused.to_string()),
        ("zero_len_filtered".into(), zero_len_filtered.to_string()),
        ("eligible_cases".into(), (list_count * 4).to_string()),
        ("rejected_cases".into(), "1".into()),
        (
            "rejected_digest".into(),
            rej_hash.finalize().to_hex()[..16].to_owned(),
        ),
        (
            "decision_oracle".into(),
            "submission_front_exact_parity".into(),
        ),
        (
            "production_functions".into(),
            if cfg!(has_front_plan) {
                "crates/victory-gpu/src/host/front_plan.rs::build_list_front,\
                 crates/victory-gpu/src/host/front_plan.rs::join_list_fronts,\
                 crates/victory-gpu/src/host/front_plan.rs::resolve_fronts"
                    .into()
            } else {
                "benchmark-local two-stage fold (model)".into()
            },
        ),
    ]);
    res
}
