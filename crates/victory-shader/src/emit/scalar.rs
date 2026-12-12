//! Scalar instruction lowering.

use super::*;

impl<'a> Lower<'a> {
    pub(super) fn sop(&mut self, inst: &Inst) -> Result<(), Why> {
        let Fields::Sop { dst, src, imm } = &inst.fields else {
            unreachable!()
        };
        // A ballot of the host's wave takes the 64-bit form of what reads it.
        let wide_form = match inst.name() {
            "s_bcnt1_i32_b32" => Some("s_bcnt1_i32_b64"),
            "s_ff1_i32_b32" => Some("s_ff1_i32_b64"),
            "s_cmp_eq_u32" => Some("s_cmp_eq_u64"),
            "s_cmp_lg_u32" => Some("s_cmp_lg_u64"),
            _ => None,
        }
        .filter(|_| src.iter().any(|op| self.wide_ballot(inst, op).is_some()));
        let name = wide_form.unwrap_or(inst.name());
        let scc = inst.write(Reg::Scc);
        let dst_code = match dst {
            Some(Operand::Scalar { code, .. }) => Some(*code),
            _ => None,
        };
        let lo = dst_code.and_then(|c| inst.write(Reg::S(c)));
        if inst.write(Reg::S(EXEC)).is_some() || self.is_mask(lo) {
            return Err(LANE_MASK);
        }
        if matches!(
            name,
            "s_setreg_imm32_b32" | "s_setreg_b32" | "s_swappc_b64" | "s_version"
        ) || name.starts_with("s_waitcnt")
        {
            // shortcut: the float MODE register is not modelled; s_swappc_b64 is the
            // vertex fetch call, whose results arrive as inputs.
            return Err("a register the emitter does not model");
        }
        if name == "s_getpc_b64" {
            // The address of the next instruction is no number the host has: tables in
            // the code are read by their tracked address. As a number the counter is
            // that instruction's offset in the code, so an address paths join before
            // one load is the byte in the code, whichever table each path took
            // (resource tracking gives such a join as the computed term, with no base).
            let z = self.s.m.i32(0);
            let at = self.s.m.i32(inst.machine.offset as u32 + 4);
            let hi = dst_code.and_then(|c| inst.write(Reg::S(c + 1)));
            self.set(lo, Val::I32(at));
            self.set(hi, Val::I32(z));
            return Ok(());
        }
        let c = self.cur;
        let src32 = |l: &mut Self, k: usize| -> Result<V, Why> {
            // SOPK arithmetic reads its destination as the first source.
            if k == 0 && matches!(name, "s_addk_i32" | "s_mulk_i32") {
                let d = dst.as_ref().ok_or("a missing operand")?;
                return l.operand(inst, d);
            }
            let op = src.get(k).ok_or("a missing operand")?;
            l.operand(inst, op)
        };
        let sext16 = |l: &mut Self| l.s.m.i32(i32::from(imm.unwrap_or(0) as i16) as u32);
        // Dword `h` of 64-bit source `k` (inline constants sign-extend).
        let half = |l: &mut Self, k: usize, h: u8| -> Result<V, Why> {
            match src.get(k) {
                Some(op) if h == 1 && wide_form.is_some() => {
                    l.upper_compared(inst, op, src.get(k ^ 1))
                }
                Some(&Operand::Scalar { code, .. }) if code != NULL => {
                    let v = inst.read(Reg::S(code + h)).ok_or("an unread operand")?;
                    l.i32_of(v)
                }
                Some(op) if h == 0 => l.operand(inst, op),
                Some(Operand::Const(k)) => {
                    let x = crate::resource::inline(*k).ok_or("a special operand")?;
                    Ok(l.s.m.i32(if (x as i32) < 0 { u32::MAX } else { 0 }))
                }
                // Of a signed operand, a literal sign-extends too.
                Some(&Operand::Literal(x)) if name.ends_with("_i64") => {
                    Ok(l.s.m.i32(if (x as i32) < 0 { u32::MAX } else { 0 }))
                }
                _ => Ok(l.s.m.i32(0)),
            }
        };
        if let Some(op) = name.strip_prefix("s_bitcmp") {
            // SCC is whether bit src1 (mod 32, or mod 64 for the 64-bit form)
            // of src0 is clear (bitcmp0) or set (bitcmp1).
            let (bit, k31) = (src32(self, 1)?, self.s.m.i32(31));
            let idx = self.s.m.bin(c, Bin::And, bit, k31);
            let word = if op.ends_with("_b64") {
                let (a, b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                let k32 = self.s.m.i32(32);
                let upper = self.s.m.bin(c, Bin::And, bit, k32);
                let z = self.s.m.i32(0);
                let upper = self.s.m.cmp(c, pred::NE, upper, z);
                self.s.m.select(c, upper, b, a)
            } else {
                src32(self, 0)?
            };
            let shifted = self.s.m.bin(c, Bin::LShr, word, idx);
            let one = self.s.m.i32(1);
            let tested = self.s.m.bin(c, Bin::And, shifted, one);
            let want = self.s.m.i32(u32::from(op.starts_with('1')));
            let r = self.s.m.cmp(c, pred::EQ, tested, want);
            self.set(scc, Val::Bit(r));
            return Ok(());
        }
        if let Some(op) = name.strip_prefix("s_cmp_").filter(|o| o.ends_with("_u64")) {
            // eq and lg only: both dwords.
            let mut r = None;
            for h in 0..2 {
                let (a, b) = (half(self, 0, h)?, half(self, 1, h)?);
                let e = self.s.m.cmp(c, pred::EQ, a, b);
                r = Some(match r {
                    Some(x) => self.s.m.bin(c, Bin::And, x, e),
                    None => e,
                });
            }
            let mut r = r.expect("two dwords");
            if op.starts_with("lg") {
                let t = self.s.m.bool(true);
                r = self.s.m.bin(c, Bin::Xor, r, t);
            }
            self.set(scc, Val::Bit(r));
            return Ok(());
        }
        if let Some(op) = name.strip_prefix("s_cmp_").or(name.strip_prefix("s_cmpk_")) {
            let (a, b) = if name.starts_with("s_cmpk_") {
                let b = if op.ends_with("_i32") {
                    sext16(self)
                } else {
                    self.s.m.i32(u32::from(imm.unwrap_or(0)))
                };
                (src32(self, 0)?, b)
            } else {
                if op.ends_with("64") {
                    return Err("a 64-bit scalar compare");
                }
                (src32(self, 0)?, src32(self, 1)?)
            };
            let signed = op.ends_with("_i32");
            let p = match &op[..2] {
                "eq" => pred::EQ,
                "lg" => pred::NE,
                "gt" if signed => pred::SGT,
                "ge" if signed => pred::SGE,
                "lt" if signed => pred::SLT,
                "le" if signed => pred::SLE,
                "gt" => pred::IUGT,
                "ge" => pred::IUGE,
                "lt" => pred::IULT,
                "le" => pred::IULE,
                _ => return Err("a scalar compare"),
            };
            let r = self.s.m.cmp(c, p, a, b);
            self.set(scc, Val::Bit(r));
            return Ok(());
        }
        let wide = name.ends_with("_b64")
            || name.ends_with("_u64")
            || name.ends_with("_i64")
            || name == "s_bitreplicate_b64_b32";
        if wide {
            let hi = dst_code.and_then(|c| inst.write(Reg::S(c + 1)));
            let nonzero = |l: &mut Self, a: V, b: V| {
                let o = l.s.m.bin(c, Bin::Or, a, b);
                let z = l.s.m.i32(0);
                l.s.m.cmp(c, pred::NE, o, z)
            };
            return match name {
                "s_quadmask_b64" => {
                    let (a, b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                    let low = self.quad_mask(a);
                    let high = self.quad_mask(b);
                    let k8 = self.s.m.i32(8);
                    let high = self.s.m.bin(c, Bin::Shl, high, k8);
                    let mask = self.s.m.bin(c, Bin::Or, low, high);
                    let zero = self.s.m.i32(0);
                    self.set(lo, Val::I32(mask));
                    self.set(hi, Val::I32(zero));
                    let nonzero = self.s.m.cmp(c, pred::NE, mask, zero);
                    self.set(scc, Val::Bit(nonzero));
                    Ok(())
                }
                "s_bcnt1_i32_b64" | "s_bcnt0_i32_b64" => {
                    let (mut a, mut b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                    if name == "s_bcnt0_i32_b64" {
                        let ones = self.s.m.i32(u32::MAX);
                        a = self.s.m.bin(c, Bin::Xor, a, ones);
                        b = self.s.m.bin(c, Bin::Xor, b, ones);
                    }
                    let i32t = self.s.t.i32;
                    let na = self
                        .s
                        .op(c, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[a]);
                    let nb = self
                        .s
                        .op(c, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[b]);
                    let r = self.s.m.bin(c, Bin::Add, na, nb);
                    self.set(lo, Val::I32(r));
                    let z = self.s.m.i32(0);
                    let s = self.s.m.cmp(c, pred::NE, r, z);
                    self.set(scc, Val::Bit(s));
                    Ok(())
                }
                "s_bitreplicate_b64_b32" => {
                    // Each bit of S0 twice: bits 2i and 2i+1 of the result
                    // are bit i (the bits spread apart, then doubled).
                    let a = half(self, 0, 0)?;
                    self.s.flags |= flags::INT64;
                    let i64t = self.s.m.int(64);
                    let mut x = self.s.m.cast(c, Cast::ZExt, a, i64t);
                    for (shift, mask) in [
                        (16u64, 0x0000_FFFF_0000_FFFFu64),
                        (8, 0x00FF_00FF_00FF_00FF),
                        (4, 0x0F0F_0F0F_0F0F_0F0F),
                        (2, 0x3333_3333_3333_3333),
                        (1, 0x5555_5555_5555_5555),
                    ] {
                        let k = self.s.m.int_const(i64t, shift as i64);
                        let m = self.s.m.int_const(i64t, mask as i64);
                        let t = self.s.m.bin(c, Bin::Shl, x, k);
                        let t = self.s.m.bin(c, Bin::Or, x, t);
                        x = self.s.m.bin(c, Bin::And, t, m);
                    }
                    let one = self.s.m.int_const(i64t, 1);
                    let t = self.s.m.bin(c, Bin::Shl, x, one);
                    let x = self.s.m.bin(c, Bin::Or, x, t);
                    let (l, h) = self.split64(x);
                    self.set(lo, Val::I32(l));
                    self.set(hi, Val::I32(h));
                    Ok(())
                }
                "s_flbit_i32_b64" => {
                    // The first set bit from the top of 64 (DXIL's first bit
                    // high counts from the top too), -1 for none.
                    let (a, b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                    let i32t = self.s.t.i32;
                    let fa = self
                        .s
                        .op(c, "unaryBits.i32", Attr::ReadNone, i32t, 33, &[a]);
                    let fb = self
                        .s
                        .op(c, "unaryBits.i32", Attr::ReadNone, i32t, 33, &[b]);
                    let (z, k32, none) =
                        (self.s.m.i32(0), self.s.m.i32(32), self.s.m.i32(u32::MAX));
                    let fa = self.s.m.bin(c, Bin::Add, fa, k32);
                    let low = self.s.m.cmp(c, pred::NE, a, z);
                    let fa = self.s.m.select(c, low, fa, none);
                    let high = self.s.m.cmp(c, pred::NE, b, z);
                    let r = self.s.m.select(c, high, fb, fa);
                    self.set(lo, Val::I32(r));
                    Ok(())
                }
                "s_bfm_b64" => {
                    // ((1 << S0[5:0]) - 1) << S1[5:0], 64 bits.
                    let (w, o) = (half(self, 0, 0)?, half(self, 1, 0)?);
                    let k63 = self.s.m.i32(63);
                    let (w, o) = (
                        self.s.m.bin(c, Bin::And, w, k63),
                        self.s.m.bin(c, Bin::And, o, k63),
                    );
                    self.s.flags |= flags::INT64;
                    let i64t = self.s.m.int(64);
                    let w = self.s.m.cast(c, Cast::ZExt, w, i64t);
                    let o = self.s.m.cast(c, Cast::ZExt, o, i64t);
                    let one = self.s.m.int_const(i64t, 1);
                    let m = self.s.m.bin(c, Bin::Shl, one, w);
                    let m = self.s.m.bin(c, Bin::Sub, m, one);
                    let m = self.s.m.bin(c, Bin::Shl, m, o);
                    let (l, h) = self.split64(m);
                    self.set(lo, Val::I32(l));
                    self.set(hi, Val::I32(h));
                    Ok(())
                }
                "s_ff1_i32_b64" | "s_ff0_i32_b64" => {
                    // The lowest set (or clear) bit; -1 for none (as DXIL's first bit low).
                    let (mut a, mut b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                    if name == "s_ff0_i32_b64" {
                        let ones = self.s.m.i32(u32::MAX);
                        a = self.s.m.bin(c, Bin::Xor, a, ones);
                        b = self.s.m.bin(c, Bin::Xor, b, ones);
                    }
                    let i32t = self.s.t.i32;
                    let fa = self
                        .s
                        .op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[a]);
                    let fb = self
                        .s
                        .op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[b]);
                    let (z, k32) = (self.s.m.i32(0), self.s.m.i32(32));
                    let fb32 = self.s.m.bin(c, Bin::Add, fb, k32);
                    let none = self.s.m.cmp(c, pred::EQ, b, z);
                    let fb = self.s.m.select(c, none, fb, fb32);
                    let low = self.s.m.cmp(c, pred::NE, a, z);
                    let r = self.s.m.select(c, low, fa, fb);
                    self.set(lo, Val::I32(r));
                    Ok(())
                }
                "s_brev_b64" => {
                    let (a, b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                    let i32t = self.s.t.i32;
                    let rl = self.s.op(c, "unary.i32", Attr::ReadNone, i32t, 30, &[b]);
                    let rh = self.s.op(c, "unary.i32", Attr::ReadNone, i32t, 30, &[a]);
                    self.set(lo, Val::I32(rl));
                    self.set(hi, Val::I32(rh));
                    Ok(())
                }
                "s_bitset0_b64" | "s_bitset1_b64" => {
                    let dst_c = dst_code.ok_or("a missing operand")?;
                    let old_lo =
                        self.i32_of(inst.read(Reg::S(dst_c)).ok_or("an unread operand")?)?;
                    let old_hi =
                        self.i32_of(inst.read(Reg::S(dst_c + 1)).ok_or("an unread operand")?)?;
                    let a = src32(self, 0)?;
                    let (k31, k32, one, z) = (
                        self.s.m.i32(31),
                        self.s.m.i32(32),
                        self.s.m.i32(1),
                        self.s.m.i32(0),
                    );
                    let idx = self.s.m.bin(c, Bin::And, a, k31);
                    let bit = self.s.m.bin(c, Bin::Shl, one, idx);
                    let up = self.s.m.bin(c, Bin::And, a, k32);
                    let upper = self.s.m.cmp(c, pred::NE, up, z);
                    let (mod_lo, mod_hi) = if name == "s_bitset1_b64" {
                        (
                            self.s.m.bin(c, Bin::Or, old_lo, bit),
                            self.s.m.bin(c, Bin::Or, old_hi, bit),
                        )
                    } else {
                        let ones = self.s.m.i32(u32::MAX);
                        let nb = self.s.m.bin(c, Bin::Xor, bit, ones);
                        (
                            self.s.m.bin(c, Bin::And, old_lo, nb),
                            self.s.m.bin(c, Bin::And, old_hi, nb),
                        )
                    };
                    let rl = self.s.m.select(c, upper, old_lo, mod_lo);
                    let rh = self.s.m.select(c, upper, mod_hi, old_hi);
                    self.set(lo, Val::I32(rl));
                    self.set(hi, Val::I32(rh));
                    Ok(())
                }
                "s_and_b64" | "s_or_b64" | "s_xor_b64" | "s_andn2_b64" | "s_orn2_b64"
                | "s_nand_b64" | "s_nor_b64" | "s_xnor_b64" | "s_not_b64" => {
                    let ones = self.s.m.i32(u32::MAX);
                    let mut r = Vec::new();
                    for h in 0..2u8 {
                        let a = half(self, 0, h)?;
                        let x = if name == "s_not_b64" {
                            self.s.m.bin(c, Bin::Xor, a, ones)
                        } else {
                            let mut b = half(self, 1, h)?;
                            if name.contains("n2") {
                                b = self.s.m.bin(c, Bin::Xor, b, ones);
                            }
                            let op = match &name[2..5] {
                                "and" | "nan" => Bin::And,
                                "or_" | "orn" | "nor" => Bin::Or,
                                _ => Bin::Xor,
                            };
                            let x = self.s.m.bin(c, op, a, b);
                            if matches!(name, "s_nand_b64" | "s_nor_b64" | "s_xnor_b64") {
                                self.s.m.bin(c, Bin::Xor, x, ones)
                            } else {
                                x
                            }
                        };
                        r.push(x);
                    }
                    self.set(lo, Val::I32(r[0]));
                    self.set(hi, Val::I32(r[1]));
                    let s = nonzero(self, r[0], r[1]);
                    self.set(scc, Val::Bit(s));
                    Ok(())
                }
                "s_lshl_b64" | "s_lshr_b64" | "s_ashr_i64" => {
                    let (a, b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                    let n = src32(self, 1)?;
                    let i64t = self.s.m.int(64);
                    self.s.flags |= flags::INT64;
                    let a = self.s.m.cast(c, Cast::ZExt, a, i64t);
                    let b = self.s.m.cast(c, Cast::ZExt, b, i64t);
                    let k32 = self.s.m.int_const(i64t, 32);
                    let b = self.s.m.bin(c, Bin::Shl, b, k32);
                    let x = self.s.m.bin(c, Bin::Or, a, b);
                    let k63 = self.s.m.i32(63);
                    let n = self.s.m.bin(c, Bin::And, n, k63);
                    let n = self.s.m.cast(c, Cast::ZExt, n, i64t);
                    let op = match name {
                        "s_lshl_b64" => Bin::Shl,
                        "s_lshr_b64" => Bin::LShr,
                        _ => Bin::AShr,
                    };
                    let r = self.s.m.bin(c, op, x, n);
                    let rl = self.s.m.cast(c, Cast::Trunc, r, self.s.t.i32);
                    let rh = self.s.m.bin(c, Bin::LShr, r, k32);
                    let rh = self.s.m.cast(c, Cast::Trunc, rh, self.s.t.i32);
                    self.set(lo, Val::I32(rl));
                    self.set(hi, Val::I32(rh));
                    let s = nonzero(self, rl, rh);
                    self.set(scc, Val::Bit(s));
                    Ok(())
                }
                "s_mov_b64" => {
                    // Each half by itself: two numbers that travel as a pair (two scalars
                    // parked in neighbouring VGPR lanes, say) need not both have a value.
                    for (h, v) in [(0, lo), (1, hi)] {
                        let val = match half(self, 0, h) {
                            Ok(a) => Val::I32(a),
                            Err(why) => Val::Missing(why),
                        };
                        self.set(v, val);
                    }
                    Ok(())
                }
                "s_cselect_b64" => {
                    let cond = self.scc_in(inst)?;
                    for (h, v) in [(0, lo), (1, hi)] {
                        let (a, b) = (half(self, 0, h)?, half(self, 1, h)?);
                        let r = self.s.m.select(c, cond, a, b);
                        self.set(v, Val::I32(r));
                    }
                    Ok(())
                }
                "s_cmov_b64" => {
                    let cond = self.scc_in(inst)?;
                    let dst_c = dst_code.ok_or("a missing operand")?;
                    for (h, v) in [(0u8, lo), (1u8, hi)] {
                        let a = half(self, 0, h)?;
                        let old =
                            self.i32_of(inst.read(Reg::S(dst_c + h)).ok_or("an unread operand")?)?;
                        let r = self.s.m.select(c, cond, a, old);
                        self.set(v, Val::I32(r));
                    }
                    Ok(())
                }
                _ => Err(name),
            };
        }
        let m = &mut self.s.m;
        let _ = m;
        let (r, carry): (V, Option<V>) = match name {
            "s_mov_b32" => (src32(self, 0)?, None),
            "s_movk_i32" => (sext16(self), None),
            "s_quadmask_b32" => {
                let pixels = src32(self, 0)?;
                (self.quad_mask(pixels), None)
            }
            "s_cselect_b32" => {
                let cond = self.scc_in(inst)?;
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                (self.s.m.select(c, cond, a, b), None)
            }
            "s_cmov_b32" | "s_cmovk_i32" => {
                let cond = self.scc_in(inst)?;
                let a = if name == "s_cmovk_i32" {
                    sext16(self)
                } else {
                    src32(self, 0)?
                };
                let old = self.operand(inst, dst.as_ref().ok_or("a missing operand")?)?;
                (self.s.m.select(c, cond, a, old), None)
            }
            "s_brev_b32" => {
                let a = src32(self, 0)?;
                let r = self
                    .s
                    .op(c, "unary.i32", Attr::ReadNone, self.s.t.i32, 30, &[a]);
                (r, None)
            }
            "s_not_b32" => {
                let a = src32(self, 0)?;
                let ones = self.s.m.i32(u32::MAX);
                (self.s.m.bin(c, Bin::Xor, a, ones), None)
            }
            "s_add_u32" | "s_add_i32" | "s_addk_i32" => {
                let a = src32(self, 0)?;
                let b = if name == "s_addk_i32" {
                    sext16(self)
                } else {
                    src32(self, 1)?
                };
                let r = self.s.m.bin(c, Bin::Add, a, b);
                let carry = if name == "s_add_u32" {
                    self.s.m.cmp(c, pred::IULT, r, a)
                } else {
                    // Signed addition overflows when both operand signs differ from the result.
                    let a_change = self.s.m.bin(c, Bin::Xor, a, r);
                    let b_change = self.s.m.bin(c, Bin::Xor, b, r);
                    let sign = self.s.m.bin(c, Bin::And, a_change, b_change);
                    let zero = self.s.m.i32(0);
                    self.s.m.cmp(c, pred::SLT, sign, zero)
                };
                (r, Some(carry))
            }
            "s_sub_u32" | "s_sub_i32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let r = self.s.m.bin(c, Bin::Sub, a, b);
                let carry = if name == "s_sub_u32" {
                    self.s.m.cmp(c, pred::IULT, a, b)
                } else {
                    // Signed subtraction overflows when both b and the result differ in sign from a.
                    let different = self.s.m.bin(c, Bin::Xor, a, b);
                    let changed = self.s.m.bin(c, Bin::Xor, a, r);
                    let sign = self.s.m.bin(c, Bin::And, different, changed);
                    let zero = self.s.m.i32(0);
                    self.s.m.cmp(c, pred::SLT, sign, zero)
                };
                (r, Some(carry))
            }
            "s_addc_u32" | "s_subb_u32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let cin = self.scc_in(inst)?;
                let (r, carry) = self.add_sub_carry(c, name == "s_addc_u32", a, b, Some(cin));
                (r, Some(carry))
            }
            "s_mul_i32" | "s_mulk_i32" => {
                let a = src32(self, 0)?;
                let b = if name == "s_mulk_i32" {
                    sext16(self)
                } else {
                    src32(self, 1)?
                };
                (self.s.m.bin(c, Bin::Mul, a, b), None)
            }
            "s_mul_hi_u32" | "s_mul_hi_i32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                (self.mul_hi(a, b, name.ends_with("i32")), None)
            }
            "s_flbit_i32_b32" | "s_flbit_i32" => {
                // The first bit from the top (differing from the sign for
                // the signed form), -1 for none: DXIL's first-bit-high.
                let a = src32(self, 0)?;
                let op = if name == "s_flbit_i32_b32" { 33 } else { 34 };
                let r = self
                    .s
                    .op(c, "unaryBits.i32", Attr::ReadNone, self.s.t.i32, op, &[a]);
                (r, None)
            }
            "s_ff1_i32_b32" | "s_bcnt1_i32_b32" | "s_ff0_i32_b32" | "s_bcnt0_i32_b32" => {
                // First set (or clear) bit (-1 for none, as DXIL's), or the bit count.
                let mut a = src32(self, 0)?;
                if matches!(name, "s_ff0_i32_b32" | "s_bcnt0_i32_b32") {
                    let ones = self.s.m.i32(u32::MAX);
                    a = self.s.m.bin(c, Bin::Xor, a, ones);
                }
                let op = if matches!(name, "s_ff1_i32_b32" | "s_ff0_i32_b32") {
                    32
                } else {
                    31
                };
                let r = self
                    .s
                    .op(c, "unaryBits.i32", Attr::ReadNone, self.s.t.i32, op, &[a]);
                (r, None)
            }
            "s_bfe_u32" | "s_bfe_i32" => {
                // src1: offset in bits 0-4, width in bits 16-22.
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let (k16, k127) = (self.s.m.i32(16), self.s.m.i32(0x7F));
                let w = self.s.m.bin(c, Bin::LShr, b, k16);
                let w = self.s.m.bin(c, Bin::And, w, k127);
                (self.bfe(a, b, w, name == "s_bfe_i32"), None)
            }
            "s_pack_ll_b32_b16" | "s_pack_lh_b32_b16" | "s_pack_hh_b32_b16" => {
                // Two 16-bit halves into one dword (SCC untouched): the low
                // half from src0's low (ll, lh) or high (hh) half, the high
                // half from src1's low (ll) or high (lh, hh) half.
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let (k16, low16, high16) = (
                    self.s.m.i32(16),
                    self.s.m.i32(0xFFFF),
                    self.s.m.i32(0xFFFF_0000),
                );
                let lo = if name == "s_pack_hh_b32_b16" {
                    self.s.m.bin(c, Bin::LShr, a, k16)
                } else {
                    self.s.m.bin(c, Bin::And, a, low16)
                };
                let hi = if name == "s_pack_ll_b32_b16" {
                    self.s.m.bin(c, Bin::Shl, b, k16)
                } else {
                    self.s.m.bin(c, Bin::And, b, high16)
                };
                (self.s.m.bin(c, Bin::Or, lo, hi), None)
            }
            "s_and_b32" | "s_or_b32" | "s_xor_b32" | "s_andn2_b32" | "s_orn2_b32"
            | "s_nand_b32" | "s_nor_b32" | "s_xnor_b32" => {
                let (a, mut b) = (src32(self, 0)?, src32(self, 1)?);
                let ones = self.s.m.i32(u32::MAX);
                if name.contains("n2") {
                    b = self.s.m.bin(c, Bin::Xor, b, ones);
                }
                let op = match &name[2..5] {
                    "and" | "nan" => Bin::And,
                    "or_" | "orn" | "nor" => Bin::Or,
                    _ => Bin::Xor,
                };
                let mut r = self.s.m.bin(c, op, a, b);
                if matches!(name, "s_nand_b32" | "s_nor_b32" | "s_xnor_b32") {
                    r = self.s.m.bin(c, Bin::Xor, r, ones);
                }
                (r, None)
            }
            "s_lshl_b32" | "s_lshr_b32" | "s_ashr_i32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let k31 = self.s.m.i32(31);
                let b = self.s.m.bin(c, Bin::And, b, k31);
                let op = match name {
                    "s_lshl_b32" => Bin::Shl,
                    "s_lshr_b32" => Bin::LShr,
                    _ => Bin::AShr,
                };
                (self.s.m.bin(c, op, a, b), None)
            }
            "s_lshl1_add_u32" | "s_lshl2_add_u32" | "s_lshl3_add_u32" | "s_lshl4_add_u32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let shift = u32::from(name.as_bytes()[6] - b'0');
                let k = self.s.m.i32(shift);
                let t = self.s.m.bin(c, Bin::Shl, a, k);
                let r = self.s.m.bin(c, Bin::Add, t, b);
                // SCC is the 32-bit unsigned carry-out of `(a << shift) + b`:
                // either non-zero bits were shifted out of `a`, or `t + b` wrapped.
                let hi_shift = self.s.m.i32(32 - shift);
                let hi = self.s.m.bin(c, Bin::LShr, a, hi_shift);
                let z = self.s.m.i32(0);
                let shift_ov = self.s.m.cmp(c, pred::NE, hi, z);
                let add_ov = self.s.m.cmp(c, pred::IULT, r, t);
                let carry = self.s.m.bin(c, Bin::Or, shift_ov, add_ov);
                (r, Some(carry))
            }
            "s_min_u32" | "s_max_u32" | "s_min_i32" | "s_max_i32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let p = match name {
                    "s_min_u32" => pred::IULT,
                    "s_max_u32" => pred::IUGT,
                    "s_min_i32" => pred::SLT,
                    _ => pred::SGT,
                };
                let t = self.s.m.cmp(c, p, a, b);
                // SCC is 1 iff src0 won the comparison (`src0 < src1` or `src0 > src1`).
                (self.s.m.select(c, t, a, b), Some(t))
            }
            "s_abs_i32" => {
                let a = src32(self, 0)?;
                let z = self.s.m.i32(0);
                let neg = self.s.m.cmp(c, pred::SLT, a, z);
                let n = self.s.m.bin(c, Bin::Sub, z, a);
                (self.s.m.select(c, neg, n, a), None)
            }
            "s_bitset0_b32" | "s_bitset1_b32" => {
                // Sets (clears) bit src[4:0] of the destination it reads.
                let old = self.operand(inst, dst.as_ref().ok_or("a missing operand")?)?;
                let a = src32(self, 0)?;
                let (k31, one) = (self.s.m.i32(31), self.s.m.i32(1));
                let a = self.s.m.bin(c, Bin::And, a, k31);
                let bit = self.s.m.bin(c, Bin::Shl, one, a);
                if name == "s_bitset1_b32" {
                    (self.s.m.bin(c, Bin::Or, old, bit), None)
                } else {
                    let ones = self.s.m.i32(u32::MAX);
                    let nb = self.s.m.bin(c, Bin::Xor, bit, ones);
                    (self.s.m.bin(c, Bin::And, old, nb), None)
                }
            }
            "s_sext_i32_i16" => {
                let a = src32(self, 0)?;
                let k16 = self.s.m.i32(16);
                let x = self.s.m.bin(c, Bin::Shl, a, k16);
                (self.s.m.bin(c, Bin::AShr, x, k16), None)
            }
            "s_absdiff_i32" => {
                // |S0 - S1| (wrapping); SCC: the result is not 0.
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let d = self.s.m.bin(c, Bin::Sub, a, b);
                let z = self.s.m.i32(0);
                let neg = self.s.m.bin(c, Bin::Sub, z, d);
                let below = self.s.m.cmp(c, pred::SLT, d, z);
                let r = self.s.m.select(c, below, neg, d);
                let nonzero = self.s.m.cmp(c, pred::NE, r, z);
                (r, Some(nonzero))
            }
            "s_bfm_b32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let k31 = self.s.m.i32(31);
                let one = self.s.m.i32(1);
                let a = self.s.m.bin(c, Bin::And, a, k31);
                let b = self.s.m.bin(c, Bin::And, b, k31);
                let m = self.s.m.bin(c, Bin::Shl, one, a);
                let m = self.s.m.bin(c, Bin::Sub, m, one);
                (self.s.m.bin(c, Bin::Shl, m, b), None)
            }
            _ => return Err(name),
        };
        self.set(lo, Val::I32(r));
        if let Some(scc) = scc {
            let val = match carry {
                Some(k) => Val::Bit(k),
                None if matches!(
                    name,
                    "s_mov_b32"
                        | "s_movk_i32"
                        | "s_cselect_b32"
                        | "s_cmov_b32"
                        | "s_cmovk_i32"
                        | "s_brev_b32"
                        | "s_mul_i32"
                        | "s_mulk_i32"
                ) =>
                {
                    return Ok(());
                }
                None => {
                    let z = self.s.m.i32(0);
                    Val::Bit(self.s.m.cmp(c, pred::NE, r, z))
                }
            };
            self.vals.insert(scc, val);
        }
        Ok(())
    }
}
