use crate::protocol::{BenchmarkResult, SuiteId};
use crate::suites::RunCtx;

const WORKLOAD: &str = "sync/texture_barrier_planning";

#[cfg(not(has_barrier_planner))]
pub(super) fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
    super::make_unsupported_result(
        SuiteId::Sync,
        WORKLOAD,
        ctx.seed,
        false,
        "production barrier parser unavailable",
    )
}

#[cfg(has_barrier_planner)]
#[allow(dead_code)]
mod waits {
    include!(concat!(env!("OUT_DIR"), "/barrier_waits.rs"));
}

#[cfg(has_scoped_barrier_planner)]
include!(concat!(env!("OUT_DIR"), "/barrier_codec.rs"));

#[cfg(has_barrier_planner)]
mod fixture {
    use super::*;
    use crate::{env::current_rss_bytes, suites::make_micro_result};
    use std::{collections::BTreeMap, hint::black_box, time::Instant};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Scope([u32; 4]);
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Texture {
        scope: Scope,
        layouts: [u32; 2],
        resource: u64,
        subresources: [u32; 6],
        flags: u32,
        pad: u32,
    }
    #[repr(C)]
    struct Group {
        kind: u32,
        count: u32,
        data: *const u8,
    }
    const _: () = assert!(size_of::<Texture>() == 64 && size_of::<Group>() == 16);

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    struct Outcome {
        global: u64,
        transitions: usize,
        uavs: usize,
        reason: &'static str,
    }

    fn global(asked: waits::Asked, reason: &'static str) -> Outcome {
        Outcome {
            global: asked.word(),
            transitions: 0,
            uavs: 0,
            reason,
        }
    }

    #[cfg(has_scoped_barrier_planner)]
    fn planned(asked: waits::Asked, textures: &[waits::TextureWait], precise: bool) -> Outcome {
        let fallback = |reason| {
            global(
                textures.iter().fold(asked, |old, tw| old.merge(tw.asked())),
                reason,
            )
        };
        let ops = match waits::scope_textures(asked, textures, true, precise, |id| match id {
            3..=5 => None,
            7 => Some((7, 4, (4, Some(0xc0)))),
            8 => Some((8, 4, (4, None))),
            9 => Some((9, 12, (12, Some(8)))),
            id => Some((id as usize, 4, (4, Some(8)))),
        }) {
            Ok(ops) => ops,
            Err(reason) => {
                return fallback(match reason {
                    waits::ScopeFallback::GlobalDependency => "global_or_ineligible",
                    waits::ScopeFallback::Empty => "empty",
                    waits::ScopeFallback::Disabled => "disabled",
                    waits::ScopeFallback::Legacy => "legacy",
                    waits::ScopeFallback::Unsupported => "unsupported",
                    waits::ScopeFallback::Unresolved => "unresolved",
                    waits::ScopeFallback::Duplicate => "duplicate",
                });
            }
        };
        let mut outcome = global(waits::Asked::from_word(0), "scoped");
        for op in ops {
            let (flags, current) = op.copy;
            if !barrier_state_matches(flags, current, op.before, op.after) {
                return fallback("tracked_state");
            }
            match op.action {
                waits::TextureAction::Transition(..) => outcome.transitions += 1,
                waits::TextureAction::Uav => outcome.uavs += 1,
                waits::TextureAction::FallbackGlobal => return fallback("unsupported"),
            }
        }
        outcome
    }

    const CASES: [&str; 16] = [
        "transition",
        "uav",
        "two_textures",
        "mixed_global",
        "genuine_global",
        "alias",
        "twin",
        "missing",
        "unsupported_layout",
        "state_mismatch",
        "duplicate",
        "untracked",
        "discard",
        "partial",
        "legacy",
        "illegal_flags",
    ];

    fn case(i: usize, run: impl FnOnce(u32, *const u8, bool) -> Outcome) -> Outcome {
        let base = Texture {
            scope: Scope([0x80, 4, 0x10, 0x80]),
            layouts: [3, 6],
            resource: 1,
            subresources: [u32::MAX, 0, 0, 0, 0, 0],
            flags: 0,
            pad: 0,
        };
        let uav = Texture {
            scope: Scope([0x80, 0x80, 0x10, 0x10]),
            layouts: [3, 3],
            resource: 2,
            ..base
        };
        let single = match i {
            1 => uav,
            5..=7 => Texture {
                resource: (i - 2) as u64,
                ..base
            },
            8 => Texture {
                layouts: [3, 8],
                ..base
            },
            9 => Texture {
                resource: 7,
                ..base
            },
            11 => Texture {
                resource: 8,
                ..base
            },
            12 => Texture { flags: 1, ..base },
            13 => Texture {
                subresources: [0; 6],
                ..base
            },
            15 => Texture {
                resource: 9,
                ..base
            },
            _ => base,
        };
        let textures = [single, if i == 10 { base } else { uav }];
        let scope = Scope([0x80, 0x80, 0x10, 0x10]);
        let texture = Group {
            kind: 1,
            count: if i == 2 || i == 10 { 2 } else { 1 },
            data: textures.as_ptr().cast(),
        };
        let global = Group {
            kind: 0,
            count: 1,
            data: (&raw const scope).cast(),
        };
        let groups = if i == 4 {
            [global, texture]
        } else {
            [texture, global]
        };
        run(if i == 3 { 2 } else { 1 }, groups.as_ptr().cast(), i != 14)
    }

    fn evaluate(count: u32, groups: *const u8, _precise: bool, _enabled: bool) -> Outcome {
        #[cfg(has_scoped_barrier_planner)]
        if _enabled {
            // SAFETY: case() provides aligned, live ABI-compatible fixtures.
            let plan = unsafe { waits::Plan::of(count, groups) };
            return planned(plan.global, &plan.textures, _precise);
        }
        // SAFETY: case() provides live ABI-compatible fixtures.
        global(unsafe { waits::Asked::of(count, groups) }, "baseline")
    }

    #[cfg(has_scoped_barrier_planner)]
    fn thin(count: u32, groups: *const u8, precise: bool) -> Outcome {
        // SAFETY: case() provides live ABI-compatible fixtures.
        let plan = unsafe { waits::Plan::of(count, groups) };
        let mut words = vec![u64::from(count), plan.global.word()];
        if plan.global.is_none() && !plan.textures.is_empty() {
            words.extend([u64::from(plan.all_stages), plan.textures.len() as u64, 0]);
            // SAFETY: TextureWait is 32 bytes, 8-byte aligned and consists
            // only of initialized integer fields without padding.
            let payload = unsafe {
                std::slice::from_raw_parts(
                    plan.textures.as_ptr().cast::<u64>(),
                    plan.textures.len() * 4,
                )
            };
            words.extend_from_slice(payload);
        } else {
            words[1] = plan.fallback_asked().word();
        }
        match decode_barrier_groups(&words) {
            DecodedBarrierGroups::Asked { asked, .. } => global(asked, "global_or_ineligible"),
            DecodedBarrierGroups::Planned {
                asked, textures, ..
            } => planned(asked, textures, precise),
        }
    }

    pub(crate) fn bench(ctx: &RunCtx<'_>) -> BenchmarkResult {
        let init = Instant::now();
        let enabled = cfg!(has_scoped_barrier_planner)
            && std::env::var("VICTORY_TEXTURE_BARRIERS").as_deref() == Ok("1");
        let mut digest = blake3::Hasher::new();
        let mut counts = BTreeMap::new();
        let (mut globals, mut transitions, mut uavs) = (0, 0, 0);
        #[cfg(has_scoped_barrier_planner)]
        let mut direct_thin_equal = true;
        #[cfg(not(has_scoped_barrier_planner))]
        let direct_thin_equal = true;
        let mut correct = true;
        let expected = [(1, 0), (0, 1), (1, 1)];
        for (i, label) in CASES.iter().enumerate() {
            let old = case(i, |n, p, q| evaluate(n, p, q, false));
            let out = case(i, |n, p, q| evaluate(n, p, q, enabled));
            let wanted = if enabled {
                expected.get(i).copied().unwrap_or_default()
            } else {
                (0, 0)
            };
            correct &= (out.transitions, out.uavs) == wanted
                && out.global == if wanted == (0, 0) { old.global } else { 0 };
            globals += usize::from(out.global != 0);
            transitions += out.transitions;
            uavs += out.uavs;
            *counts.entry(format!("{label}/{}", out.reason)).or_insert(0) += 1;
            digest.update(&old.global.to_le_bytes());
            #[cfg(has_scoped_barrier_planner)]
            if enabled {
                let replay = case(i, thin);
                direct_thin_equal &= (out.global, out.transitions, out.uavs)
                    == (replay.global, replay.transitions, replay.uavs);
            }
        }
        correct &= direct_thin_equal;
        let init_ms = init.elapsed().as_secs_f64() * 1e3;
        let (warmup, measured, repeats) = ctx.micro_counts(16, 64, 128);
        let mut samples = Vec::with_capacity(measured);
        for pass in 0..warmup + measured {
            let start = Instant::now();
            for _ in 0..repeats {
                for i in 0..CASES.len() {
                    black_box(case(black_box(i), |n, p, q| {
                        evaluate(n, black_box(p), q, enabled)
                    }));
                }
            }
            if pass >= warmup {
                samples.push(start.elapsed().as_secs_f64() * 1e3);
            }
        }
        let mut result = make_micro_result(
            SuiteId::Sync,
            WORKLOAD,
            ctx.seed,
            false,
            init_ms,
            0.0,
            warmup,
            samples,
            (repeats * CASES.len()) as u64,
            None,
            correct,
            digest.finalize().to_hex().to_string(),
            (!correct).then(|| "barrier scope or thin replay diverged from fixture oracle".into()),
            None,
            None,
            None,
            None,
            current_rss_bytes(),
            None,
        );
        result.extra.extend([
            ("global_groups".into(), globals.to_string()),
            ("resource_transitions".into(), transitions.to_string()),
            ("resource_uavs".into(), uavs.to_string()),
            ("groups_per_fixture".into(), CASES.len().to_string()),
            ("scoping_enabled".into(), enabled.to_string()),
            ("direct_thin_equal".into(), if enabled { direct_thin_equal.to_string() } else { "unexercised".into() }),
            ("fallbacks".into(), counts.keys().cloned().collect::<Vec<_>>().join(", ")),
            ("production_functions".into(), if enabled {
                "waits::Plan::of,waits::scope_textures,host::barrier_state_matches,list::thin::decode_barrier_groups"
            } else { "waits::Asked::of" }.into()),
        ]);
        result
    }
}

#[cfg(has_barrier_planner)]
pub(super) use fixture::bench;
