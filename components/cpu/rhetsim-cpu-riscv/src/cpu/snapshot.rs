//! Versioned Unit snapshot serialization for the RISC-V CPU.

use crate::cpu::state::RiscvCpu;
use crate::isa::csr::CsrFile;
use crate::isa::profile::RiscvCpuType;
use rhetsim_kit::error::{RhetError, RhetResult};

/// Format version stored in `UnitSnapshot::version`.
pub const RISCV_SNAPSHOT_VERSION: u32 = 3;

pub(crate) const SNAPSHOT_MAGIC: &[u8; 8] = b"RV64SNP\0";

fn snapshot_cpu_type_tag(cpu_type: RiscvCpuType) -> u8 {
    match cpu_type {
        RiscvCpuType::Virt => 1,
        RiscvCpuType::U74 => 2,
        RiscvCpuType::C908 => 3,
        RiscvCpuType::C908V => 4,
        RiscvCpuType::RhetSimRv64Ima => 7,
    }
}

fn snapshot_size() -> usize {
    SNAPSHOT_MAGIC.len()
        + 1 // cpu type tag
        + 32 * 8 // integer registers
        + 32 * 8 // floating-point registers
        + 32 * 2 * 8 // vector registers
        + 8 // pc
        + 1 // halted
        + 1 // privilege mode
        + 8 * 3 // insn_size, insn_count, idle_time
        + 1 // reservation present
        + 8 // reservation address
        + 1 // reservation size
        + 8 // reservation value
        + 1 // wfi
        + 1 // wfi_pulse
        + 1 // suppress_instret
        + 4 // cur_raw
        + 4 * 8 // vstart, vl, vtype, vcsr
        + CsrFile::state_size()
}

struct SnapshotReader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> SnapshotReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    fn bytes(&mut self, len: usize) -> RhetResult<&'a [u8]> {
        let end = self
            .offset
            .checked_add(len)
            .filter(|end| *end <= self.data.len())
            .ok_or_else(|| RhetError::SnapshotError("truncated RISC-V snapshot".into()))?;
        let bytes = &self.data[self.offset..end];
        self.offset = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> RhetResult<u8> {
        Ok(self.bytes(1)?[0])
    }

    fn u32(&mut self) -> RhetResult<u32> {
        let mut buf = [0u8; 4];
        buf.copy_from_slice(self.bytes(4)?);
        Ok(u32::from_le_bytes(buf))
    }

    fn u64(&mut self) -> RhetResult<u64> {
        let mut buf = [0u8; 8];
        buf.copy_from_slice(self.bytes(8)?);
        Ok(u64::from_le_bytes(buf))
    }
}

impl RiscvCpu {
    pub(crate) fn save_snapshot_data(&self) -> Vec<u8> {
        let mut data = Vec::with_capacity(snapshot_size());
        data.extend_from_slice(SNAPSHOT_MAGIC);
        data.push(snapshot_cpu_type_tag(self.arch.cpu_type));
        for value in &self.arch.regs {
            data.extend_from_slice(&value.to_le_bytes());
        }
        for value in &self.arch.fregs {
            data.extend_from_slice(&value.to_le_bytes());
        }
        for reg in &self.arch.vregs {
            for value in reg {
                data.extend_from_slice(&value.to_le_bytes());
            }
        }
        data.extend_from_slice(&self.arch.pc.to_le_bytes());
        data.push(self.arch.halted as u8);
        data.push(self.arch.priv_mode);
        data.extend_from_slice(&self.arch.insn_size.to_le_bytes());
        data.extend_from_slice(&self.arch.insn_count.to_le_bytes());
        data.extend_from_slice(&self.arch.idle_time.to_le_bytes());
        match self.arch.reservation {
            Some(reservation) => {
                data.push(1);
                data.extend_from_slice(&reservation.pa.to_le_bytes());
                data.push(reservation.size);
                data.extend_from_slice(&reservation.value.to_le_bytes());
            }
            None => {
                data.push(0);
                data.extend_from_slice(&0u64.to_le_bytes());
                data.push(0);
                data.extend_from_slice(&0u64.to_le_bytes());
            }
        }
        data.push(self.arch.wfi as u8);
        data.push(self.arch.wfi_pulse as u8);
        data.push(self.arch.suppress_instret as u8);
        data.extend_from_slice(&self.arch.cur_raw.to_le_bytes());
        for value in [
            self.arch.csr.vstart,
            self.arch.csr.vl,
            self.arch.csr.vtype,
            self.arch.csr.vcsr,
        ] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        data.extend_from_slice(&self.arch.csr.save());
        debug_assert_eq!(data.len(), snapshot_size());
        data
    }

    pub(crate) fn load_snapshot_data(&mut self, data: &[u8]) -> RhetResult<()> {
        if data.len() != snapshot_size() {
            return Err(RhetError::SnapshotError(format!(
                "RISC-V snapshot size {} does not match expected {}",
                data.len(),
                snapshot_size()
            )));
        }
        let mut reader = SnapshotReader::new(data);
        if reader.bytes(SNAPSHOT_MAGIC.len())? != SNAPSHOT_MAGIC.as_slice() {
            return Err(RhetError::SnapshotError(
                "RISC-V snapshot magic mismatch".into(),
            ));
        }
        let cpu_type_tag = reader.u8()?;
        if cpu_type_tag != snapshot_cpu_type_tag(self.arch.cpu_type) {
            return Err(RhetError::SnapshotError(
                "RISC-V snapshot CPU profile mismatch".into(),
            ));
        }

        let mut regs = [0u64; 32];
        for value in &mut regs {
            *value = reader.u64()?;
        }
        let mut fregs = [0u64; 32];
        for value in &mut fregs {
            *value = reader.u64()?;
        }
        let mut vregs = [[0u64; 2]; 32];
        for reg in &mut vregs {
            for value in reg {
                *value = reader.u64()?;
            }
        }
        let pc = reader.u64()?;
        let halted = reader.u8()? != 0;
        let priv_mode = reader.u8()?;
        if !matches!(priv_mode, 0 | 1 | 3) {
            return Err(RhetError::SnapshotError(format!(
                "RISC-V snapshot has invalid privilege mode {priv_mode}"
            )));
        }
        let insn_size = reader.u64()?;
        let insn_count = reader.u64()?;
        let idle_time = reader.u64()?;
        let reservation_present = reader.u8()?;
        let reservation_pa = reader.u64()?;
        let reservation_size = reader.u8()?;
        let reservation_value = reader.u64()?;
        let reservation = match reservation_present {
            0 => None,
            1 if matches!(reservation_size, 4 | 8) => Some(crate::isa::arch::Reservation {
                pa: reservation_pa,
                size: reservation_size,
                value: reservation_value,
            }),
            1 => {
                return Err(RhetError::SnapshotError(format!(
                    "RISC-V snapshot has invalid reservation size {reservation_size}"
                )));
            }
            other => {
                return Err(RhetError::SnapshotError(format!(
                    "RISC-V snapshot has invalid reservation flag {other}"
                )));
            }
        };
        let wfi = reader.u8()? != 0;
        let wfi_pulse = reader.u8()? != 0;
        let suppress_instret = reader.u8()? != 0;
        let cur_raw = reader.u32()?;
        let vstart = reader.u64()?;
        let vl = reader.u64()?;
        let vtype = reader.u64()?;
        let vcsr = reader.u64()?;
        let csr_data = reader.bytes(CsrFile::state_size())?;

        self.arch.regs = regs;
        self.arch.regs[0] = 0;
        self.arch.fregs = fregs;
        self.arch.vregs = vregs;
        self.arch.pc = pc;
        self.arch.halted = halted;
        self.arch.priv_mode = priv_mode;
        self.arch.insn_size = insn_size;
        self.arch.insn_count = insn_count;
        self.arch.idle_time = idle_time;
        self.arch.reservation = reservation;
        self.arch.wfi = wfi;
        self.arch.wfi_pulse = wfi_pulse;
        self.arch.suppress_instret = suppress_instret;
        self.arch.cur_raw = cur_raw;
        self.arch.csr.load(csr_data);
        self.arch.csr.vstart = vstart;
        self.arch.csr.vl = vl;
        self.arch.csr.vtype = vtype;
        self.arch.csr.vcsr = vcsr;
        self.after_state_load();
        Ok(())
    }

    /// Discard microarchitectural state after replacing architectural state:
    /// stale translations, pending faults and translated blocks must not leak
    /// across a state restore.
    pub(crate) fn after_state_load(&mut self) {
        self.arch.tlb.flush();
        self.arch.flush_fast_tlb();
        self.arch.irq_check_pending = false;
        self.jit_fault = None;
        let misa = self.csr.misa;
        if let Some(jit) = self.jit.as_mut() {
            jit.set_misa_extensions(misa);
        }
    }
}
