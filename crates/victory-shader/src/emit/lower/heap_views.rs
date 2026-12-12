//! Heap indices and the host metadata for selected buffer views.

use super::*;

impl Lower<'_> {
    /// The bytes per element of the buffer view `src` names, if the program
    /// picks it from the view heap at an index it computes (root type
    /// `ResourceHeap`): read from the host's table by heap slot in the
    /// current block.
    pub(super) fn slot_stride(&mut self, src: &Source) -> Result<Option<V>, Why> {
        let word = self.slot_word(src, false)?;
        Ok(word.map(|word| {
            let bits = self.s.m.i32(super::super::shader::VIEW_STRIDE_BITS);
            self.s.m.bin(self.cur, Bin::And, word, bits)
        }))
    }

    /// Whether the typed buffer view `src` names is one of an integer format,
    pub(super) fn integer_view(&mut self, src: &Source) -> Result<Option<(V, V)>, Why> {
        let Some(word) = self.slot_word(src, true)? else {
            return Ok(None);
        };
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let [int, signed] = [super::super::shader::VIEW_INTEGER, super::super::shader::VIEW_SIGNED].map(|bit| {
            let bit = self.s.m.i32(bit);
            let x = self.s.m.bin(c, Bin::And, word, bit);
            self.s.m.cmp(c, pred::NE, x, zero)
        });
        Ok(Some((int, signed)))
    }

    fn load_has_slot_word(&self, load: Site, tables: bool) -> bool {
        self.scalar
            .get(&load)
            .and_then(|a| self.x.native.layout.get(a.param))
            .is_some_and(|p| {
                p.root == RootType::ResourceHeap || (tables && p.root == RootType::Table)
            })
    }

    /// The host's stride and format word for a buffer view of a heap or table.
    pub(super) fn slot_word(&mut self, src: &Source, tables: bool) -> Result<Option<V>, Why> {
        let (key, slot) = match src {
            Source::Loaded { load, first } if self.load_has_slot_word(*load, tables) => {
                let key = (self.cur, *load, *first);
                if let Some(&v) = self.strides.get(&key) {
                    return Ok(Some(v));
                }
                (Some(key), self.heap_index(*load, *first, false)?)
            }
            Source::Select { args, .. }
                if matches!(
                    args.as_slice(),
                    [Source::Loaded { load: a, .. }, Source::Loaded { load: b, .. }]
                        if self.load_has_slot_word(*a, tables) && self.load_has_slot_word(*b, tables)
                ) =>
            {
                (None, self.lane_heap_index(src, false)?)
            }
            Source::Phi { block, args }
                if src.leaves().iter().all(|leaf| {
                    matches!(leaf, Source::Loaded { load, .. } if self.load_has_slot_word(*load, tables))
                }) =>
            {
                (None, self.descriptor_phi(*block, args, false, 8)?)
            }
            _ => return Ok(None),
        };
        let word = self.word_at_slot(slot);
        if let Some(key) = key {
            self.strides.insert(key, word);
        }
        Ok(Some(word))
    }

    /// Read the word once the shader has chosen a heap slot or record locator.
    fn word_at_slot(&mut self, slot: V) -> V {
        if super::super::shader::records() != 0 {
            return self.record_range(slot)[3];
        }
        let c = self.cur;
        // Inside the table whatever the index (lanes that do not run
        // compute one too): a root view has no bounds of its own.
        let last = self.s.m.i32(super::super::shader::SLOT_STRIDES_COUNT - 1);
        let i32t = self.s.t.i32;
        let slot = self
            .s
            .op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[slot, last]);
        self.s.m.tag(slot, Tag::Clamp);
        let two = self.s.m.i32(2);
        let byte = self.s.m.bin(c, Bin::Shl, slot, two);
        let h = self.s.root_srv_handle(super::super::shader::SLOT_STRIDES);
        let iu = self.s.m.undef(self.s.t.i32);
        let mask = self.s.m.i8(1);
        let align = self.s.m.i32(4);
        let r = self.s.op(
            c,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            139,
            &[h, byte, iu, mask, align],
        );
        let f = self.s.m.extract(c, r, 0);
        self.as_int(f)
    }

    /// The heap index of a descriptor that may differ between lanes,
    /// computed in the current block (or, chosen by control flow, at the
    /// join).
    pub(super) fn lane_heap_index(&mut self, src: &Source, sampler: bool) -> Result<V, Why> {
        match src {
            Source::Loaded { load, first } => self.heap_index(*load, *first, sampler),
            Source::Fetched { load, first } => self.fetched_index(*load, *first, sampler),
            Source::Lanes { mask, args } | Source::Select { scc: mask, args } => {
                let [a, b] = &args[..] else {
                    return Err("a descriptor chosen per lane");
                };
                let cond = if matches!(src, Source::Lanes { .. }) {
                    let &m = self
                        .x
                        .st
                        .masks
                        .get(mask)
                        .ok_or("a descriptor chosen per lane by an untracked mask")?;
                    self.boolean(m, self.cur)?
                } else {
                    match self.get(*mask)? {
                        Val::Bit(x) => x,
                        _ => return Err("SCC without a value"),
                    }
                };
                let set = self.lane_heap_index(a, sampler)?;
                let clear = self.lane_heap_index(b, sampler)?;
                Ok(self.s.m.select(self.cur, cond, set, clear))
            }
            Source::LanePhi { block, args } => {
                // Each predecessor computes its heap index at its end (what
                // it reads is there: the dwords are, on that edge); the join
                // picks the one of the edge the lane came by. An edge no
                // lane reading it takes gives index 0.
                let join =
                    self.block[*block].ok_or("a per-lane descriptor chosen by control flow")?;
                let mut incoming = Vec::new();
                for (&q, arg) in self.x.p.blocks[*block].preds.iter().zip(args) {
                    if self.block[q].is_none() {
                        continue;
                    }
                    let tail =
                        self.tail[q].ok_or("a per-lane descriptor joined from a later block")?;
                    let at = self.edges.get(&(q, *block)).copied().unwrap_or(tail);
                    let index = match arg {
                        Some(arg) => {
                            let here = std::mem::replace(&mut self.cur, at);
                            let index = self.lane_heap_index(arg, sampler);
                            self.cur = here;
                            index?
                        }
                        None => self.s.m.i32(0),
                    };
                    incoming.push((index, at));
                }
                let phi = self.s.m.phi(join, self.s.t.i32);
                self.s.m.set_phi(phi, incoming);
                Ok(phi)
            }
            _ => Err("a per-lane descriptor from neither a heap load nor a choice of them"),
        }
    }

    /// The heap index of the descriptor at dword `first` of what the global
    /// load at `load` reads, in each lane: its address (base plus offsets)
    /// over the descriptor size.
    fn fetched_index(&mut self, load: Site, first: u8, sampler: bool) -> Result<V, Why> {
        const WHY: Why = "a per-lane descriptor load";
        let a = *self
            .scalar
            .get(&load)
            .ok_or("an untracked descriptor load")?;
        let from_memory =
            a.param == crate::resource::MEMORY && a.offset == crate::resource::MEMORY_LOADED;
        match self.x.native.layout.get(a.param).map(|p| p.root) {
            Some(RootType::Table | RootType::ResourceHeap | RootType::SamplerHeap) => {}
            _ if from_memory => {}
            _ => return Err("a descriptor outside the heaps"),
        }
        let li: &Inst = &self.x.p.blocks[load.0].insts[load.1];
        let Fields::Flat {
            addr: Some(Operand::Vector { reg, .. }),
            saddr,
            offset,
            ..
        } = li.fields
        else {
            return Err(WHY);
        };
        let c = self.cur;
        // The low dword of the address: SGPR base plus VGPR offset, or the
        // VGPR pair's low half (heap addresses fit in 32 bits).
        let mut at = self.i32_of(li.read(Reg::V(reg)).ok_or(WHY)?)?;
        if let Some(Operand::Scalar { code, .. }) = saddr
            && code != NULL
        {
            let base = self.i32_of(li.read(Reg::S(code)).ok_or(WHY)?)?;
            at = self.s.m.bin(c, Bin::Add, base, at);
        }
        let k = self
            .s
            .m
            .i32((offset as i32 as u32).wrapping_add(4 * u32::from(first)));
        at = self.s.m.bin(c, Bin::Add, at, k);
        if super::super::shader::records() != 0 && !sampler {
            if from_memory {
                let space = self.s.m.i32(super::super::shader::RECORDS_SPACE);
                at = self.s.m.bin(c, Bin::Sub, at, space);
                if super::super::shader::records_copy() {
                    at = self.records_copied(at);
                }
            }
            let whole = self.s.m.i32(!31);
            return Ok(self.s.m.bin(c, Bin::And, at, whole));
        }
        if from_memory {
            at = self.less_heap_start(at, sampler);
        }
        let shift = self.s.m.i32(if sampler { 4 } else { 5 });
        Ok(self.s.m.bin(c, Bin::LShr, at, shift))
    }

    /// The heap index of the descriptor at dword `first` of what the scalar
    /// load at `load` reads, computed in the current block.
    pub(super) fn heap_index(&mut self, load: Site, first: u8, sampler: bool) -> Result<V, Why> {
        let a = *self
            .scalar
            .get(&load)
            .ok_or("an untracked descriptor load")?;
        // From memory: an address the code read from data, a console
        // address in the heap (`USER_VIEW_HEAP_START`).
        let from_memory =
            a.param == crate::resource::MEMORY && a.offset == crate::resource::MEMORY_LOADED;
        match self.x.native.layout.get(a.param).map(|p| p.root) {
            Some(RootType::Table | RootType::ResourceHeap | RootType::SamplerHeap) => {}
            _ if from_memory => {}
            r => {
                if crate::envs::var_os("VICTORY_WHY_OUTSIDE").is_some() {
                    eprintln!(
                        "OUTSIDE at {:?} {} {:?} root {:?} layout {:?}",
                        load,
                        self.x.p.blocks[load.0].insts[load.1].name(),
                        a,
                        r,
                        self.x
                            .native
                            .layout
                            .iter()
                            .map(|p| (p.root, p.slot, p.user_data, p.sgprs))
                            .collect::<Vec<_>>()
                    );
                }
                return Err("a descriptor outside the heaps");
            }
        }
        let li: &Inst = &self.x.p.blocks[load.0].insts[load.1];
        let Fields::Smem {
            base,
            offset,
            soffset,
            ..
        } = &li.fields
        else {
            return Err("a descriptor load");
        };
        let Operand::Scalar { code, .. } = *base else {
            return Err("a descriptor load");
        };
        let c = self.cur;
        let base = li.read(Reg::S(code)).ok_or("a descriptor load")?;
        let mut addr = self.i32_of(base)?;
        let k = self
            .s
            .m
            .i32((*offset as u32).wrapping_add(4 * u32::from(first)));
        addr = self.s.m.bin(c, Bin::Add, addr, k);
        if !matches!(soffset, Operand::Scalar { code: NULL, .. }) {
            let so = self.operand(li, soffset)?;
            addr = self.s.m.bin(c, Bin::Add, addr, so);
        }
        if super::super::shader::records() != 0 && !sampler {
            if from_memory {
                let space = self.s.m.i32(super::super::shader::RECORDS_SPACE);
                addr = self.s.m.bin(c, Bin::Sub, addr, space);
                if super::super::shader::records_copy() {
                    addr = self.records_copied(addr);
                }
            }
            let whole = self.s.m.i32(!31);
            return Ok(self.s.m.bin(c, Bin::And, addr, whole));
        }
        if from_memory {
            addr = self.less_heap_start(addr, sampler);
        }
        let shift = self.s.m.i32(if sampler { 4 } else { 5 });
        Ok(self.s.m.bin(c, Bin::LShr, addr, shift))
    }

    /// `addr` (a console address in a heap) less that heap's console start:
    /// its byte offset in the heap.
    fn less_heap_start(&mut self, addr: V, sampler: bool) -> V {
        use super::super::shader::{USER_SAMPLER_HEAP_START, USER_VIEW_HEAP_START};
        let kind = if sampler {
            USER_SAMPLER_HEAP_START
        } else {
            USER_VIEW_HEAP_START
        };
        let start = self.host_word(RootType::Other(kind), 0, 0);
        self.s.m.bin(self.cur, Bin::Sub, addr, start)
    }
}
