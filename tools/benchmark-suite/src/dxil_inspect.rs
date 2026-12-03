use std::collections::HashMap;

use anyhow::{Result, bail};
use victory_shader::Container;
use victory_shader::dxbc::FourCC;
use victory_shader::dxil::DxilProgram;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DxilMetrics {
    pub structural_valid: bool,
    pub dxil_bytes: usize,
    pub bitcode_bytes: usize,
    pub total_instructions: u64,
    pub basic_blocks: u64,
    pub handle_from_heap_total: u64,
    pub handle_from_heap_uniform: u64,
    pub handle_from_heap_nonuniform: u64,
    pub handle_from_binding_total: u64,
    pub raw_buffer_loads: u64,
    pub guest_raw_buffer_loads: u64,
    pub directory_loads: u64,
    pub cbuffer_loads: u64,
}

impl DxilMetrics {
    pub fn accumulate(&mut self, other: &Self) {
        self.structural_valid &= other.structural_valid;
        self.dxil_bytes += other.dxil_bytes;
        self.bitcode_bytes += other.bitcode_bytes;
        self.total_instructions += other.total_instructions;
        self.basic_blocks += other.basic_blocks;
        self.handle_from_heap_total += other.handle_from_heap_total;
        self.handle_from_heap_uniform += other.handle_from_heap_uniform;
        self.handle_from_heap_nonuniform += other.handle_from_heap_nonuniform;
        self.handle_from_binding_total += other.handle_from_binding_total;
        self.raw_buffer_loads += other.raw_buffer_loads;
        self.guest_raw_buffer_loads += other.guest_raw_buffer_loads;
        self.directory_loads += other.directory_loads;
        self.cbuffer_loads += other.cbuffer_loads;
    }
}

/// Parses a PC DXBC/DXIL container emitted by `victory_shader::emit::translate`
/// and extracts verified structural & instruction/handle/load metrics directly
/// from the LLVM 3.7 bitcode stream.
pub fn inspect_dxil(dxil: &[u8]) -> Result<DxilMetrics> {
    let container = Container::parse(dxil).map_err(|e| anyhow::anyhow!("DXBC parse failed: {e}"))?;
    let part = container
        .part(FourCC(*b"DXIL"))
        .ok_or_else(|| anyhow::anyhow!("DXIL part missing in container"))?;
    let prog = DxilProgram::parse(part.data)
        .map_err(|e| anyhow::anyhow!("DXIL program parse failed: {e}"))?;
    let bc = prog.bitcode;
    if bc.len() < 8 || &bc[0..4] != b"BC\xC0\xDE" {
        bail!("invalid LLVM bitcode magic");
    }

    let mut reader = BitcodeReader::new(&bc[4..]);
    let mut metrics = DxilMetrics {
        structural_valid: true,
        dxil_bytes: dxil.len(),
        bitcode_bytes: bc.len(),
        ..DxilMetrics::default()
    };

    let mut type_is_void: Vec<bool> = Vec::new();
    let mut func_ret_void: Vec<bool> = Vec::new();
    let mut globals_count: u32 = 0;
    let mut funcs_count: u32 = 0;
    let mut const_ints: HashMap<u32, i64> = HashMap::new();
    let mut const_count: u32 = 0;
    let mut symtab_names: HashMap<u32, String> = HashMap::new();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum HandleOrigin {
        Heap,
        Binding,
    }

    let mut handle_origins: HashMap<u32, HandleOrigin> = HashMap::new();

    const MODULE_BLOCK: u64 = 8;
    const CONSTANTS_BLOCK: u64 = 11;
    const FUNCTION_BLOCK: u64 = 12;
    const VALUE_SYMTAB_BLOCK: u64 = 14;
    const TYPE_BLOCK: u64 = 17;

    // Top-level stream: expect MODULE_BLOCK (8).
    let mut block_stack: Vec<BlockState> = vec![BlockState {
        id: 0,
        abbrev_width: 2,
        abbrevs: Vec::new(),
        function_inst_id: 0,
    }];

    while !reader.at_end() {
        let width = block_stack
            .last()
            .map(|b| b.abbrev_width)
            .unwrap_or(2);
        let code = reader.read(width)?;
        match code {
            0 => {
                // END_BLOCK
                reader.align_32();
                if block_stack.len() <= 1 {
                    bail!("unexpected END_BLOCK at top level");
                }
                let finished = block_stack.pop().expect("non-empty stack");
                let _ = finished;
            }
            1 => {
                // ENTER_SUBBLOCK
                let block_id = reader.read_vbr(8)?;
                let new_width = (reader.read_vbr(4)? as u32).max(2);
                reader.align_32();
                let _word_len = reader.read(32)?;
                let inst_base = globals_count + funcs_count + const_count;
                if block_id == MODULE_BLOCK {
                    metrics.structural_valid = true;
                }
                block_stack.push(BlockState {
                    id: block_id,
                    abbrev_width: new_width,
                    abbrevs: Vec::new(),
                    function_inst_id: inst_base,
                });
            }
            2 => {
                // DEFINE_ABBREV: skip/parse operands so abbreviations stay synchronized if present.
                let num_ops = reader.read_vbr(5)?;
                let mut ops = Vec::with_capacity(num_ops as usize);
                let mut i = 0;
                while i < num_ops {
                    let is_literal = reader.read(1)? == 1;
                    if is_literal {
                        let _lit = reader.read_vbr(8)?;
                        ops.push(AbbrevOp::Literal);
                    } else {
                        let enc = reader.read(3)?;
                        match enc {
                            1 | 2 => {
                                let w = reader.read_vbr(5)?;
                                ops.push(if enc == 1 {
                                    AbbrevOp::Fixed(w as u32)
                                } else {
                                    AbbrevOp::Vbr(w as u32)
                                });
                            }
                            3 => {
                                ops.push(AbbrevOp::Array);
                            }
                            4 => ops.push(AbbrevOp::Char6),
                            5 => ops.push(AbbrevOp::Blob),
                            _ => bail!("unsupported DEFINE_ABBREV encoding {enc}"),
                        }
                    }
                    i += 1;
                }
                if let Some(top) = block_stack.last_mut() {
                    top.abbrevs.push(ops);
                }
            }
            3 => {
                // UNABBREV_RECORD
                let rec_code = reader.read_vbr(6)?;
                let n = reader.read_vbr(6)? as usize;
                let mut ops = Vec::with_capacity(n);
                for _ in 0..n {
                    ops.push(reader.read_vbr(6)?);
                }
                let cur_id = block_stack.last().map(|b| b.id).unwrap_or(0);
                match cur_id {
                    MODULE_BLOCK => match rec_code {
                        7 => globals_count += 1, // GLOBALVAR
                        8 => {
                            // FUNCTION: [type, cc, isproto, ...]
                            funcs_count += 1;
                            let fty = ops.first().copied().unwrap_or(0) as usize;
                            let is_void = type_is_void.get(fty).copied().unwrap_or(false);
                            func_ret_void.push(is_void);
                        }
                        _ => {}
                    },
                    TYPE_BLOCK => match rec_code {
                        1 => {
                            // NUMENTRY
                            let cap = ops.first().copied().unwrap_or(0) as usize;
                            type_is_void.reserve(cap);
                        }
                        2 => type_is_void.push(true), // VOID
                        3 | 4 | 7 | 8 | 10 | 11 | 12 | 13 => type_is_void.push(false),
                        19 => {
                            // STRUCT_NAME (does not allocate a type slot)
                        }
                        18 | 20 => type_is_void.push(false), // STRUCT_ANON / STRUCT_NAMED
                        21 => {
                            // FUNCTION: [isvararg, ret_ty, param_tys...]
                            let ret_ty = ops.get(1).copied().unwrap_or(0) as usize;
                            let is_void = type_is_void.get(ret_ty).copied().unwrap_or(false);
                            type_is_void.push(is_void);
                        }
                        _ => {}
                    },
                    CONSTANTS_BLOCK => match rec_code {
                        1 => {} // SETTYPE
                        3 | 6 | 7 | 8 | 9 | 10 => {
                            const_count += 1;
                        }
                        4 => {
                            // INTEGER [signed_vbr]
                            let val_id = globals_count + funcs_count + const_count;
                            if let Some(&raw) = ops.first() {
                                let signed_val = decode_signed_vbr(raw);
                                const_ints.insert(val_id, signed_val);
                            }
                            const_count += 1;
                        }
                        _ => {}
                    },
                    VALUE_SYMTAB_BLOCK => {
                        if rec_code == 1 && ops.len() >= 2 {
                            let val_id = ops[0] as u32;
                            let mut bytes = Vec::with_capacity(ops.len() - 1);
                            for &c in &ops[1..] {
                                bytes.push(c as u8);
                            }
                            if let Ok(name) = String::from_utf8(bytes) {
                                symtab_names.insert(val_id, name);
                            }
                        }
                    }
                    FUNCTION_BLOCK => {
                        let inst_id = block_stack.last().map(|b| b.function_inst_id).unwrap_or(0);
                        match rec_code {
                            1 => {
                                // DECLAREBLOCKS
                                metrics.basic_blocks += ops.first().copied().unwrap_or(0);
                            }
                            10 | 11 => {
                                // RET / BR terminators (counted as instructions, void)
                                metrics.total_instructions += 1;
                            }
                            2 | 3 | 16 | 20 | 26 | 28 | 29 | 38 | 43 | 46 => {
                                // Non-void value-producing instructions
                                metrics.total_instructions += 1;
                                if let Some(top) = block_stack.last_mut() {
                                    top.function_inst_id += 1;
                                }
                            }
                            44 => {
                                // STORE (void)
                                metrics.total_instructions += 1;
                            }
                            34 => {
                                // CALL: [attr, flags, func_ty, rel_callee, rel_args...]
                                metrics.total_instructions += 1;
                                let fty = ops.get(2).copied().unwrap_or(0) as usize;
                                let is_void = type_is_void.get(fty).copied().unwrap_or(false);
                                if ops.len() >= 4 {
                                    let callee_id = inst_id.saturating_sub(ops[3] as u32);
                                    if let Some(name) = symtab_names.get(&callee_id) {
                                        let resolve = |rel: u64| inst_id.saturating_sub(rel as u32);
                                        if name == "dx.op.createHandleFromHeap" {
                                            metrics.handle_from_heap_total += 1;
                                            // args after opcode(ops[4]): index(ops[5]), sampler(ops[6]), nonuniform(ops[7])
                                            let non_unif = ops
                                                .get(7)
                                                .and_then(|&r| const_ints.get(&resolve(r)).copied())
                                                .unwrap_or(1);
                                            if non_unif == 0 {
                                                metrics.handle_from_heap_uniform += 1;
                                            } else {
                                                metrics.handle_from_heap_nonuniform += 1;
                                            }
                                            if !is_void {
                                                handle_origins.insert(inst_id, HandleOrigin::Heap);
                                            }
                                        } else if name == "dx.op.createHandleFromBinding" {
                                            metrics.handle_from_binding_total += 1;
                                            if !is_void {
                                                handle_origins
                                                    .insert(inst_id, HandleOrigin::Binding);
                                            }
                                        } else if name == "dx.op.annotateHandle" {
                                            if let Some(&rel_h) = ops.get(5) {
                                                let src = resolve(rel_h);
                                                if let Some(&orig) = handle_origins.get(&src)
                                                    && !is_void
                                                {
                                                    handle_origins.insert(inst_id, orig);
                                                }
                                            }
                                        } else if name.starts_with("dx.op.rawBufferLoad") {
                                            metrics.raw_buffer_loads += 1;
                                            if let Some(&rel_h) = ops.get(5) {
                                                match handle_origins.get(&resolve(rel_h)) {
                                                    Some(HandleOrigin::Binding) => {
                                                        metrics.directory_loads += 1;
                                                    }
                                                    Some(HandleOrigin::Heap) => {
                                                        metrics.guest_raw_buffer_loads += 1;
                                                    }
                                                    None => {}
                                                }
                                            }
                                        } else if name.starts_with("dx.op.cbufferLoadLegacy") {
                                            metrics.cbuffer_loads += 1;
                                        }
                                    }
                                }
                                if !is_void && let Some(top) = block_stack.last_mut() {
                                    top.function_inst_id += 1;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            abbrev_id => {
                // Abbreviated record (id >= 4). Decode according to current block's DEFINE_ABBREV table.
                let idx = (abbrev_id as usize).checked_sub(4);
                let ops_def = idx.and_then(|i| block_stack.last().and_then(|b| b.abbrevs.get(i).cloned()));
                let Some(def) = ops_def else {
                    bail!("unknown abbreviation id {abbrev_id}");
                };
                reader.skip_abbrev(&def)?;
            }
        }
    }

    if metrics.total_instructions == 0 || metrics.basic_blocks == 0 {
        metrics.structural_valid = false;
    }

    Ok(metrics)
}

#[derive(Clone)]
enum AbbrevOp {
    Literal,
    Fixed(u32),
    Vbr(u32),
    Array,
    Char6,
    Blob,
}

struct BlockState {
    id: u64,
    abbrev_width: u32,
    abbrevs: Vec<Vec<AbbrevOp>>,
    function_inst_id: u32,
}

fn decode_signed_vbr(v: u64) -> i64 {
    if v & 1 == 0 {
        (v >> 1) as i64
    } else {
        -((v >> 1) as i64)
    }
}

struct BitcodeReader<'a> {
    bytes: &'a [u8],
    byte_pos: usize,
    cur: u64,
    bits: u32,
}

impl<'a> BitcodeReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            byte_pos: 0,
            cur: 0,
            bits: 0,
        }
    }

    fn at_end(&self) -> bool {
        self.bits == 0 && self.byte_pos >= self.bytes.len()
    }

    fn ensure(&mut self, needed: u32) -> Result<()> {
        while self.bits < needed {
            if self.byte_pos + 4 <= self.bytes.len() {
                let word = u32::from_le_bytes(
                    self.bytes[self.byte_pos..self.byte_pos + 4]
                        .try_into()
                        .unwrap(),
                );
                self.byte_pos += 4;
                self.cur |= u64::from(word) << self.bits;
                self.bits += 32;
            } else if self.byte_pos < self.bytes.len() {
                let b = self.bytes[self.byte_pos];
                self.byte_pos += 1;
                self.cur |= u64::from(b) << self.bits;
                self.bits += 8;
            } else {
                bail!("unexpected EOF reading bitcode stream");
            }
        }
        Ok(())
    }

    fn read(&mut self, width: u32) -> Result<u64> {
        if width == 0 {
            return Ok(0);
        }
        if width > 32 {
            let lo = self.read(32)?;
            let hi = self.read(width - 32)?;
            return Ok(lo | (hi << 32));
        }
        self.ensure(width)?;
        let mask = if width == 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        let val = self.cur & mask;
        self.cur >>= width;
        self.bits -= width;
        Ok(val)
    }

    fn read_vbr(&mut self, width: u32) -> Result<u64> {
        let mut res = 0u64;
        let mut shift = 0u32;
        let hi = 1u64 << (width - 1);
        loop {
            let chunk = self.read(width)?;
            res |= (chunk & (hi - 1)) << shift;
            if (chunk & hi) == 0 {
                return Ok(res);
            }
            shift += width - 1;
            if shift >= 64 {
                bail!("VBR overflow in bitcode");
            }
        }
    }

    fn align_32(&mut self) {
        let rem = self.bits % 32;
        if rem != 0 {
            self.cur >>= rem;
            self.bits -= rem;
        }
    }

    fn skip_abbrev(&mut self, ops: &[AbbrevOp]) -> Result<()> {
        let mut i = 0;
        while i < ops.len() {
            match &ops[i] {
                AbbrevOp::Literal => {}
                AbbrevOp::Fixed(w) => {
                    let _ = self.read(*w)?;
                }
                AbbrevOp::Vbr(w) => {
                    let _ = self.read_vbr(*w)?;
                }
                AbbrevOp::Char6 => {
                    let _ = self.read(6)?;
                }
                AbbrevOp::Array => {
                    let len = self.read_vbr(6)?;
                    if let Some(elem) = ops.get(i + 1) {
                        for _ in 0..len {
                            match elem {
                                AbbrevOp::Fixed(w) => {
                                    let _ = self.read(*w)?;
                                }
                                AbbrevOp::Vbr(w) => {
                                    let _ = self.read_vbr(*w)?;
                                }
                                AbbrevOp::Char6 => {
                                    let _ = self.read(6)?;
                                }
                                _ => {}
                            }
                        }
                        i += 1;
                    }
                }
                AbbrevOp::Blob => {
                    let len = self.read_vbr(6)? as usize;
                    self.align_32();
                    let padded = len.next_multiple_of(4);
                    for _ in 0..padded {
                        let _ = self.read(8)?;
                    }
                }
            }
            i += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::synthetic_shader_corpus;

    #[test]
    fn inspects_real_translated_dxil_instructions_handles_and_loads() {
        let corpus = synthetic_shader_corpus();
        for (name, bytes) in &corpus.items {
            let shader = victory_shader::emit::translate(bytes)
                .unwrap_or_else(|e| panic!("translate {name} failed: {e}"));
            let m = inspect_dxil(&shader.dxil)
                .unwrap_or_else(|e| panic!("inspect {name} failed: {e}"));
            assert!(m.structural_valid, "{name} should be structurally valid");
            assert!(m.total_instructions > 0, "{name} must have instructions");
            assert!(m.basic_blocks > 0, "{name} must have basic blocks");
        }
    }
}
