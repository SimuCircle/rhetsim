//! Vector load/store encoding checks and execution.

use super::*;

/// Decoded vector load/store encoding fields checked before execution.
#[derive(Clone, Copy)]
pub(crate) struct VectorLsEncoding {
    pub(crate) funct3: u8,
    pub(crate) mop: u32,
    pub(crate) sumop: u32,
    pub(crate) vm: u32,
    pub(crate) nf: u32,
    pub(crate) mew: u32,
    pub(crate) store: bool,
    pub(crate) vd: u8,
}

impl ArchState {
    /// Vector memory access: load into or store from element `idx` of the
    /// register group based at `vreg`, using `width` bytes.
    pub(crate) fn vector_mem_access(
        &mut self,
        mem: &mut dyn MemoryOps,
        va: u64,
        width: u64,
        vreg: u8,
        idx: u64,
        store: bool,
    ) -> Result<(), mmu::PageFault> {
        if store {
            let val = self.vreg_read_elem(vreg, idx, width);
            mem.store(self, va, width as usize, val)
        } else {
            let val = mem.load(self, va, width as usize)?;
            self.vreg_write_elem(vreg, idx, width, val);
            Ok(())
        }
    }
    /// True when the vector load/store encoding is implemented.
    ///
    /// Called before any lane work so `vl == 0` and fully masked vectors
    /// cannot silently execute an unsupported form. Reserved fields and
    /// unknown unit-stride `sumop` values are rejected here and must trap.
    /// Indexed forms (mop 1/3) now include segments; their encoded width is
    /// the index EEW, not the data width (see `vector_load_store`).
    pub(crate) fn ls_encoding_supported(enc: VectorLsEncoding) -> bool {
        let VectorLsEncoding {
            funct3,
            mop,
            sumop,
            vm,
            nf,
            mew,
            store,
            vd,
        } = enc;
        if mew != 0 || !matches!(funct3, 0 | 5 | 6 | 7) {
            return false;
        }
        // Spike's VI_CHECK_LOAD require_vm: a masked load must not write v0.
        if !store && vm == 0 && vd == 0 {
            return false;
        }
        match mop {
            0 => match sumop {
                0x00 => true,
                // Fault-only-first is a load form; stores have no equivalent.
                0x10 => !store,
                // Whole-register moves transfer one or more whole registers
                // and ignore LMUL; mask moves (vlm/vsm) are e8-only.
                0x08 => vm == 1 && matches!(nf, 0 | 1 | 3 | 7),
                0x0B => funct3 == 0 && vm == 1 && nf == 0,
                _ => false,
            },
            // Strided forms; nf > 0 is a strided segment.
            2 => true,
            // Indexed (unordered/ordered) forms, optionally segmented.
            1 | 3 => true,
            _ => false,
        }
    }
    /// Execute a vector load/store instruction.
    ///
    /// The encoded width has different meanings by form:
    /// * unit-stride/strided (mop 0/2): the data EEW, so the data group has
    ///   EMUL = (EEW/SEW) * LMUL;
    /// * indexed (mop 1/3): the index EEW; the data EEW is the vtype SEW, so
    ///   the index group has EMUL = (EEW/SEW) * LMUL and the data group has
    ///   EMUL = LMUL.
    ///
    /// Segment field f starts at register `vd + f * max(1, EMUL)`; a
    /// fractional LMUL still consumes one whole register per field. Operand
    /// groups are range/alignment checked before the first element so
    /// `vl == 0` cannot hide a reserved form.
    pub(crate) fn vector_load_store(
        &mut self,
        mem: &mut dyn MemoryOps,
        raw: u32,
        funct3: u8,
        vd: u8,
        rs1: u8,
        store: bool,
    ) -> bool {
        let mew = (raw >> 28) & 1;
        let mop = (raw >> 26) & 3;
        let vm = (raw >> 25) & 1;
        let sumop = (raw >> 20) & 0x1F;
        let nf = (raw >> 29) & 7;
        if !Self::ls_encoding_supported(VectorLsEncoding {
            funct3,
            mop,
            sumop,
            vm,
            nf,
            mew,
            store,
            vd,
        }) {
            self.illegal_insn();
            return false;
        }
        let eew = match funct3 {
            0 => 1u64,
            5 => 2,
            6 => 4,
            7 => 8,
            _ => {
                self.illegal_insn();
                return false;
            }
        };
        let (vsew, lmul_num, lmul_den, _) = match self.vector_config() {
            Some(cfg) => cfg,
            None => {
                self.illegal_insn();
                return false;
            }
        };
        let indexed = matches!(mop, 1 | 3);
        let data_width = if indexed { vsew } else { eew };
        let data_emul = Emul::new(data_width, vsew, lmul_num, lmul_den);
        let lmul_emul = Emul::new(vsew, vsew, lmul_num, lmul_den);
        let fields = u64::from(nf) + 1;
        let base = self.regs[rs1 as usize];

        if mop == 0 && (sumop == 0x08 || sumop == 0x0B) {
            // Whole-register moves transfer NREG whole registers and ignore
            // LMUL/SEW; mask moves (vlm/vsm) move one register. Both require
            // an unmasked encoding (checked by the gate).
            if sumop == 0x0B {
                // Known divergence: Spike transfers ceil(vl/8) bytes for a
                // mask move; this model keeps the whole 16-byte register.
                let bytes = Self::VREG_BYTES as usize;
                let start = self.csr.vstart.min(bytes as u64) as usize;
                for i in start..bytes {
                    let reg = ((vd as u64 + (i as u64 / Self::VREG_BYTES)) % 32) as u8;
                    let byte = (i as u64 % Self::VREG_BYTES) as usize;
                    let va = base.wrapping_add(i as u64);
                    let result = if store {
                        let val = self.vreg_read_byte(reg, byte);
                        mem.translate(self, va, mmu::AccessType::Store, 1)
                            .and_then(|pa| {
                                mem.phys_write_checked(self, pa, 1, val as u64)
                                    .map_err(|_| {
                                        mmu::PageFault::access_fault(mmu::AccessType::Store, va)
                                    })
                            })
                    } else {
                        mem.translate(self, va, mmu::AccessType::Load, 1)
                            .and_then(|pa| {
                                let val = mem.phys_read_checked(self, pa, 1).map_err(|_| {
                                    mmu::PageFault::access_fault(mmu::AccessType::Load, va)
                                })?;
                                self.vreg_write_byte(reg, byte, val as u8);
                                Ok(())
                            })
                    };
                    if let Err(fault) = result {
                        self.csr.vstart = i as u64;
                        let _ = self.take_trap(fault.cause, fault.tval);
                        return false;
                    }
                }
                self.csr.vstart = 0;
            } else {
                let registers = fields;
                if !reg_group_aligned(vd, registers) || u64::from(vd) + registers > 32 {
                    self.illegal_insn();
                    return false;
                }
                let elem_bytes = Self::VREG_BYTES * registers;
                let elems = elem_bytes / eew;
                let start = self.csr.vstart.min(elems);
                for e in start..elems {
                    let byte_off = e * eew;
                    let va = base.wrapping_add(byte_off);
                    let result = if store {
                        let val = self.vreg_read_elem_at(vd, byte_off, eew);
                        mem.translate(self, va, mmu::AccessType::Store, eew)
                            .and_then(|pa| {
                                mem.phys_write_checked(self, pa, eew as usize, val)
                                    .map_err(|_| {
                                        mmu::PageFault::access_fault(mmu::AccessType::Store, va)
                                    })
                            })
                    } else {
                        mem.translate(self, va, mmu::AccessType::Load, eew)
                            .and_then(|pa| {
                                let val = mem.phys_read_checked(self, pa, eew as usize).map_err(
                                    |_| mmu::PageFault::access_fault(mmu::AccessType::Load, va),
                                )?;
                                self.vreg_write_elem_at(vd, byte_off, eew, val);
                                Ok(())
                            })
                    };
                    if let Err(fault) = result {
                        self.csr.vstart = e;
                        let _ = self.take_trap(fault.cause, fault.tval);
                        return false;
                    }
                }
                self.csr.vstart = 0;
            }
        } else if mop == 0 && (sumop == 0x00 || (sumop == 0x10 && !store)) {
            // Unit-stride, optionally a segment load/store (`vlseg*`/`vsseg*`)
            // and optionally fault-only-first (`vle*ff.v`).
            if !data_emul.legal() || !data_emul.aligned(vd) {
                self.illegal_insn();
                return false;
            }
            let step = data_emul.regs();
            let span = fields * step;
            if span > 8 || u64::from(vd) + span > 32 {
                self.illegal_insn();
                return false;
            }
            let ff = sumop == 0x10;
            let group = eew * fields;
            let vl = self.csr.vl;
            let start = self.csr.vstart.min(vl);
            let mut loaded = vl;
            'segments: for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                for f in 0..fields {
                    let va = base.wrapping_add(i.wrapping_mul(group).wrapping_add(f * eew));
                    let reg = vd + (f * step) as u8;
                    let result = self.vector_mem_access(mem, va, eew, reg, i, store);
                    if let Err(fault) = result {
                        if ff {
                            if i == 0 {
                                // A fault on the first element is a real
                                // exception; later faults only reduce vl.
                                self.csr.vstart = 0;
                                let _ = self.take_trap(fault.cause, fault.tval);
                                return false;
                            }
                            loaded = i;
                            break 'segments;
                        }
                        self.csr.vstart = i;
                        let _ = self.take_trap(fault.cause, fault.tval);
                        return false;
                    }
                }
            }
            if ff {
                self.csr.vl = loaded;
            }
            self.csr.vstart = 0;
        } else if mop == 2 {
            // Strided (optionally segmented): address = base + i * stride
            // + f * EEW; field f lives at vd + f * max(1, EMUL).
            if !data_emul.legal() || !data_emul.aligned(vd) {
                self.illegal_insn();
                return false;
            }
            let step = data_emul.regs();
            let span = fields * step;
            if span > 8 || u64::from(vd) + span > 32 {
                self.illegal_insn();
                return false;
            }
            let stride = self.regs[sumop as usize];
            let vl = self.csr.vl;
            let start = self.csr.vstart.min(vl);
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                for f in 0..fields {
                    let reg = vd + (f * step) as u8;
                    let va = base
                        .wrapping_add(i.wrapping_mul(stride))
                        .wrapping_add(f * eew);
                    let result = self.vector_mem_access(mem, va, eew, reg, i, store);
                    if let Err(fault) = result {
                        self.csr.vstart = i;
                        let _ = self.take_trap(fault.cause, fault.tval);
                        return false;
                    }
                }
            }
            self.csr.vstart = 0;
        } else {
            // Indexed (unordered or ordered), optionally segmented. The
            // encoded width is the index EEW; the data uses the vtype SEW.
            let index_emul = Emul::new(eew, vsew, lmul_num, lmul_den);
            if !index_emul.legal() || !index_emul.aligned(sumop as u8) || !lmul_emul.aligned(vd) {
                self.illegal_insn();
                return false;
            }
            let step = lmul_emul.regs();
            let span = fields * step;
            if span > 8 || u64::from(vd) + span > 32 {
                self.illegal_insn();
                return false;
            }
            if !store {
                // Spike's VI_CHECK_LD_INDEX overlap rules; a multi-field
                // segment may never overlap the index group.
                let a = lmul_emul.regs();
                let b = index_emul.regs();
                let index_reg = u64::from(sumop as u8);
                for f in 0..fields {
                    let seg_vd = u64::from(vd) + f * step;
                    if eew > vsew {
                        if seg_vd != index_reg && groups_overlap(seg_vd, a, index_reg, b) {
                            self.illegal_insn();
                            return false;
                        }
                    } else if eew < vsew {
                        let hit = if index_emul.num < index_emul.den {
                            groups_overlap(seg_vd, a, index_reg, b)
                        } else {
                            groups_overlap_widen(seg_vd, a, index_reg, b)
                        };
                        if hit {
                            self.illegal_insn();
                            return false;
                        }
                    }
                    if fields >= 2 && groups_overlap(seg_vd, a, index_reg, b) {
                        self.illegal_insn();
                        return false;
                    }
                }
            }
            let index_reg = sumop as u8;
            let vl = self.csr.vl;
            let start = self.csr.vstart.min(vl);
            for i in start..vl {
                if vm == 0 && !self.vmask_bit(i) {
                    continue;
                }
                let index = self.vreg_read_elem(index_reg, i, eew);
                for f in 0..fields {
                    let va = base.wrapping_add(index).wrapping_add(f * data_width);
                    let reg = vd + (f * step) as u8;
                    let result = self.vector_mem_access(mem, va, data_width, reg, i, store);
                    if let Err(fault) = result {
                        self.csr.vstart = i;
                        let _ = self.take_trap(fault.cause, fault.tval);
                        return false;
                    }
                }
            }
            self.csr.vstart = 0;
        }
        self.mark_vector_dirty();
        self.pc = self.pc.wrapping_add(self.insn_size);
        true
    }
}
