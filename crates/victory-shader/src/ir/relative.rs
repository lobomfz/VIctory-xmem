//! Conservative range proof before rebuilding register SSA.
//! Inspired by CNF/Larp's PrescalarizeLightLoop analysis (85b5b41).
//! No shader hash, title-specific register assumption or changed safety limit.

use super::*;

pub(super) fn supported(name: &str) -> bool {
    matches!(name, "v_movrels_b32" | "v_movreld_b32" | "v_movrelsd_b32")
}

const UNKNOWN: u32 = u32::MAX;

#[derive(Clone, Copy)]
enum Def<'a> {
    Inst(usize, &'a Inst),
    Phi(&'a Phi),
}

// An active-lane proof is valid only in the same block under the same EXEC.
// Never propagate that proof through a phi or across a block boundary.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Scope {
    block: usize,
    lo: Value,
    hi: Option<Value>,
}

impl Scope {
    fn at(block: usize, inst: &Inst, wave64: bool) -> Option<Self> {
        Some(Self {
            block,
            lo: inst.read(Reg::S(EXEC))?,
            hi: if wave64 { Some(inst.read(Reg::S(EXEC + 1))?) } else { None },
        })
    }

    fn matches(self, block: usize, inst: &Inst) -> bool {
        self.block == block
            && inst.read(Reg::S(EXEC)) == Some(self.lo)
            && self.hi.is_none_or(|hi| inst.read(Reg::S(EXEC + 1)) == Some(hi))
    }
}

fn operand(
    op: Operand, inst: &Inst, defs: &HashMap<Value, Def<'_>>,
    scope: Option<Scope>, budget: &mut u32, depth: u32,
) -> u32 {
    match op {
        Operand::Literal(n) => n,
        Operand::Const(n) => crate::resource::inline(n).unwrap_or(UNKNOWN),
        Operand::Scalar { code, dwords: 1 } => inst.read(Reg::S(code))
            .map_or(UNKNOWN, |v| bound(v, defs, scope, budget, depth)),
        Operand::Vector { reg, dwords: 1 } => inst.read(Reg::V(reg))
            .map_or(UNKNOWN, |v| bound(v, defs, scope, budget, depth)),
        _ => UNKNOWN,
    }
}

fn upper(name: &str, a: u32, b: u32, c: u32) -> u32 {
    match name {
        "s_mov_b32" | "v_mov_b32" | "v_readfirstlane_b32" => a,
        "s_and_b32" | "v_and_b32" | "s_min_u32" | "v_min_u32" => a.min(b),
        "s_max_u32" | "v_max_u32" | "s_cselect_b32" | "v_cndmask_b32" => a.max(b),
        "s_add_u32" | "v_add_nc_u32" => a.checked_add(b).unwrap_or(UNKNOWN),
        "s_lshr_b32" => a,
        "v_lshrrev_b32" => b,
        "v_min3_u32" => a.min(b).min(c),
        "v_max3_u32" => a.max(b).max(c),
        "v_med3_u32" => a.min(b).max(a.max(b).min(c)),
        _ => UNKNOWN,
    }
}

fn bound(
    value: Value, defs: &HashMap<Value, Def<'_>>, scope: Option<Scope>,
    budget: &mut u32, depth: u32,
) -> u32 {
    if *budget == 0 || depth == 0 { return UNKNOWN; }
    *budget -= 1;
    let Some(def) = defs.get(&value).copied() else { return UNKNOWN; };
    let (block, inst) = match def {
        Def::Phi(phi) => return phi.args.iter()
            .map(|&v| bound(v, defs, None, budget, depth - 1))
            .max().unwrap_or(UNKNOWN),
        Def::Inst(block, inst) => (block, inst),
    };
    let scope = scope.filter(|s| s.block == block);
    let (dst, src, vector) = match &inst.fields {
        Fields::Sop { dst: Some(dst), src, .. } => (*dst, src.as_slice(), false),
        Fields::Valu(v) if v.abs == 0 && v.neg == 0 && v.opsel == 0
            && !v.clamp && v.omod == 0 && v.sdwa.is_none() && v.dpp.is_none() => {
            let Some(dst) = v.dst else { return UNKNOWN; };
            (dst, v.src.as_slice(), true)
        }
        _ => return UNKNOWN,
    };
    let reg = match dst {
        Operand::Scalar { code, dwords: 1 } => Reg::S(code),
        Operand::Vector { reg, dwords: 1 } => Reg::V(reg),
        _ => return UNKNOWN,
    };
    if inst.write(reg) != Some(value) { return UNKNOWN; }
    let same_exec = scope.is_some_and(|s| s.matches(block, inst));
    // Only the first-lane read uses an active-lane bound for a scalar result.
    // Other vector operations either preserve all inactive lanes or have the
    // exact same active lanes as the consuming relative move.
    let src_scope = if vector && !same_exec { None } else { scope };
    let mut args = [UNKNOWN; 3];
    for (out, &op) in args.iter_mut().zip(src) {
        *out = operand(op, inst, defs, src_scope, budget, depth - 1);
    }
    // A literal shift uses the ISA's low five shift bits; a dynamic
    // unsigned right shift never exceeds its input's upper bound.
    let constant = |index: usize| match src.get(index) {
        Some(Operand::Literal(n)) => Some(*n),
        Some(Operand::Const(n)) => crate::resource::inline(*n),
        _ => None,
    };
    let n = match inst.name() {
        "s_lshr_b32" => constant(1).map_or(args[0], |n| args[0] >> (n & 31)),
        "v_lshrrev_b32" => constant(0).map_or(args[1], |n| args[1] >> (n & 31)),
        name => upper(name, args[0], args[1], args[2]),
    };
    if matches!(reg, Reg::V(_)) && !same_exec {
        n.max(inst.read(reg).map_or(UNKNOWN, |old| bound(old, defs, None, budget, depth - 1)))
    } else {
        n
    }
}

/// Resolve block-local literal M0 before liveness and SSA construction.
/// Only unresolved sites need the full SSA proof/rebuild.
pub(super) fn narrow_local(blocks: &mut [Block], wave64: bool, vgprs: u16) -> bool {
    let mut unresolved = false;
    for block in blocks {
        let mut m0 = None;
        for inst in &mut block.insts {
            if supported(inst.name()) {
                if let Some(max) = m0.filter(|&max| max < u32::from(vgprs)) {
                    let (mut r, mut w) = (Vec::new(), Vec::new());
                    if matches!(effects_into_bounded(
                        &inst.machine, &inst.fields, inst.name(), 1 + u8::from(wave64),
                        vgprs, Some(max), &mut r, &mut w,
                    ), Ok(true)) {
                        for &reg in &w {
                            if matches!(reg, Reg::V(_)) && !r.contains(&reg) { r.push(reg); }
                        }
                        inst.reads = r.into_iter().map(|reg| (reg, NONE)).collect();
                        inst.writes = w.into_iter().map(|reg| (reg, NONE)).collect();
                    } else {
                        unresolved = true;
                    }
                } else {
                    unresolved = true;
                }
            }
            if inst.writes.iter().any(|&(reg, _)| reg == Reg::S(M0)) {
                m0 = match &inst.fields {
                    Fields::Sop { dst: Some(Operand::Scalar { code: M0, dwords: 1 }), src, .. }
                        if inst.name() == "s_mov_b32" => match src.first() {
                            Some(Operand::Literal(n)) => Some(*n),
                            Some(Operand::Const(n)) => crate::resource::inline(*n),
                            _ => None,
                        },
                    _ => None,
                };
            }
        }
    }
    unresolved
}

pub(super) fn narrow(mut p: Program) -> Program {
    if !p.blocks.iter().any(|b| b.insts.iter().any(|i| supported(i.name()))) {
        return p;
    }
    let mut defs = HashMap::new();
    for (b, block) in p.blocks.iter().enumerate() {
        for phi in &block.phis { defs.insert(phi.value, Def::Phi(phi)); }
        for inst in &block.insts {
            for &(_, v) in &inst.writes { defs.insert(v, Def::Inst(b, inst)); }
        }
    }
    let mut changes = Vec::new();
    // Repeated relative instructions under identical EXEC reuse the same proof.
    let mut proofs = HashMap::<(Value, Option<Scope>), u32>::new();
    for (b, block) in p.blocks.iter().enumerate() {
        for (i, inst) in block.insts.iter().enumerate() {
            if !supported(inst.name()) { continue; }
            let Some(m0) = inst.read(Reg::S(M0)) else { continue; };
            let scope = Scope::at(b, inst, p.wave64);
            let max = *proofs.entry((m0, scope)).or_insert_with(|| {
                bound(m0, &defs, scope, &mut 128, 24)
            });
            if max >= u32::from(p.vgprs) { continue; }
            let (mut r, mut w) = (Vec::new(), Vec::new());
            if !matches!(effects_into_bounded(
                &inst.machine, &inst.fields, inst.name(), 1 + u8::from(p.wave64),
                p.vgprs, Some(max), &mut r, &mut w,
            ), Ok(true)) { continue; }
            for &reg in &w {
                if matches!(reg, Reg::V(_)) && !r.contains(&reg) { r.push(reg); }
            }
            if r.len() < inst.reads.len() || w.len() < inst.writes.len() {
                changes.push((b, i, r, w));
            }
        }
    }
    drop(defs);
    if changes.is_empty() { return p; }
    for (b, i, r, w) in changes {
        let inst = &mut p.blocks[b].insts[i];
        inst.reads = r.into_iter().map(|reg| (reg, NONE)).collect();
        inst.writes = w.into_iter().map(|reg| (reg, NONE)).collect();
    }
    for block in &mut p.blocks { block.phis.clear(); }
    let order = reverse_postorder(&p.blocks);
    rename_with_order(p.blocks, p.wave64, p.vgprs, order)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn program(words: &[u32], wave64: bool) -> Program {
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        build(&code, wave64, 128).unwrap()
    }
    #[test]
    fn bounded_relative_literal() {
        for wave64 in [false, true] {
            let original = program(&[0xBEFC_0382, 0x7E04_8501, 0x7E00_8704, 0xBF81_0000], wave64);
            let before = original.blocks[0].insts[1].writes.len();
            assert_eq!(before, 126);
            let p = narrow(original);
            let inst = &p.blocks[0].insts[1];
            assert_eq!(inst.writes.iter().map(|x| x.0).collect::<Vec<_>>(), vec![Reg::V(2), Reg::V(3), Reg::V(4)]);
            let reads = operand_reads(&p, &p.blocks[0].insts[2]);
            assert!(reads.contains(&Reg::V(6)));
            assert!(!reads.contains(&Reg::V(7)));
            assert!(!p.inputs.iter().any(|(r, _)| *r == Reg::V(127)));
            println!("wave64={wave64}: relative write candidates {before} -> {}", inst.writes.len());
        }
    }
    #[test]
    fn bounded_relative_unknown_and_large_fallback() {
        for words in [vec![0x7E04_8501, 0xBF81_0000], vec![0xBEFC_03C1, 0x7E04_8501, 0xBF81_0000]] {
            let p = program(&words, false);
            assert_eq!(narrow(p.clone()), p);
        }
    }
    #[test]
    fn bounded_relative_scalar_copy() {
        let p = narrow(program(&[0xBE80_038B, 0xBEFC_0300, 0x7E04_8501, 0xBF81_0000], false));
        assert_eq!(p.blocks[0].insts[2].writes.len(), 12);
    }
    #[test]
    fn bounded_relative_first_lane_requires_same_exec() {
        for wave64 in [false, true] {
            let start = [
                0x7E00_028B, // v_mov_b32 v0, 11
                0x7E18_0500, // v_readfirstlane_b32 s12, v0
                0xBEFC_030C, // s_mov_b32 m0, s12
            ];
            let same = [start.as_slice(), &[0x7E04_8501, 0xBF81_0000]].concat();
            let p = narrow(program(&same, wave64));
            assert_eq!(p.blocks[0].insts[3].writes.len(), 12);
            let changed = [start.as_slice(), &[0xBEFE_0300, 0x7E04_8501, 0xBF81_0000]].concat();
            let p = program(&changed, wave64);
            assert_eq!(narrow(p.clone()), p);
        }
    }

    #[test]
    fn bounded_relative_randomized_upper_bounds() {
        let mut seed = 0x8c4e6633u32;
        let mut next = || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed };
        for _ in 0..50000 {
            let limits = [next(), next(), next()];
            let values = limits.map(|limit| next().min(limit));
            let [a,b,c] = values;
            let [x,y,z] = limits;
            let mut sorted = values; sorted.sort();
            for (name, value) in [
                ("s_and_b32", a & b), ("s_min_u32", a.min(b)), ("s_max_u32", a.max(b)),
                ("s_cselect_b32", if c & 1 == 0 {a} else {b}),
                ("s_add_u32", a.wrapping_add(b)), ("v_min3_u32", a.min(b).min(c)),
                ("s_lshr_b32", a >> (b & 31)), ("v_lshrrev_b32", b >> (a & 31)),
                ("v_max3_u32", a.max(b).max(c)), ("v_med3_u32", sorted[1]),
            ] {
                assert!(value <= upper(name,x,y,z), "{name}: {values:?} {limits:?}");
            }
        }
        // Two scalar paths join at M0: upper bound is the larger incoming value.
        for wave64 in [false,true] {
            let words = [
                0xBF06_8001, // s_cmp_eq_u32 s1, 0
                0xBF85_0002, // s_cbranch_scc1 to second path
                0xBEFC_0381, // m0 = 1
                0xBF82_0001, // s_branch join
                0xBEFC_0383, // m0 = 3
                0x7E04_8501, // v_movreld_b32 v2, v1
                0xBF81_0000,
            ];
            let original = program(&words,wave64);
            let p = narrow(original.clone());
            assert_eq!(p.blocks.iter().flat_map(|b| &b.insts).find(|i| i.name()=="v_movreld_b32").unwrap().writes.len(),4);
            let mut unknown = words; unknown[4] = 0xBEFC_0300; // unbounded s0
            let p = program(&unknown,wave64);
            assert_eq!(narrow(p.clone()),p);
        }
    }

    #[test]
    fn bounded_relative_pre_ssa_matches_full_proof() {
        for wave64 in [false, true] {
            for words in [
                vec![0xBEFC_0382, 0x7E04_8501, 0x7E08_8501, 0xBF81_0000],
                vec![0xBEFC_0382, 0x7E04_8501, 0xBEFC_0300, 0x7E08_8501, 0xBF81_0000],
                vec![0xBEFC_0300, 0x7E04_8501, 0xBEFC_0382, 0x7E08_8501, 0xBF81_0000],
            ] {
                let old = crate::emit::TEST_BOUNDED_RELATIVE.replace(Some(false));
                let reference = narrow(program(&words, wave64));
                crate::emit::TEST_BOUNDED_RELATIVE.set(Some(true));
                let candidate = program(&words, wave64);
                crate::emit::TEST_BOUNDED_RELATIVE.set(old);
                assert_eq!(candidate, reference, "wave64={wave64} words={words:?}");
            }
        }
    }

    #[test]
    fn bounded_relative_repeated_proofs_same_exec() {
        for wave64 in [false, true] {
            let words = [
                0xBEFC_0382, // m0=2
                0x7E04_8501, // v_movreld_b32 v2, v1
                0x7E08_8501, // v_movreld_b32 v4, v1
                0x7E0C_8501, // v_movreld_b32 v6, v1
                0xBF81_0000,
            ];
            let p = narrow(program(&words, wave64));
            for inst in p.blocks.iter().flat_map(|b| &b.insts).filter(|i| supported(i.name())) {
                assert_eq!(inst.writes.len(), 3);
            }
        }
    }

    #[test]
    #[ignore = "paired CPU translation/IR-size benchmark"]
    fn bounded_relative_translation_cost() {
        use std::{hint::black_box, time::Instant};
        const REPS: usize = 32;
        for wave64 in [false, true] {
            for sites in [1, 16, 64] {
                let mut words = vec![0xBEFC_0382u32];
                words.extend(std::iter::repeat_n(0x7E04_8501, sites));
                words.push(0x7E00_8704);
                words.push(0xBF81_0000);
                let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                let build_mode = |on| {
                    let old = crate::emit::TEST_BOUNDED_RELATIVE.replace(Some(on));
                    let p = build(black_box(&code), wave64, 128).unwrap();
                    crate::emit::TEST_BOUNDED_RELATIVE.set(old);
                    p
                };
                let counts = |p: &Program| {
                    p.blocks.iter().flat_map(|b| &b.insts).map(|i| i.reads.len() + i.writes.len()).sum::<usize>()
                };
                let base = build_mode(false);
                let candidate = build_mode(true);
                assert!(counts(&candidate) < counts(&base));
                for block in 0..8 {
                    let order = if block % 2 == 0 { [false,true,true,false] } else { [true,false,false,true] };
                    let ns = order.map(|on| {
                        let start = Instant::now();
                        for _ in 0..REPS { black_box(build_mode(on)); }
                        start.elapsed().as_nanos() / REPS as u128
                    });
                    println!("RELATIVE_TRANSLATE wave64={wave64} sites={sites} block={block} order={order:?} ns={ns:?} operands={}→{}", counts(&base), counts(&candidate));
                }
            }
        }
    }

    #[test]
    fn bounded_relative_unsigned_rules() {
        for a in 0..32 {
            for b in 0..32 {
                for c in 0..32 {
                    let mut sorted = [a,b,c];
                    sorted.sort();
                    assert_eq!(upper("v_med3_u32", a,b,c), sorted[1]);
                }
            }
        }
        assert_eq!(upper("s_and_b32", UNKNOWN, 11, UNKNOWN), 11);
        assert_eq!(upper("v_med3_u32", 0, UNKNOWN, 11), 11);
        assert_eq!(upper("s_add_u32", UNKNOWN, 1, UNKNOWN), UNKNOWN);
    }
}
