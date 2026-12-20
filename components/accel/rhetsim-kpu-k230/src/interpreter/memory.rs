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
        // The vendor C-model uses one-byte elements for i8 and two-byte
        // elements otherwise; f32->f16 loads read four-byte elements.
        let convert = cfg.l2_datatype == 1 && cfg.ddr_datatype == 2;
        let element = if cfg.l2_datatype == 0 { 1u32 } else { 2u32 };
        let src_element = if load && convert { 4 } else { element };
        let dst_element = if !load && convert { 4 } else { element };
        let row_bytes = shape.w * element;
        // Packed stride fields are dimension counts, not element strides:
        // the C-model derives the row/channel/batch strides as cumulative
        // products (row = rh, channel = rc*rh, batch = rn*rc*rh).
        let (src_n, src_c, src_h) = cfg.stride_s.element_strides();
        let (dst_n, dst_c, dst_h) = cfg.stride_d.element_strides();
        for n in 0..u64::from(shape.n) {
            for c in 0..u64::from(shape.c) {
                for h in 0..u64::from(shape.h) {
                    let src_off = n * src_n + c * src_c + h * src_h;
                    let dst_off = n * dst_n + c * dst_c + h * dst_h;
                    if load && convert {
                        let src = u64::from(ddr_addr) + src_off * 4;
                        let bytes = self.read_mem_u64(src, row_bytes as usize * 2)?;
                        let mut out = vec![0u8; row_bytes as usize];
                        for i in 0..shape.w as usize {
                            let value = f32::from_le_bytes([
                                bytes[i * 4],
                                bytes[i * 4 + 1],
                                bytes[i * 4 + 2],
                                bytes[i * 4 + 3],
                            ]);
                            out[i * 2..i * 2 + 2].copy_from_slice(&f32_to_f16(value).to_le_bytes());
                        }
                        let dst = u64::from(l2_addr) + dst_off * 2;
                        let dst = self.checked_addr(dst, out.len())?;
                        self.l2_write(dst, &out)?;
                    } else if !load && convert {
                        let src = u64::from(l2_addr) + src_off * 2;
                        let src = self.checked_addr(src, row_bytes as usize)?;
                        let bytes = self.l2_read(src, row_bytes as usize)?.to_vec();
                        let mut out = vec![0u8; row_bytes as usize * 2];
                        for i in 0..shape.w as usize {
                            let value = u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
                            out[i * 4..i * 4 + 4].copy_from_slice(&f16_to_f32(value).to_le_bytes());
                        }
                        let dst = u64::from(ddr_addr) + dst_off * 4;
                        let dst = self.checked_addr(dst, out.len())?;
                        self.write_mem(dst, &out)?;
                    } else if load {
                        let src = u64::from(ddr_addr) + src_off * u64::from(src_element);
                        let bytes = self.read_mem_u64(src, row_bytes as usize)?;
                        let dst = u64::from(l2_addr) + dst_off * u64::from(dst_element);
                        let dst = self.checked_addr(dst, bytes.len())?;
                        self.l2_write(dst, &bytes)?;
                    } else {
                        let src = u64::from(l2_addr) + src_off * u64::from(src_element);
                        let src = self.checked_addr(src, row_bytes as usize)?;
                        let bytes = self.l2_read(src, row_bytes as usize)?.to_vec();
                        let dst = u64::from(ddr_addr) + dst_off * u64::from(dst_element);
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
        if cfg.enable_decompress || cfg.ddr_datatype == 3 || cfg.ddr_datatype == 4 {
            return Err(Fault::Unsupported {
                pc: self.pc,
                mnemonic: "L2_LOAD_W (compressed)",
            });
        }
        let element = match cfg.ddr_datatype {
            0 => 1u32,
            1 | 5 => 2,
            2 => 4,
            _ => {
                return Err(Fault::Unsupported {
                    pc: self.pc,
                    mnemonic: "L2_LOAD_W (datatype)",
                })
            }
        };
        let len = cfg.len_decompressed;
        if len == 0 {
            return Ok(());
        }
        let temp = self.read_mem_u64(u64::from(ddr_addr), (len * element) as usize)?;
        let l2_element = if cfg.l2_datatype == 0 { 1usize } else { 2 };
        let convert = cfg.l2_datatype == 1 && cfg.ddr_datatype == 2;
        let group = valid_c_num + 1;
        // The vendor transform writes each element at its 24-byte-row slot
        // and leaves the gaps in the destination untouched, so start from
        // whatever the L2 already holds.
        let last_index = (len - 1) / group * 24 + (len - 1) % group;
        let mut out = self
            .l2_read(l2_addr, (last_index as usize + 1) * l2_element)?
            .to_vec();
        for i in 0..len {
            let index = (i / group) * 24 + (i % group);
            let offset = index as usize * l2_element;
            if convert {
                let value = f32::from_le_bytes([
                    temp[i as usize * 4],
                    temp[i as usize * 4 + 1],
                    temp[i as usize * 4 + 2],
                    temp[i as usize * 4 + 3],
                ]);
                out[offset..offset + 2].copy_from_slice(&f32_to_f16(value).to_le_bytes());
            } else if cfg.l2_datatype == 0 {
                out[offset] = temp[i as usize];
            } else {
                let at = i as usize * 2;
                out[offset..offset + 2].copy_from_slice(&temp[at..at + 2]);
            }
        }
        self.l2_write(l2_addr, &out)
    }

    fn checked_addr(&self, addr: u64, len: usize) -> Result<u32, Fault> {
        let end = addr + len as u64;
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
