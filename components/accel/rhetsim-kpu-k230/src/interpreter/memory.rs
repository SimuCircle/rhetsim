//! L2 banks and bus memory access for the KPU interpreter.

use super::*;
use rhetsim_kpu_k230_model_api::isa::{self, Decoded};

impl<'a> Interpreter<'a> {
    /// Read `len` bytes from the KPU's internal L2 at a banked address.
    pub fn l2_read(&self, addr: u32, len: usize) -> Result<&[u8], Fault> {
        let bank = (addr >> 28) as usize;
        let offset = (addr & 0x0fff_ffff) as usize;
        let end = offset.checked_add(len).ok_or(Fault::L2OutOfRange {
            pc: self.pc,
            addr,
            len,
        })?;
        self.l2
            .get(bank)
            .and_then(|data| data.get(offset..end))
            .ok_or(Fault::L2OutOfRange {
                pc: self.pc,
                addr,
                len,
            })
    }

    /// Write bytes into the KPU internal (banked) memory.
    pub fn l2_write(&mut self, addr: u32, data: &[u8]) -> Result<(), Fault> {
        let bank = (addr >> 28) as usize;
        let offset = (addr & 0x0fff_ffff) as usize;
        let end = offset.checked_add(data.len()).ok_or(Fault::L2OutOfRange {
            pc: self.pc,
            addr,
            len: data.len(),
        })?;
        let slot = self
            .l2
            .get_mut(bank)
            .and_then(|bank| bank.get_mut(offset..end))
            .ok_or(Fault::L2OutOfRange {
                pc: self.pc,
                addr,
                len: data.len(),
            })?;
        slot.copy_from_slice(data);
        Ok(())
    }

    /// Transfer one tensor between DDR (through the bus) and the internal
    /// L2 banks using the `L2_LOAD_CONF`/`L2_STORE_CONF` stride and datatype
    /// rules.
    pub(super) fn l2_transfer(
        &mut self,
        l2_addr: u32,
        ddr_addr: u32,
        shape: Shape,
        cfg: L2Config,
        load: bool,
    ) -> Result<(), Fault> {
        if shape.n == 0 || shape.c == 0 || shape.h == 0 || shape.w == 0 {
            return Ok(());
        }
        let mnemonic = if load { "L2_LOAD" } else { "L2_STORE" };
        let pc = self.pc;
        let dim = || dimension_fault(pc, mnemonic);
        // The vendor C-model uses one-byte elements for i8 and two-byte
        // elements otherwise; f32->f16 loads read four-byte elements.
        let convert = cfg.l2_datatype == 1 && cfg.ddr_datatype == 2;
        let element = if cfg.l2_datatype == 0 { 1u64 } else { 2u64 };
        let src_element = if load && convert { 4 } else { element };
        let dst_element = if !load && convert { 4 } else { element };
        let row_bytes = u64::from(shape.w).checked_mul(element).ok_or_else(dim)?;
        let rows = u64::from(shape.n)
            .checked_mul(u64::from(shape.c))
            .and_then(|value| value.checked_mul(u64::from(shape.h)))
            .ok_or_else(dim)?;
        let scale = if convert { 2u64 } else { 1u64 };
        let total_bytes = rows
            .checked_mul(row_bytes)
            .and_then(|value| value.checked_mul(scale))
            .ok_or_else(dim)?;
        if total_bytes > MAX_TENSOR_BYTES || row_bytes > MAX_TENSOR_BYTES {
            return Err(dim());
        }
        let row_len = usize::try_from(row_bytes).map_err(|_| dim())?;
        let (src_n, src_c, src_h) = cfg.stride_s.checked_element_strides().ok_or_else(dim)?;
        let (dst_n, dst_c, dst_h) = cfg.stride_d.checked_element_strides().ok_or_else(dim)?;
        let stride_offset =
            |n: u64, c: u64, h: u64, sn: u64, sc: u64, sh: u64| -> Result<u64, Fault> {
                n.checked_mul(sn)
                    .and_then(|value| c.checked_mul(sc).and_then(|c_off| value.checked_add(c_off)))
                    .and_then(|value| h.checked_mul(sh).and_then(|h_off| value.checked_add(h_off)))
                    .ok_or_else(dim)
            };
        for n in 0..u64::from(shape.n) {
            for c in 0..u64::from(shape.c) {
                for h in 0..u64::from(shape.h) {
                    let src_off = stride_offset(n, c, h, src_n, src_c, src_h)?;
                    let dst_off = stride_offset(n, c, h, dst_n, dst_c, dst_h)?;
                    if load && convert {
                        let src = u64::from(ddr_addr)
                            .checked_add(src_off.checked_mul(4).ok_or_else(dim)?)
                            .ok_or_else(dim)?;
                        let read_len = usize::try_from(row_bytes.checked_mul(2).ok_or_else(dim)?)
                            .map_err(|_| dim())?;
                        let bytes = self.read_mem_u64(src, read_len)?;
                        let mut out = Vec::new();
                        out.try_reserve_exact(row_len).map_err(|_| dim())?;
                        out.resize(row_len, 0u8);
                        for i in 0..shape.w as usize {
                            let at = i.checked_mul(4).ok_or_else(dim)?;
                            let Some(chunk) = bytes.get(at..at + 4) else {
                                return Err(dim());
                            };
                            let value =
                                f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                            let out_at = i.checked_mul(2).ok_or_else(dim)?;
                            let Some(slot) = out.get_mut(out_at..out_at + 2) else {
                                return Err(dim());
                            };
                            slot.copy_from_slice(&f32_to_f16(value).to_le_bytes());
                        }
                        let dst = u64::from(l2_addr)
                            .checked_add(dst_off.checked_mul(2).ok_or_else(dim)?)
                            .ok_or_else(dim)?;
                        let dst = self.checked_addr(dst, out.len())?;
                        self.l2_write(dst, &out)?;
                    } else if !load && convert {
                        let src = u64::from(l2_addr)
                            .checked_add(src_off.checked_mul(2).ok_or_else(dim)?)
                            .ok_or_else(dim)?;
                        let src = self.checked_addr(src, row_len)?;
                        let bytes = self.l2_read(src, row_len)?.to_vec();
                        let out_len = row_len.checked_mul(2).ok_or_else(dim)?;
                        let mut out = Vec::new();
                        out.try_reserve_exact(out_len).map_err(|_| dim())?;
                        out.resize(out_len, 0u8);
                        for i in 0..shape.w as usize {
                            let at = i.checked_mul(2).ok_or_else(dim)?;
                            let Some(chunk) = bytes.get(at..at + 2) else {
                                return Err(dim());
                            };
                            let value = u16::from_le_bytes([chunk[0], chunk[1]]);
                            let out_at = i.checked_mul(4).ok_or_else(dim)?;
                            let Some(slot) = out.get_mut(out_at..out_at + 4) else {
                                return Err(dim());
                            };
                            slot.copy_from_slice(&f16_to_f32(value).to_le_bytes());
                        }
                        let dst = u64::from(ddr_addr)
                            .checked_add(dst_off.checked_mul(4).ok_or_else(dim)?)
                            .ok_or_else(dim)?;
                        let dst = self.checked_addr(dst, out.len())?;
                        self.write_mem(dst, &out)?;
                    } else if load {
                        let src = u64::from(ddr_addr)
                            .checked_add(src_off.checked_mul(src_element).ok_or_else(dim)?)
                            .ok_or_else(dim)?;
                        let bytes = self.read_mem_u64(src, row_len)?;
                        let dst = u64::from(l2_addr)
                            .checked_add(dst_off.checked_mul(dst_element).ok_or_else(dim)?)
                            .ok_or_else(dim)?;
                        let dst = self.checked_addr(dst, bytes.len())?;
                        self.l2_write(dst, &bytes)?;
                    } else {
                        let src = u64::from(l2_addr)
                            .checked_add(src_off.checked_mul(src_element).ok_or_else(dim)?)
                            .ok_or_else(dim)?;
                        let src = self.checked_addr(src, row_len)?;
                        let bytes = self.l2_read(src, row_len)?.to_vec();
                        let dst = u64::from(ddr_addr)
                            .checked_add(dst_off.checked_mul(dst_element).ok_or_else(dim)?)
                            .ok_or_else(dim)?;
                        let dst = self.checked_addr(dst, bytes.len())?;
                        self.write_mem(dst, &bytes)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Copy a weight block from DDR into L2 with the `L2_LOAD_W_CONF`
    /// layout transform. Only the uncompressed fp16/i8/fp32 paths are
    /// modeled for now.
    pub(super) fn l2_load_weights(
        &mut self,
        l2_addr: u32,
        ddr_addr: u32,
        valid_c_num: u32,
        cfg: L2LoadWConfig,
    ) -> Result<(), Fault> {
        const MNEMONIC: &str = "L2_LOAD_W";
        let pc = self.pc;
        let dim = || dimension_fault(pc, MNEMONIC);
        if cfg.enable_decompress || cfg.ddr_datatype == 3 || cfg.ddr_datatype == 4 {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: "L2_LOAD_W (compressed)",
            });
        }
        let element = match cfg.ddr_datatype {
            0 => 1u64,
            1 | 5 => 2,
            2 => 4,
            _ => {
                return Err(Fault::Unsupported {
                    pc: self.pc,
                    mnemonic: "L2_LOAD_W (datatype)",
                })
            }
        };
        let len = u64::from(cfg.len_decompressed);
        if len == 0 {
            return Ok(());
        }
        let read_bytes = len.checked_mul(element).ok_or_else(dim)?;
        if read_bytes > MAX_TENSOR_BYTES {
            return Err(dim());
        }
        let read_len = usize::try_from(read_bytes).map_err(|_| dim())?;
        let temp = self.read_mem_u64(u64::from(ddr_addr), read_len)?;
        let l2_element = if cfg.l2_datatype == 0 { 1u64 } else { 2 };
        if l2_element > MAX_TENSOR_BYTES {
            return Err(dim());
        }
        let convert = cfg.l2_datatype == 1 && cfg.ddr_datatype == 2;
        let group = u64::from(valid_c_num).checked_add(1).ok_or_else(dim)?;
        // The vendor transform writes each element at its 24-byte-row slot
        // and leaves the gaps in the destination untouched, so start from
        // whatever the L2 already holds.
        let last = len - 1;
        let last_index = (last / group)
            .checked_mul(24)
            .and_then(|value| value.checked_add(last % group))
            .ok_or_else(dim)?;
        let out_bytes = last_index
            .checked_add(1)
            .and_then(|value| value.checked_mul(l2_element))
            .ok_or_else(dim)?;
        if out_bytes > MAX_TENSOR_BYTES {
            return Err(dim());
        }
        let out_len = usize::try_from(out_bytes).map_err(|_| dim())?;
        let mut out = self.l2_read(l2_addr, out_len)?.to_vec();
        for i in 0..len {
            let index = (i / group)
                .checked_mul(24)
                .and_then(|value| value.checked_add(i % group))
                .ok_or_else(dim)?;
            let offset = usize::try_from(index.checked_mul(l2_element).ok_or_else(dim)?)
                .map_err(|_| dim())?;
            if convert {
                let at = usize::try_from(i.checked_mul(4).ok_or_else(dim)?).map_err(|_| dim())?;
                let Some(chunk) = temp.get(at..at + 4) else {
                    return Err(dim());
                };
                let value = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let Some(slot) = out.get_mut(offset..offset + 2) else {
                    return Err(dim());
                };
                slot.copy_from_slice(&f32_to_f16(value).to_le_bytes());
            } else if cfg.l2_datatype == 0 {
                let at = usize::try_from(i).map_err(|_| dim())?;
                let Some(&byte) = temp.get(at) else {
                    return Err(dim());
                };
                let Some(slot) = out.get_mut(offset) else {
                    return Err(dim());
                };
                *slot = byte;
            } else {
                let at = usize::try_from(i.checked_mul(2).ok_or_else(dim)?).map_err(|_| dim())?;
                let Some(chunk) = temp.get(at..at + 2) else {
                    return Err(dim());
                };
                let Some(slot) = out.get_mut(offset..offset + 2) else {
                    return Err(dim());
                };
                slot.copy_from_slice(chunk);
            }
        }
        self.l2_write(l2_addr, &out)
    }

    fn checked_addr(&self, addr: u64, len: usize) -> Result<u32, Fault> {
        let end = addr.checked_add(len as u64).ok_or(Fault::L2OutOfRange {
            pc: self.pc,
            addr: addr as u32,
            len,
        })?;
        if end > u64::from(u32::MAX) + 1 {
            return Err(Fault::L2OutOfRange {
                pc: self.pc,
                addr: addr as u32,
                len,
            });
        }
        Ok(addr as u32)
    }

    fn read_mem_u64(&self, addr: u64, len: usize) -> Result<Vec<u8>, Fault> {
        self.bus
            .read_bytes(addr, len, self.initiator, self.world)
            .map_err(|error| Fault::Memory { pc: self.pc, error })
    }

    pub(super) fn fetch(&self, pc: u32) -> Result<(Decoded, usize), Fault> {
        let half = self.read_u16(pc)?;
        let opcode = (half & 0x7f) as u8;
        let len = if isa::is_16bit(opcode) { 2 } else { 4 };
        let bytes = self.read_mem(pc, len)?;
        isa::decode(&bytes, 0).ok_or(Fault::UnknownInstruction { pc, opcode })
    }

    fn read_mem(&self, addr: u32, len: usize) -> Result<Vec<u8>, Fault> {
        self.bus
            .read_bytes(u64::from(addr), len, self.initiator, self.world)
            .map_err(|error| Fault::Memory { pc: self.pc, error })
    }

    fn read_u16(&self, addr: u32) -> Result<u16, Fault> {
        let bytes = self.read_mem(addr, 2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn write_mem(&self, addr: u32, data: &[u8]) -> Result<(), Fault> {
        self.bus
            .write_bytes(u64::from(addr), data, self.initiator, self.world)
            .map_err(|error| Fault::Memory { pc: self.pc, error })
    }
}
