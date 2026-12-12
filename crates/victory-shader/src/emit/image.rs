//! Lower image operations and address operands to DXIL.

use super::*;

impl Lower<'_> {
    pub(super) fn image(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Image {
            data,
            addr,
            dmask,
            dim,
            unorm,
            a16,
            d16,
            tfe,
            lwe,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        if *tfe || *lwe {
            return Err("an image access with tfe or lwe");
        }
        let name = inst.name();
        // A load or sample with no channel enabled returns the first.
        let dmask = if *dmask == 0 { &1 } else { dmask };
        let site = (b, i);
        let guard = self.memory_guard(b, i)?;
        let c = self.cur;
        let (kind, coords) = match dim {
            0 => (1, 1),
            1 => (2, 2),
            2 => (4, 3),
            // Sampled (face coordinates and face, see `cube_direction`) or
            // sized only.
            3 if name.starts_with("image_sample")
                || name.starts_with("image_gather")
                || name == "image_get_resinfo" =>
            {
                (5, 3)
            }
            4 => (6, 2),
            5 => (7, 3),
            _ => return Err("an image dimension (cube loads or MSAA)"),
        };
        // Address VGPRs in order.
        let mut regs = Vec::new();
        for a in addr {
            if let Operand::Vector { reg, dwords } = *a {
                regs.extend((0..dwords).map(|k| reg + k));
            }
        }
        // Full 32-bit address VGPR at `reg_idx` (offset, bias, z-compare).
        let addr_u32 = |l: &mut Self, reg_idx: usize| -> Result<V, Why> {
            let r = *regs.get(reg_idx).ok_or("an image address")?;
            let v = inst.read(Reg::V(r)).ok_or("an image address")?;
            l.i32_of(v)
        };
        // Packed address components share a VGPR, low half first.
        let addr_component =
            |l: &mut Self, base: usize, k: usize, packed: bool| -> Result<V, Why> {
                let x = addr_u32(l, base + if packed { k / 2 } else { k })?;
                if !packed {
                    return Ok(x);
                }
                let c = l.cur;
                let (sh, mask) = (l.s.m.i32(16 * (k as u32 % 2)), l.s.m.i32(0xFFFF));
                let x = l.s.m.bin(c, Bin::LShr, x, sh);
                Ok(l.s.m.bin(c, Bin::And, x, mask))
            };
        let addr_packed = |l: &mut Self, base: usize, k: usize| addr_component(l, base, k, *a16);
        let addr_val = |l: &mut Self, k: usize| addr_packed(l, 0, k);
        let src = self
            .descriptors
            .get(&(site, false))
            .copied()
            .ok_or("an untracked image")?;
        let store = name.starts_with("image_store");
        let uav = store
            || self
                .used_kind(src)
                .is_some_and(|u| u.kind == ResourceType::Uav);
        // A UAV inside an ordered section is a rasterizer ordered view.
        let ordered = uav && self.ordered.contains(&site);
        if ordered {
            self.s.flags |= flags::ROVS;
        }
        let rov = if ordered { 0x2000 } else { 0 };
        let props = (kind | if uav { 0x1000 } else { 0 } | rov, 0x409);
        if let Some(op) = name.strip_prefix("image_atomic_") {
            // GLC returns the old value. DXIL implements subtraction by adding
            // the two's complement of the operand at the same width.
            let code = match op {
                "add" | "sub" => 0,
                "and" => 1,
                "or" => 2,
                "xor" => 3,
                "smin" => 4,
                "smax" => 5,
                "umin" => 6,
                "umax" => 7,
                "swap" => 8,
                "cmpswap" => u32::MAX,
                _ => return Err(name),
            };
            let Fields::Image { cache, .. } = &inst.fields else {
                unreachable!()
            };
            // 16-bit coordinates (a16) are read as `addr_val` reads them.
            if *d16 {
                return Err("a 16-bit image atomic");
            }
            // Compare-exchange consumes a replacement followed by a comparand.
            let compare = code == u32::MAX;
            let wide = match (compare, *dmask) {
                (false, 1) | (true, 3) => false,
                (false, 3) | (true, 15) => true,
                _ => return Err("an image atomic data mask"),
            };
            let iu = self.s.m.undef(self.s.t.i32);
            let mut cs = vec![iu; 3];
            for (k, slot) in cs.iter_mut().enumerate().take(coords) {
                *slot = addr_val(self, k)?;
            }
            let Operand::Vector { reg, .. } = *data else {
                return Err("image atomic data");
            };
            let width = if wide { 2 } else { 1 };
            let vals = self.vgprs(inst, data, if compare { 2 * width } else { width })?;
            let (ty, component) = if wide {
                self.s.flags |= flags::INT64 | flags::ATOMIC_TYPED64 | flags::ATOMIC_HEAP64;
                (self.s.m.int(64), 0x107) // one uint64_t in an R32G32_UINT view
            } else {
                (self.s.t.i32, 0x105)
            };
            let original = if wide {
                self.join64(vals[0], vals[1])
            } else {
                vals[0]
            };
            let value = if op == "sub" {
                let zero = self.s.m.int_const(ty, 0);
                self.s.m.bin(c, Bin::Sub, zero, original)
            } else {
                original
            };
            let h = self.handle(site, src, false, (kind | 0x1000 | rov, component))?;
            let mut args = vec![h];
            let (intrinsic, opcode) = if compare {
                let comparand = if wide {
                    self.join64(vals[2], vals[3])
                } else {
                    vals[1]
                };
                args.extend(cs);
                args.extend([comparand, value]);
                let intrinsic = if wide {
                    "atomicCompareExchange.i64"
                } else {
                    "atomicCompareExchange.i32"
                };
                (intrinsic, 79)
            } else {
                args.push(self.s.m.i32(code));
                args.extend(cs);
                args.push(value);
                (
                    if wide {
                        "atomicBinOp.i64"
                    } else {
                        "atomicBinOp.i32"
                    },
                    78,
                )
            };
            let at = self.begin_guarded(guard);
            let r = self
                .s
                .op(self.cur, intrinsic, Attr::NoUnwind, ty, opcode, &args);
            if cache.glc {
                let old = self.end_guarded(at, &[(r, original)])[0];
                if wide {
                    let (lo, hi) = self.split64(old);
                    self.write(inst, Reg::V(reg), lo, None);
                    self.write(inst, Reg::V(reg + 1), hi, None);
                } else {
                    self.write(inst, Reg::V(reg), old, None);
                }
            } else {
                self.end_guarded(at, &[]);
            }
            return Ok(());
        }
        if store {
            if name != "image_store" {
                return Err("an image store to a mip level");
            }
            // shortcut: stores are taken to write all four channels of a
            // float format (the console converts by the view's format).
            // One channel goes into a view the program also counts in.
            let counter = *dmask == 1 && self.is_counter(src);
            // The first one, two or three channels (R, RG, RGB): the data
            // holds those, packed; a view of a format with that many has no
            // others to keep (the title's own compute programs, P.4, write
            // single-channel targets so). Other masks could leave channels
            // the format has: refused.
            let prefix = matches!(*dmask, 1 | 3 | 7) && !counter;
            // Other masks (553 of 566 P.4 programs: alpha alone, `0x8`, to
            // mark texels a pass did not light): the texel is read, the
            // channels the mask names replaced, all four written back.
            // shortcut: right where each texel has one writing thread in the
            // dispatch, as in those programs (each thread takes one entry of
            // a list of texels); two threads writing different channels of
            // one texel at once could lose one's write.
            // `VICTORY_PARTIAL_IMAGE_STORES=0` refuses them, as before.
            let merge = *dmask != 0xF && !counter && !prefix;
            if merge && crate::envs::var_os("VICTORY_WHY_MERGE").is_some() {
                eprintln!(
                    "WHY-MERGE image store of mask {dmask:#x} merged with a read of the texel at {:#x}",
                    inst.machine.offset
                );
            }
            if merge
                && crate::envs::var_os("VICTORY_PARTIAL_IMAGE_STORES").is_some_and(|v| v == "0")
            {
                return Err("an image store of some channels");
            }
            let iu = self.s.m.undef(self.s.t.i32);
            let mut cs = vec![iu; 3];
            for (k, slot) in cs.iter_mut().enumerate().take(coords) {
                *slot = addr_val(self, k)?;
            }
            let Operand::Vector { reg, .. } = *data else {
                return Err("image store data");
            };
            if counter {
                let v = inst.read(Reg::V(reg)).ok_or("image store data")?;
                let x = self.i32_of(v)?;
                // A 16-bit integer, extended by the view's sign: the same
                // number either way only if it is known to be small.
                if *d16 && !self.s.m.int_k(x).is_some_and(|(_, k)| k < 0x8000) {
                    return Err("a 16-bit image store of one channel");
                }
                let h = self.handle(site, src, false, (kind | 0x1000 | rov, 0x105))?;
                let at = self.begin_guarded(guard);
                // All four channels are written (the validator wants them
                // all): the view has the first alone.
                let mut args = vec![h];
                args.extend(cs);
                args.extend([x; 4]);
                args.push(self.s.m.i8(0xF));
                let void = self.s.t.void;
                self.s.op(
                    self.cur,
                    "textureStore.i32",
                    Attr::NoUnwind,
                    void,
                    67,
                    &args,
                );
                self.end_guarded(at, &[]);
                return Ok(());
            }
            let h = self.handle(site, src, false, props)?;
            let at = self.begin_guarded(guard);
            // The texel as it is, for the channels a merged store keeps.
            let kept = if merge {
                self.s.flags |= flags::TYPED_UAV_LOADS;
                let mut args = vec![h, iu];
                args.extend(&cs);
                args.extend([iu; 3]);
                let rr = self.s.t.res_ret;
                Some(
                    self.s
                        .op(self.cur, "textureLoad.f32", Attr::ReadOnly, rr, 66, &args),
                )
            } else {
                None
            };
            let mut vals = Vec::new();
            let present = (*dmask as u32).count_ones() as u8;
            for c in 0..4u8 {
                // The data register of channel `c`: the channels the mask
                // names, packed in order.
                let k = if merge {
                    if *dmask & (1 << c) == 0 {
                        let r = kept.expect("loaded");
                        vals.push(self.s.m.extract(self.cur, r, u32::from(c)));
                        continue;
                    }
                    (*dmask & ((1u8 << c) - 1)).count_ones() as u8
                } else {
                    c
                };
                if k >= present {
                    // A channel the store does not write (a prefix mask).
                    vals.push(self.s.m.f32(0));
                    continue;
                }
                // d16: two f16 channels per VGPR, low half first.
                let r = if *d16 { k / 2 } else { k };
                let v = inst.read(Reg::V(reg + r)).ok_or("image store data")?;
                let (val, mode) = if *d16 {
                    let mut x = self.i32_of(v)?;
                    if k % 2 == 1 {
                        let k16 = self.s.m.i32(16);
                        x = self.s.m.bin(self.cur, Bin::LShr, x, k16);
                    }
                    let f32t = self.s.t.f32;
                    let f = self
                        .s
                        .op(self.cur, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[x]);
                    (f, NanGuard::Color16)
                } else {
                    let known_float = self.floats.contains_key(&v);
                    (
                        self.float_of(v)?,
                        if known_float {
                            NanGuard::FloatStore
                        } else {
                            NanGuard::RawStore
                        },
                    )
                };
                vals.push(self.nan_guard(val, mode));
            }
            let mut args = vec![h];
            args.extend(cs);
            args.extend(vals);
            args.push(self.s.m.i8(0xF));
            let void = self.s.t.void;
            self.s.op(
                self.cur,
                "textureStore.f32",
                Attr::NoUnwind,
                void,
                67,
                &args,
            );
            self.end_guarded(at, &[]);
            return Ok(());
        }
        let (form, g16) = name
            .strip_suffix("_g16")
            .map_or((name, false), |form| (form, true));
        let has_cl = form.ends_with("_cl");
        let (op, sample) = match form {
            "image_sample" | "image_sample_o" | "image_sample_cl" => (60, true),
            "image_sample_lz" | "image_sample_l" | "image_sample_lz_o" => (62, true),
            "image_sample_b" | "image_sample_b_cl" => (61, true),
            "image_sample_c_lz" => (65, true),
            "image_sample_d" | "image_sample_d_cl" => (63, true),
            "image_get_lod" if self.s.pixel => (81, true),
            // Implicit derivatives: pixel shaders only.
            "image_sample_c" if self.s.pixel => (64, true),
            "image_sample_c_cl" if self.s.pixel => (64, true),
            "image_gather4_b" if self.s.pixel => (73, true),
            "image_gather4" | "image_gather4_lz" | "image_gather4_lz_o" | "image_gather4_l"
            | "image_gather4_l_o" => (73, true),
            "image_load" | "image_load_mip" => (66, false),
            "image_get_resinfo" => (72, false),
            _ => return Err(name),
        };
        if op == 72 {
            // Width, height, depth or layers, levels (per dmask) of the level
            // in the first address: DXIL's dimensions; a channel DXIL leaves
            // out reads 1 (UAVs: one level).
            let h = self.handle(site, src, false, props)?;
            let mip = if uav {
                self.s.m.undef(self.s.t.i32)
            } else {
                addr_val(self, 0)?
            };
            let i32t = self.s.t.i32;
            let dims = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
            let d = self
                .s
                .op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, mip]);
            let one = self.s.m.i32(1);
            let present = match kind {
                1 => [true, false, false, true],
                2 | 5 | 6 => [true, true, false, true],
                _ => [true, true, true, true],
            };
            let Operand::Vector { reg, .. } = *data else {
                return Err("an image result");
            };
            for (k, ch) in (0..4u32).filter(|ch| dmask >> ch & 1 != 0).enumerate() {
                let x = if ch == 3 && uav || !present[ch as usize] {
                    one
                } else {
                    self.s.m.extract(c, d, ch)
                };
                self.write(inst, Reg::V(reg + k as u8), x, guard);
            }
            return Ok(());
        }
        if uav && op != 66 {
            return Err("sampling a UAV");
        }
        let h = self.handle(site, src, false, props)?;
        let fu = self.s.m.undef(self.s.t.f32);
        let iu = self.s.m.undef(self.s.t.i32);
        // A gather at a named level, done as four texel reads (below).
        let mut gathered: Option<[V; 4]> = None;
        let r = if sample {
            let ss = self
                .descriptors
                .get(&(site, true))
                .copied()
                .ok_or("an untracked sampler")?;
            // Comparison: the reference value is the first address after
            // the bias, and the sampler is a comparison sampler.
            let cmp = matches!(op, 64 | 65);
            if cmp && (*a16 || dmask.count_ones() != 1) {
                return Err("a comparison sample of 16-bit coordinates or several channels");
            }
            let mut sampler_choice: Option<(V, Vec<u32>)> = None;
            let sh = match ss {
                Source::Phi { block, args } => {
                    match self.sampler_phi_choice(*block, args, cmp, 8) {
                        Ok((None, regs)) => self.s.sampler_handle(self.cur, regs[0]),
                        Ok((Some(idx), regs)) => {
                            let first = self.s.sampler_handle(self.cur, regs[0]);
                            sampler_choice = Some((idx, regs));
                            first
                        }
                        Err(_) => {
                            self.handle(site, ss, true, (14 | if cmp { 0x8000 } else { 0 }, 0))?
                        }
                    }
                }
                _ => self.handle(site, ss, true, (14 | if cmp { 0x8000 } else { 0 }, 0))?,
            };
            // Texel offsets (`_o`) come first: x in bits 0-5, y in 8-13,
            // signed (programmable offsets: gathers only).
            let offset_word = form.ends_with("_o");
            let first = usize::from(offset_word)
                + usize::from(
                    name.starts_with("image_sample_b") || name.starts_with("image_gather4_b"),
                )
                + usize::from(cmp);
            // Coordinates the size divides (not the array slice); explicit
            // gradients (x then y) come before the coordinates.
            let spatial = coords - usize::from(kind == 6 || kind == 7);
            // A cube's gradients are the two of its face coordinates.
            let grads = if kind == 5 { 2 } else { spatial };
            let deriv_regs = if op == 63 {
                if g16 { grads.div_ceil(2) } else { grads }
            } else {
                0
            };
            let coord_base = first + 2 * deriv_regs;
            let to_float_component = |l: &mut Self, x: V, packed: bool| {
                if packed {
                    let f = l.s.t.f32;
                    l.s.op(l.cur, "legacyF16ToF32", Attr::ReadNone, f, 131, &[x])
                } else {
                    l.as_float(x)
                }
            };
            let to_float = |l: &mut Self, x: V| to_float_component(l, x, *a16);
            // Each gradient direction starts at a VGPR boundary.
            let gradient = |l: &mut Self, axis: usize, component: usize| -> Result<V, Why> {
                let x = addr_component(l, first + axis * deriv_regs, component, g16)?;
                Ok(to_float_component(l, x, g16))
            };
            if kind == 5 && (*unorm || op == 81) {
                return Err("a cube sample with texel coordinates or a level query");
            }
            let radv = host_radv();
            let tex_gather_bridge = radv & crate::emit::radv_bridge::TEX_GATHER != 0;
            let compute_quad_sample =
                matches!(op, 60 | 61) && self.s.threads.is_some() && self.s.mesh.is_none();
            let cube_raw = kind == 5
                && (radv & crate::emit::radv_bridge::CUBE_RAW != 0)
                && !compute_quad_sample
                && (op != 73
                    || (tex_gather_bridge
                        && matches!(
                            name,
                            "image_gather4"
                                | "image_gather4_b"
                                | "image_gather4_l"
                                | "image_gather4_l_o"
                                | "image_gather4_lz"
                        )));
            // A level query takes no array slice (the code may pass anything
            // there, e.g. an unwritten register; DXIL wants it undefined).
            let read = if op == 81 { spatial } else { coords };
            // The coordinates the host's sampler takes, of the coordinate
            // VGPRs' values `raw` (from `coord_base`): the f16 halves under
            // a16, a cube's direction (unless passed raw through RADV.cube_raw),
            // texel coordinates divided by level 0's size.
            let make_coords = |l: &mut Self, raw: &[V]| -> Vec<V> {
                let mut cs = vec![fu; 4];
                for (k, slot) in cs.iter_mut().enumerate().take(read) {
                    let mut x = raw[if *a16 { k / 2 } else { k }];
                    if *a16 {
                        let c = l.cur;
                        let (sh, mask) = (l.s.m.i32(16 * (k as u32 % 2)), l.s.m.i32(0xFFFF));
                        let t = l.s.m.bin(c, Bin::LShr, x, sh);
                        x = l.s.m.bin(c, Bin::And, t, mask);
                    }
                    *slot = to_float(l, x);
                }
                if kind == 5 && !cube_raw {
                    let dir = l.cube_direction(cs[0], cs[1], cs[2]);
                    cs[..3].copy_from_slice(&dir);
                }
                if *unorm {
                    // Texel coordinates: divided by the size of level 0.
                    let i32t = l.s.t.i32;
                    let dims = l.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
                    let z = l.s.m.i32(0);
                    let d =
                        l.s.op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, z]);
                    for (k, slot) in cs.iter_mut().enumerate().take(spatial) {
                        let n = l.s.m.extract(c, d, k as u32);
                        let n = l.s.m.cast(c, Cast::UiToFp, n, l.s.t.f32);
                        *slot = l.s.m.bin(c, Bin::SDiv, *slot, n);
                    }
                }
                cs
            };
            let coord_regs = if *a16 { read.div_ceil(2) } else { read };
            let raw = (0..coord_regs)
                .map(|j| addr_u32(self, coord_base + j))
                .collect::<Result<Vec<_>, _>>()?;
            let cs = make_coords(self, &raw);
            if op == 81 {
                // The clamped then the unclamped level of detail. An array's
                // slice is not part of the coordinates here: the host's
                // `calculateLOD` wants it undef (a 2D array's third
                // coordinate, a 1D array's second and third).
                let (x0, x1, x2) = match kind {
                    6 => (cs[0], fu, fu),
                    7 => (cs[0], cs[1], fu),
                    _ => (cs[0], cs[1], cs[2]),
                };
                let Operand::Vector { reg, .. } = *data else {
                    return Err("an image result");
                };
                let f32t = self.s.t.f32;
                for (k, ch) in (0..2u32).filter(|ch| dmask >> ch & 1 != 0).enumerate() {
                    let clamped = self.s.m.bool(ch == 0);
                    let lod = self.s.op(
                        c,
                        "calculateLOD.f32",
                        Attr::ReadOnly,
                        f32t,
                        81,
                        &[h, sh, x0, x1, x2, clamped],
                    );
                    let x = self.as_int(lod);
                    self.write(inst, Reg::V(reg + k as u8), x, guard);
                }
                return Ok(());
            }
            let offsets = if kind == 5 {
                0
            } else {
                (coords - usize::from(kind == 6 || kind == 7)).min(3)
            };
            let zero = self.s.m.i32(0);
            let mut os = vec![iu; 3];
            for o in os.iter_mut().take(offsets) {
                *o = zero;
            }
            if offset_word && offsets > 0 {
                // The offset word is always 32-bit (6-bit signed X/Y/Z in bits
                // 0..5, 8..13, 16..21), even under `a16`. DXIL `sample*` ops
                // require immediate constant offsets in -8..=7; fold constant
                // words in range directly, and keep dynamic extraction for
                // programmable gathers / out-of-range offsets.
                let w = addr_u32(self, 0)?;
                let folded = self.s.m.int_value(w).and_then(|w| {
                    let w = w as u32;
                    let fields: Vec<i32> = (0..offsets)
                        .map(|k| {
                            let x = (w >> (8 * k) & 0x3F) as i32;
                            if x >= 32 { x - 64 } else { x }
                        })
                        .collect();
                    fields
                        .iter()
                        .all(|&f| (-8..=7).contains(&f))
                        .then_some(fields)
                });
                if let Some(fields) = folded {
                    for (o, f) in os.iter_mut().zip(fields) {
                        *o = self.s.m.i32(f as u32);
                    }
                } else {
                    for (k, at) in [(0, 26), (1, 18), (2, 10)].into_iter().take(offsets) {
                        // Bits at..at+5 sign-extended: shift up, then down.
                        let left = self.s.m.i32(at);
                        let t = self.s.m.bin(c, Bin::Shl, w, left);
                        let k26 = self.s.m.i32(26);
                        os[k] = self.s.m.bin(c, Bin::AShr, t, k26);
                    }
                }
            }
            let mut args = vec![h, sh];
            args.extend(&cs);
            let clamp = if has_cl {
                let x = addr_packed(self, coord_base, coords)?;
                to_float(self, x)
            } else {
                fu
            };
            let call_sample = |l: &mut Self,
                               intrinsic: &str,
                               opcode: u32,
                               args: &[V],
                               gathered: &mut Option<[V; 4]>|
             -> V {
                let Some((idx, ref regs)) = sampler_choice else {
                    return l
                        .s
                        .op(c, intrinsic, Attr::ReadOnly, l.s.t.res_ret, opcode, args);
                };
                let merge = l.s.m.new_block();
                let mut cur_test = c;
                let mut per_ch: [Vec<(V, usize)>; 4] = Default::default();
                let mut last_r = args[0];
                for (i, &reg) in regs.iter().enumerate() {
                    let arm = if i + 1 == regs.len() {
                        cur_test
                    } else {
                        let arm = l.s.m.new_block();
                        let next = l.s.m.new_block();
                        let k = l.s.m.i32(i as u32);
                        let cond = l.s.m.cmp(cur_test, pred::EQ, idx, k);
                        l.s.m.terminate(cur_test, Term::CondBr(cond, arm, next));
                        cur_test = next;
                        arm
                    };
                    let mut arm_args = args.to_vec();
                    arm_args[1] = l.s.sampler_handle(arm, reg);
                    let r_i = l.s.op(
                        arm,
                        intrinsic,
                        Attr::ReadOnly,
                        l.s.t.res_ret,
                        opcode,
                        &arm_args,
                    );
                    for (ch, slot) in per_ch.iter_mut().enumerate() {
                        let v = l.s.m.extract(arm, r_i, ch as u32);
                        slot.push((v, arm));
                    }
                    l.s.m.terminate(arm, Term::Br(merge));
                    last_r = r_i;
                }
                let mut phis = [fu; 4];
                for (ch, incoming) in per_ch.into_iter().enumerate() {
                    let phi = l.s.m.phi(merge, l.s.t.f32);
                    l.s.m.set_phi(phi, incoming);
                    phis[ch] = phi;
                }
                *gathered = Some(phis);
                l.cur = merge;
                last_r
            };
            // With a16 the bias is an f16 in the low half of its word (the
            // word is whole, the value is not).
            let read_bias = |l: &mut Self| -> Result<V, Why> {
                let bias = addr_u32(l, usize::from(offset_word))?;
                Ok(if *a16 {
                    let low = l.s.m.i32(0xFFFF);
                    let bias = l.s.m.bin(c, Bin::And, bias, low);
                    to_float(l, bias)
                } else {
                    l.as_float(bias)
                })
            };
            match op {
                // A compute program: the console runs it in whole-quad mode and
                // its sampler takes derivatives from each quad (lanes 4k..4k+3:
                // top-left, top-right, bottom-left, bottom-right). Compute
                // shaders have no screen derivatives in DXIL, so synthesize
                // explicit gradients from quad neighbors via `sampleGrad`. A
                // bias scales both gradients by 2^bias (keeping anisotropy).
                60 | 61 if self.s.threads.is_some() && self.s.mesh.is_none() => {
                    self.cross_lane(false)?;
                    let bias = if op == 61 {
                        Some(read_bias(self)?)
                    } else {
                        None
                    };
                    let mut lanes: [Vec<V>; 3] = Default::default();
                    for (j, &x) in raw.iter().enumerate() {
                        let r = *regs.get(coord_base + j).ok_or("an image address")?;
                        let v = inst.read(Reg::V(r)).ok_or("an image address")?;
                        let q = self.quad_lanes(v, x);
                        for (l, x) in lanes.iter_mut().zip(q) {
                            l.push(x);
                        }
                    }
                    let [c0, c1, c2] = lanes.map(|raw| make_coords(self, &raw));
                    let scale = bias.map(|b| self.unary(21, b)); // 2^bias (Exp is base 2)
                    let mut g = vec![fu; 6];
                    for k in 0..if kind == 5 { 3 } else { spatial } {
                        let mut dx = self.s.m.bin(c, Bin::Sub, c1[k], c0[k]);
                        let mut dy = self.s.m.bin(c, Bin::Sub, c2[k], c0[k]);
                        if let Some(s) = scale {
                            dx = self.s.m.bin(c, Bin::Mul, dx, s);
                            dy = self.s.m.bin(c, Bin::Mul, dy, s);
                        }
                        g[k] = dx;
                        g[3 + k] = dy;
                    }
                    args.extend(&os);
                    args.extend(g);
                    args.push(clamp);
                    call_sample(self, "sampleGrad.f32", 63, &args, &mut gathered)
                }
                // A vertex or mesh program has no derivatives.
                // shortcut: such a sample reads level 0 (a bias: that level).
                60 if !self.s.pixel => {
                    if cube_raw {
                        let op_flags = self.s.m.i32(3);
                        let zero_f = self.s.m.f32(0);
                        call_sample(
                            self,
                            "radvCubeRaw",
                            crate::emit::shader::OP_RADV_CUBE_RAW,
                            &[h, sh, op_flags, cs[0], cs[1], cs[2], zero_f, fu, fu, fu, fu],
                            &mut gathered,
                        )
                    } else {
                        args.extend(&os);
                        args.push(self.s.m.f32(0));
                        call_sample(self, "sampleLevel.f32", 62, &args, &mut gathered)
                    }
                }
                60 => {
                    if cube_raw {
                        let op_flags = self.s.m.i32(1 | if has_cl { 0x10 } else { 0 });
                        call_sample(
                            self,
                            "radvCubeRaw",
                            crate::emit::shader::OP_RADV_CUBE_RAW,
                            &[h, sh, op_flags, cs[0], cs[1], cs[2], clamp, fu, fu, fu, fu],
                            &mut gathered,
                        )
                    } else {
                        args.extend(&os);
                        args.push(clamp);
                        call_sample(self, "sample.f32", 60, &args, &mut gathered)
                    }
                }
                61 => {
                    let bias = read_bias(self)?;
                    if cube_raw {
                        if self.s.pixel {
                            let op_flags = self.s.m.i32(2 | if has_cl { 0x10 } else { 0 });
                            call_sample(
                                self,
                                "radvCubeRaw",
                                crate::emit::shader::OP_RADV_CUBE_RAW,
                                &[
                                    h, sh, op_flags, cs[0], cs[1], cs[2], bias, clamp, fu, fu, fu,
                                ],
                                &mut gathered,
                            )
                        } else {
                            let op_flags = self.s.m.i32(3);
                            call_sample(
                                self,
                                "radvCubeRaw",
                                crate::emit::shader::OP_RADV_CUBE_RAW,
                                &[h, sh, op_flags, cs[0], cs[1], cs[2], bias, fu, fu, fu, fu],
                                &mut gathered,
                            )
                        }
                    } else {
                        args.extend(&os);
                        if self.s.pixel {
                            args.extend([bias, clamp]);
                            call_sample(self, "sampleBias.f32", 61, &args, &mut gathered)
                        } else {
                            // As above: the bias is the level.
                            args.push(bias);
                            call_sample(self, "sampleLevel.f32", 62, &args, &mut gathered)
                        }
                    }
                }
                63 if kind == 5 && cube_raw => {
                    // Pass pre-projected (s, t, face) and raw 2D face-space
                    // (ddx, ddy) straight through RADV.cube_raw so hardware
                    // executes anisotropic image_sample_d directly on cubemaps.
                    let ddx0 = gradient(self, 0, 0)?;
                    let ddx1 = gradient(self, 0, 1)?;
                    let ddy0 = gradient(self, 1, 0)?;
                    let ddy1 = gradient(self, 1, 1)?;
                    let op_flags = self.s.m.i32(4 | if has_cl { 0x10 } else { 0 });
                    call_sample(
                        self,
                        "radvCubeRaw",
                        crate::emit::shader::OP_RADV_CUBE_RAW,
                        &[
                            h, sh, op_flags, cs[0], cs[1], cs[2], ddx0, ddx1, ddy0, ddy1, clamp,
                        ],
                        &mut gathered,
                    )
                }
                63 if kind == 5 => {
                    // A cube with explicit gradients: the host wants them
                    // as changes of the direction, the console gives the
                    // changes of the face coordinates (the face is one
                    // unit wide). The level they select is taken from the
                    // longer of the two, in texels, and sampled directly.
                    // shortcut: no anisotropic filtering for these samples
                    // (the longer axis alone decides the level).
                    let mut len = [fu; 2];
                    for (axis, slot) in len.iter_mut().enumerate() {
                        let mut sum = self.s.m.f32(0);
                        for k in 0..2 {
                            let x = gradient(self, axis, k)?;
                            let sq = self.s.m.bin(c, Bin::Mul, x, x);
                            sum = self.s.m.bin(c, Bin::Add, sum, sq);
                        }
                        *slot = self.unary(24, sum); // square root
                    }
                    let longer = self.binary(35, len[0], len[1]); // maximum
                    let i32t = self.s.t.i32;
                    let dims = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
                    let z = self.s.m.i32(0);
                    let d = self
                        .s
                        .op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, z]);
                    let width = self.s.m.extract(c, d, 0);
                    let width = self.s.m.cast(c, Cast::UiToFp, width, self.s.t.f32);
                    let texels = self.s.m.bin(c, Bin::Mul, longer, width);
                    // DXIL's logarithm is the one to base 2 (it was taken for
                    // the natural one: every level came out 1.44 times too
                    // high; DexNom/VIctory 921d8d3b). A length of 0 gives
                    // minus infinity, which the sampler clamps to level 0.
                    // SampleLevel takes no clamp: the instruction's least
                    // level is applied here.
                    let lod = self.unary(23, texels);
                    let lod = if has_cl {
                        self.binary(35, lod, clamp)
                    } else {
                        lod
                    };
                    args.extend(&os);
                    args.push(lod);
                    call_sample(self, "sampleLevel.f32", 62, &args, &mut gathered)
                }
                63 => {
                    let mut g = vec![fu; 6];
                    for k in 0..spatial {
                        g[k] = gradient(self, 0, k)?;
                        g[3 + k] = gradient(self, 1, k)?;
                    }
                    args.extend(&os);
                    args.extend(g);
                    args.push(clamp);
                    call_sample(self, "sampleGrad.f32", 63, &args, &mut gathered)
                }
                64 | 65 => {
                    let reference = addr_u32(self, first - 1)?;
                    let reference = self.as_float(reference);
                    if cube_raw {
                        let op_flags = if op == 64 {
                            self.s.m.i32(5 | if has_cl { 0x10 } else { 0 })
                        } else {
                            self.s.m.i32(6)
                        };
                        call_sample(
                            self,
                            "radvCubeRaw",
                            crate::emit::shader::OP_RADV_CUBE_RAW,
                            &[
                                h, sh, op_flags, cs[0], cs[1], cs[2], reference, clamp, fu, fu, fu,
                            ],
                            &mut gathered,
                        )
                    } else {
                        args.extend(&os);
                        args.push(reference);
                        let name = if op == 64 {
                            args.push(clamp);
                            "sampleCmp.f32"
                        } else {
                            "sampleCmpLevelZero.f32"
                        };
                        call_sample(self, name, op, &args, &mut gathered)
                    }
                }
                62 => {
                    let lod = if name == "image_sample_l" {
                        let x = addr_packed(self, coord_base, coords)?;
                        to_float(self, x)
                    } else {
                        self.s.m.f32(0)
                    };
                    if cube_raw {
                        let op_flags = self.s.m.i32(3);
                        call_sample(
                            self,
                            "radvCubeRaw",
                            crate::emit::shader::OP_RADV_CUBE_RAW,
                            &[h, sh, op_flags, cs[0], cs[1], cs[2], lod, fu, fu, fu, fu],
                            &mut gathered,
                        )
                    } else {
                        args.extend(&os);
                        args.push(lod);
                        call_sample(self, "sampleLevel.f32", 62, &args, &mut gathered)
                    }
                }
                _ => {
                    if dmask.count_ones() != 1 {
                        return Err("a gather of several channels");
                    }
                    if tex_gather_bridge
                        && (matches!(
                            name,
                            "image_gather4_l" | "image_gather4_l_o" | "image_gather4_b"
                        ) || (name == "image_gather4" && self.s.pixel)
                            || (name == "image_gather4_lz" && cube_raw))
                    {
                        let cube_bit = if cube_raw { 0x10 } else { 0 };
                        let comp = self.s.m.i32(dmask.trailing_zeros());
                        let mut g_cs = [cs[0], cs[1], cs[2]];
                        let (base_op, aux) = match name {
                            "image_gather4" => (3u32, fu),
                            "image_gather4_b" => (2u32, read_bias(self)?),
                            "image_gather4_lz" => (1u32, self.s.m.f32(0)),
                            "image_gather4_l" | "image_gather4_l_o" => {
                                let lod = addr_packed(self, coord_base, coords)?;
                                let lod = to_float(self, lod);
                                if offset_word && spatial == 2 && kind != 5 {
                                    // GFX11/12 have no hardware image_gather4_l_o; fold the
                                    // signed 6-bit texel offset into normalized (u, v) at the
                                    // target mip level and emit a single hardware image_gather4_l.
                                    let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
                                    let dims =
                                        self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
                                    let z = self.s.m.i32(0);
                                    let d = self.s.op(
                                        c,
                                        "getDimensions",
                                        Attr::ReadOnly,
                                        dims,
                                        72,
                                        &[h, z],
                                    );
                                    let one_i = self.s.m.i32(1);
                                    let levels = self.s.m.extract(c, d, 3);
                                    let levels = self.s.op(
                                        c,
                                        "binary.i32",
                                        Attr::ReadNone,
                                        i32t,
                                        39,
                                        &[levels, one_i],
                                    );
                                    let last_mip = self.s.m.bin(c, Bin::Sub, levels, one_i);
                                    let zero_f = self.s.m.f32(0);
                                    let half_f = self.s.m.f32(0.5f32.to_bits());
                                    let lod_pos = self.binary(35, lod, zero_f);
                                    let lod_adj = self.s.m.bin(c, Bin::Add, lod_pos, half_f);
                                    let lod_flr = self.unary(27, lod_adj);
                                    let mip = self.s.m.cast(c, Cast::FpToUi, lod_flr, i32t);
                                    let mip = self.s.op(
                                        c,
                                        "binary.i32",
                                        Attr::ReadNone,
                                        i32t,
                                        40,
                                        &[mip, last_mip],
                                    );
                                    for k in 0..2 {
                                        let dim0 = self.s.m.extract(c, d, k as u32);
                                        let dim_mip = self.s.m.bin(c, Bin::LShr, dim0, mip);
                                        let dim_mip = self.s.op(
                                            c,
                                            "binary.i32",
                                            Attr::ReadNone,
                                            i32t,
                                            39,
                                            &[dim_mip, one_i],
                                        );
                                        let dim_f = self.s.m.cast(c, Cast::UiToFp, dim_mip, f32t);
                                        let off_f = self.s.m.cast(c, Cast::SiToFp, os[k], f32t);
                                        let delta = self.s.m.bin(c, Bin::SDiv, off_f, dim_f);
                                        g_cs[k] = self.s.m.bin(c, Bin::Add, cs[k], delta);
                                    }
                                }
                                (1u32, lod)
                            }
                            _ => unreachable!(),
                        };
                        let op_flags = self.s.m.i32(base_op | cube_bit);
                        let res = call_sample(
                            self,
                            "radvTexGather",
                            crate::emit::shader::OP_RADV_TEX_GATHER,
                            &[h, sh, op_flags, g_cs[0], g_cs[1], g_cs[2], comp, aux],
                            &mut gathered,
                        );
                        if matches!(name, "image_gather4_l" | "image_gather4_l_o")
                            && let Some(k) = crate::envs::var("VICTORY_GATHER_LEVEL_CONST")
                                .ok()
                                .and_then(|v| v.parse::<f32>().ok())
                        {
                            let k = self.s.m.f32(k.to_bits());
                            gathered = Some([k; 4]);
                        }
                        res
                    } else if matches!(name, "image_gather4" | "image_gather4_b") {
                        return Err("a gather with implicit level");
                    } else if matches!(name, "image_gather4_l" | "image_gather4_l_o")
                        && coords == 2
                        && spatial == 2
                    {
                        // The host's gather has no level: it read level 0
                        // where the title names one (the depth pyramid its
                        // occlusion tests read: most of the world was
                        // culled against the wrong depths). The four texels
                        // are read at the level instead, in the gather's
                        // order: (u0,v1) (u1,v1) (u1,v0) (u0,v0).
                        // With an offset too (`image_gather4_l_o`): the
                        // offset is in texels of that level.
                        // The title's meshlet culling takes a 4x4 block of
                        // the pyramid as one gather and three offset ones
                        // ((2,0), (0,2), (2,2)); the three read level 0,
                        // two texels beside the first one's place, so a
                        // meshlet three or four texels wide was tested
                        // against a quarter of what it covers.
                        // shortcut: the level is rounded to a whole one and
                        // coordinates past the edge are clamped, whatever
                        // the sampler says.
                        let lod = addr_packed(self, coord_base, coords)?;
                        let lod = to_float(self, lod);
                        let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
                        let zero = self.s.m.f32(0);
                        let lod = self.binary(35, lod, zero); // maximum
                        let lod = self.unary(26, lod); // round to nearest
                        let mip = self.s.m.cast(c, Cast::FpToUi, lod, i32t);
                        let dims = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
                        let d = self
                            .s
                            .op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, mip]);
                        let half = self.s.m.f32(0.5f32.to_bits());
                        let one = self.s.m.f32(1.0f32.to_bits());
                        let (mut lo, mut hi) = ([iu; 2], [iu; 2]);
                        for k in 0..2 {
                            let n = self.s.m.extract(c, d, k as u32);
                            let n = self.s.m.cast(c, Cast::UiToFp, n, f32t);
                            let last = self.s.m.bin(c, Bin::Sub, n, one);
                            let t = self.s.m.bin(c, Bin::Mul, cs[k], n);
                            let t = self.s.m.bin(c, Bin::Sub, t, half);
                            let first = self.unary(27, t); // round down
                            // The offset word's field (0 without one).
                            let by = self.s.m.cast(c, Cast::SiToFp, os[k], f32t);
                            let first = self.s.m.bin(c, Bin::Add, first, by);
                            let next = self.s.m.bin(c, Bin::Add, first, one);
                            for (slot, x) in [(&mut lo[k], first), (&mut hi[k], next)] {
                                let x = self.binary(35, x, zero); // maximum
                                let x = self.binary(36, x, last); // minimum
                                *slot = self.s.m.cast(c, Cast::FpToSi, x, i32t);
                            }
                        }
                        let ch = dmask.trailing_zeros();
                        let mut g = [fu; 4];
                        let mut read = None;
                        let texels = [
                            (lo[0], hi[1]),
                            (hi[0], hi[1]),
                            (hi[0], lo[1]),
                            (lo[0], lo[1]),
                        ];
                        for (slot, (x, y)) in g.iter_mut().zip(texels) {
                            let r = self.s.op(
                                c,
                                "textureLoad.f32",
                                Attr::ReadOnly,
                                self.s.t.res_ret,
                                66,
                                &[h, mip, x, y, iu, iu, iu, iu],
                            );
                            *slot = self.s.m.extract(c, r, ch);
                            read = Some(r);
                        }
                        // Experiment (P.4, the culling that hid the house):
                        // `VICTORY_GATHER_LEVEL_CONST=<f32>` makes every
                        // level gather read that value, so that an occlusion
                        // test against the depth pyramid can be ruled in or out.
                        if let Some(k) = crate::envs::var("VICTORY_GATHER_LEVEL_CONST")
                            .ok()
                            .and_then(|v| v.parse::<f32>().ok())
                        {
                            let k = self.s.m.f32(k.to_bits());
                            g = [k; 4];
                        }
                        gathered = Some(g);
                        read.expect("four reads")
                    } else {
                        args.extend(&os[..2]);
                        args.push(self.s.m.i32(dmask.trailing_zeros()));
                        call_sample(self, "textureGather.f32", 73, &args, &mut gathered)
                    }
                }
            }
        } else {
            let mut cs = vec![iu; 3];
            for (k, slot) in cs.iter_mut().enumerate().take(coords) {
                *slot = addr_val(self, k)?;
            }
            let mip = if name == "image_load_mip" {
                addr_val(self, coords)?
            } else if uav {
                // Our declarations have four channels.
                self.s.flags |= flags::TYPED_UAV_LOADS;
                iu
            } else {
                self.s.m.i32(0)
            };
            let mut args = vec![h, mip];
            args.extend(&cs);
            args.extend([iu, iu, iu]);
            self.s.op(
                c,
                "textureLoad.f32",
                Attr::ReadOnly,
                self.s.t.res_ret,
                66,
                &args,
            )
        };
        let Operand::Vector { reg, .. } = *data else {
            return Err("an image result");
        };
        let channels: Vec<u32> = if op == 73 {
            vec![0, 1, 2, 3]
        } else {
            (0..4).filter(|ch| dmask >> ch & 1 != 0).collect()
        };
        let c = self.cur;
        let d16_pack = host_radv() & crate::emit::radv_bridge::D16_PACK != 0;
        let xs = if *d16 && d16_pack {
            // Emit RADV.alu pack_2xf16 / f32_to_f16_lo so every channel use
            // is a direct nir_op_f2f16, allowing RADV's nir_opt_16bit_tex_image
            // to lower the texture/image instruction itself to hardware d16.
            let floats: Vec<V> = channels
                .into_iter()
                .map(|ch| match gathered {
                    Some(g) => g[ch as usize],
                    None => self.s.m.extract(c, r, ch),
                })
                .collect();
            let i32t = self.s.t.i32;
            floats
                .chunks(2)
                .map(|p| match *p {
                    [lo, hi] => self.s.op(
                        c,
                        "radvPack2xF16",
                        Attr::ReadNone,
                        i32t,
                        crate::emit::shader::OP_RADV_PACK_2XF16,
                        &[lo, hi],
                    ),
                    [lo] => self.s.op(
                        c,
                        "radvF32ToF16Lo",
                        Attr::ReadNone,
                        i32t,
                        crate::emit::shader::OP_RADV_F32_TO_F16_LO,
                        &[lo],
                    ),
                    _ => unreachable!(),
                })
                .collect()
        } else {
            let mut xs = Vec::new();
            for ch in channels {
                let x = match gathered {
                    Some(g) => g[ch as usize],
                    None => self.s.m.extract(c, r, ch),
                };
                xs.push(if *d16 {
                    // shortcut: d16 results are taken as floats (rounded to
                    // nearest even); integer formats would keep 16 bits.
                    let i32t = self.s.t.i32;
                    self.s
                        .op(c, "legacyF32ToF16", Attr::ReadNone, i32t, 130, &[x])
                } else {
                    self.as_int(x)
                });
            }
            if *d16 {
                // Two channels per VGPR, low half first (an odd last high half 0).
                let k16 = self.s.m.i32(16);
                xs = xs
                    .chunks(2)
                    .map(|p| match *p {
                        [lo, hi] => {
                            let hi = self.s.m.bin(c, Bin::Shl, hi, k16);
                            self.s.m.bin(c, Bin::Or, lo, hi)
                        }
                        _ => p[0],
                    })
                    .collect();
            }
            xs
        };
        for (k, x) in xs.into_iter().enumerate() {
            self.write(inst, Reg::V(reg + k as u8), x, guard);
        }
        Ok(())
    }

    /// The direction a cube sample's face coordinates stand for: the
    /// console takes s and t in [1, 2] (`v_cubesc`/`v_cubetc` over
    /// `|v_cubema|`, plus 1.5) and the face id (`v_cubeid`), which the
    /// host's cube sampling turns back into the same texel.
    // shortcut: the view is taken as a cube, not a cube array (whose face
    // operand adds 8 × the slice).
    fn cube_direction(&mut self, s: V, t: V, face: V) -> [V; 3] {
        let c = self.cur;
        let k = |l: &mut Self, v: f32| l.s.m.f32(v.to_bits());
        let (two, three) = (k(self, 2.0), k(self, 3.0));
        let u = self.s.m.bin(c, Bin::Mul, s, two);
        let u = self.s.m.bin(c, Bin::Sub, u, three);
        let v = self.s.m.bin(c, Bin::Mul, t, two);
        let v = self.s.m.bin(c, Bin::Sub, v, three);
        let z = self.s.m.f32(0x8000_0000);
        let (nu, nv) = (
            self.s.m.bin(c, Bin::Sub, z, u),
            self.s.m.bin(c, Bin::Sub, z, v),
        );
        let (one, mone) = (k(self, 1.0), k(self, -1.0));
        let f = self.s.m.cast(c, Cast::FpToUi, face, self.s.t.i32);
        // Per face +x, -x, +y, -y, +z, -z.
        let table = [
            [one, mone, u, u, u, nu],
            [nv, nv, one, mone, nv, nv],
            [nu, u, v, nv, one, mone],
        ];
        table.map(|row| {
            let mut r = row[0];
            for (n, &x) in row.iter().enumerate().skip(1) {
                let kn = self.s.m.i32(n as u32);
                let is = self.s.m.cmp(c, pred::EQ, f, kn);
                r = self.s.m.select(c, is, x, r);
            }
            r
        })
    }
}
