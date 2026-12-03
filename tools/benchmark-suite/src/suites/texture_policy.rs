#[cfg(not(has_texture_policy))]
use crate::protocol::{BenchmarkResult, SuiteId};
#[cfg(not(has_texture_policy))]
use crate::suites::RunCtx;

const BAKE: &str = "textures/bake_candidate_policy";
const PREFETCH: &str = "residency/prefetch_admission_policy";

#[cfg(not(has_texture_policy))]
pub fn bench_bake_sources(ctx: &RunCtx<'_>) -> BenchmarkResult {
    missing(ctx, SuiteId::Textures, BAKE)
}

#[cfg(not(has_texture_policy))]
pub fn bench_prefetch_limit(ctx: &RunCtx<'_>) -> BenchmarkResult {
    missing(ctx, SuiteId::Residency, PREFETCH)
}

#[cfg(not(has_texture_policy))]
fn missing(ctx: &RunCtx<'_>, suite: SuiteId, name: &str) -> BenchmarkResult {
    super::make_unsupported_result(
        suite,
        name,
        ctx.seed,
        false,
        "revision has no portable production texture policy module",
    )
}

#[cfg(has_texture_policy)]
#[path = "../../../../crates/victory-gpu/src/texture_policy.rs"]
mod production;

#[cfg(has_texture_policy)]
mod benches {
    use std::{collections::BTreeSet, hint::black_box, time::Instant};

    use super::{BAKE, PREFETCH, production};
    use crate::env::current_rss_bytes;
    use crate::protocol::{BenchmarkResult, SuiteId};
    use crate::suites::{RunCtx, make_micro_result};

    pub fn bench_bake_sources(ctx: &RunCtx<'_>) -> BenchmarkResult {
        let init = Instant::now();
        let (warmup, measured, count) = ctx.micro_counts(4096, 16_384, 65_536);
        let words: Vec<u32> = (0..count)
            .map(|i| ((i as u32).wrapping_mul(4051).wrapping_add(ctx.seed as u32)) & 0x7ff)
            .collect();
        let is_texture = |slot: u32| slot & 3 != 1;
        let expected = reference_candidates(&words, is_texture);
        let mut constants = [0; 32];
        constants[30..].copy_from_slice(&[21, 277]);
        let init_ms = init.elapsed().as_secs_f64() * 1e3;
        let mut samples = Vec::with_capacity(measured);
        let mut correct = true;
        for i in 0..warmup + measured {
            let input = words.clone();
            let start = Instant::now();
            let range = production::bake_record_range(black_box(&constants));
            let actual = production::bake_candidates(black_box(input), is_texture);
            let elapsed = start.elapsed().as_secs_f64() * 1e3;
            if i >= warmup {
                samples.push(elapsed);
            }
            correct &= range == Some((21, 277)) && actual == expected;
        }
        let mut result = make_micro_result(
            SuiteId::Textures,
            BAKE,
            ctx.seed,
            false,
            init_ms,
            0.0,
            warmup,
            samples,
            1,
            None,
            correct,
            digest(expected.into_iter().map(u64::from)),
            (!correct).then(|| "bake ranges or candidate order differ from reference".to_owned()),
            None,
            None,
            None,
            None,
            current_rss_bytes(),
            None,
        );
        result.extra.insert("input_words".into(), count.to_string());
        result
    }

    pub fn bench_prefetch_limit(ctx: &RunCtx<'_>) -> BenchmarkResult {
        let init = Instant::now();
        let (warmup, measured, count) = ctx.micro_counts(4096, 16_384, 65_536);
        const GIB: u64 = 1 << 30;
        let inputs: Vec<_> = (0..count as u64)
            .map(|i| {
                (
                    (i.wrapping_mul(599) & 1023) << 20,
                    i % 4 != 0,
                    (GIB - 1) + i % 3,
                )
            })
            .collect();
        let expected: Vec<_> = inputs
            .iter()
            .map(|&(bytes, limited, staging)| {
                if limited && staging >= GIB && bytes > 64 << 20 {
                    64 << 20
                } else {
                    bytes
                }
            })
            .collect();
        let mut actual = vec![0; inputs.len()];
        let init_ms = init.elapsed().as_secs_f64() * 1e3;
        let mut samples = Vec::with_capacity(measured);
        let mut correct = true;
        for i in 0..warmup + measured {
            let start = Instant::now();
            for (output, &(bytes, limited, staging)) in actual.iter_mut().zip(black_box(&inputs)) {
                *output = production::prefetch_limit(bytes, limited, staging);
            }
            let elapsed = start.elapsed().as_secs_f64() * 1e3;
            if i >= warmup {
                samples.push(elapsed);
            }
            correct &= actual == expected;
        }
        make_micro_result(
            SuiteId::Residency,
            PREFETCH,
            ctx.seed,
            false,
            init_ms,
            0.0,
            warmup,
            samples,
            count as u64,
            None,
            correct,
            digest(expected),
            (!correct).then(|| "prefetch limits differ from reference".to_owned()),
            None,
            None,
            None,
            None,
            current_rss_bytes(),
            None,
        )
    }

    fn reference_candidates(words: &[u32], is_texture: impl Fn(u32) -> bool) -> Vec<u32> {
        let mut seen = BTreeSet::new();
        let mut result = Vec::new();
        for &word in words {
            if word != 0 && is_texture(word) && seen.insert(word) {
                result.push(word);
                if result.len() == 1024 {
                    break;
                }
            }
        }
        result
    }

    fn digest(words: impl IntoIterator<Item = u64>) -> String {
        let mut hash = blake3::Hasher::new();
        for value in words {
            hash.update(&value.to_le_bytes());
        }
        hash.finalize().to_hex().to_string()
    }

    #[test]
    fn bake_matches_reference_on_randomized_slots_and_invalid_ranges() {
        let mut state = 0x24df54bdu32;
        for count in [0, 1, 257, 1024, 4096, 16_384] {
            let words: Vec<_> = (0..count)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    state % 2048
                })
                .collect();
            let valid = |word| word & 3 != 1;
            assert_eq!(
                production::bake_candidates(words.clone(), valid),
                reference_candidates(&words, valid)
            );
        }
        let mut constants = [0; 32];
        constants[30..].copy_from_slice(&[u32::MAX - 256, u32::MAX]);
        assert_eq!(
            production::bake_record_range(&constants),
            Some((u32::MAX - 256, u32::MAX))
        );
        assert_eq!(production::bake_record_range(&constants[..31]), None);
        constants[30] -= 1;
        assert_eq!(production::bake_record_range(&constants), None);
        constants[30..].copy_from_slice(&[1, 0]);
        assert_eq!(production::bake_record_range(&constants), None);
    }
}

#[cfg(has_texture_policy)]
pub use benches::{bench_bake_sources, bench_prefetch_limit};
