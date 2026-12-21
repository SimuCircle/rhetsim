//! Versioned Unit snapshot serialization for the AArch64 CPU.

use crate::cpu::state::ArmCpu;
use crate::cpu::unit::{set_sysreg_list, sysreg_list};
use crate::isa::arch::{ArchState, ExceptionLevel};
use crate::isa::sysreg::SysRegFile;
use rhetsim_kit::error::{RhetError, RhetResult};

/// Format version stored in `UnitSnapshot::version`.
pub const ARM_SNAPSHOT_VERSION: u32 = 3;

const SNAPSHOT_MAGIC: &[u8; 8] = b"ARM64SNP";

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
            .ok_or_else(|| RhetError::SnapshotError("truncated AArch64 snapshot".into()))?;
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

fn snapshot_size() -> usize {
    SNAPSHOT_MAGIC.len()
        + 31 * 8 // x0..x30
        + 2 * 8 // sp_el0, sp_el1
        + 8 // pc
        + 1 + 1 + 4 + 4 // pstate: el, sp_sel, nzcv, daif
        + 25 * 8 // sysregs
        + 32 * 2 * 64 / 8 // vector registers (32 x 128-bit)
        + 8 + 8 // fpcr, fpsr
        + 1 // halted
        + 1 + 1 // wfi, wfi_pulse
        + 8 // insn_count
        + 1 + 8 + 1 + 8 // exclusive present, addr, size, value
        + 4 // cur_raw
        + 4 // hart_id
        + 8 // spin_table_base
        + 1 + 8 // spin_table_wait present + addr
        + 1 + 8 // boot_entry present + addr
        + 1 + 8 // boot_dtb_addr present + addr
        + 2 // timer_ppi_asserted
        + 3 * 8 // counters
}

fn write_opt_u64(data: &mut Vec<u8>, value: Option<u64>) {
    match value {
        Some(value) => {
            data.push(1);
            data.extend_from_slice(&value.to_le_bytes());
        }
        None => {
            data.push(0);
            data.extend_from_slice(&0u64.to_le_bytes());
        }
    }
}

fn read_opt_u64(reader: &mut SnapshotReader<'_>, label: &str) -> RhetResult<Option<u64>> {
    let present = reader.u8()?;
    let value = reader.u64()?;
    match present {
        0 => Ok(None),
        1 => Ok(Some(value)),
        other => Err(RhetError::SnapshotError(format!(
            "AArch64 snapshot has invalid {label} flag {other}"
        ))),
    }
}

pub(crate) fn save_arm_snapshot_data(cpu: &ArmCpu) -> Vec<u8> {
    let mut data = Vec::with_capacity(snapshot_size());
    data.extend_from_slice(SNAPSHOT_MAGIC);
    for value in &cpu.arch.x {
        data.extend_from_slice(&value.to_le_bytes());
    }
    data.extend_from_slice(&cpu.arch.sp_el0.to_le_bytes());
    data.extend_from_slice(&cpu.arch.sp_el1.to_le_bytes());
    data.extend_from_slice(&cpu.arch.pc.to_le_bytes());
    data.push(cpu.arch.pstate.el.as_u8());
    data.push(cpu.arch.pstate.sp_sel as u8);
    data.extend_from_slice(&cpu.arch.pstate.nzcv.to_le_bytes());
    data.extend_from_slice(&cpu.arch.pstate.daif.to_le_bytes());
    for value in sysreg_list(&cpu.arch.sysregs) {
        data.extend_from_slice(&value.to_le_bytes());
    }
    for reg in &cpu.arch.fp_simd.v {
        for value in reg {
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    data.extend_from_slice(&cpu.arch.fp_simd.fpcr.to_le_bytes());
    data.extend_from_slice(&cpu.arch.fp_simd.fpsr.to_le_bytes());
    data.push(cpu.arch.halted as u8);
    data.push(cpu.arch.wfi as u8);
    data.push(cpu.arch.wfi_pulse as u8);
    data.extend_from_slice(&cpu.arch.insn_count.to_le_bytes());
    match cpu.arch.exclusive {
        Some(exclusive) => {
            data.push(1);
            data.extend_from_slice(&exclusive.addr.to_le_bytes());
            data.push(exclusive.size);
            data.extend_from_slice(&exclusive.value.to_le_bytes());
        }
        None => {
            data.push(0);
            data.extend_from_slice(&0u64.to_le_bytes());
            data.push(0);
            data.extend_from_slice(&0u64.to_le_bytes());
        }
    }
    data.extend_from_slice(&cpu.arch.cur_raw.to_le_bytes());
    data.extend_from_slice(&cpu.hart_id.to_le_bytes());
    data.extend_from_slice(&cpu.spin_table_base.to_le_bytes());
    write_opt_u64(&mut data, cpu.spin_table_wait);
    write_opt_u64(&mut data, cpu.boot_entry);
    write_opt_u64(&mut data, cpu.boot_dtb_addr);
    data.push(cpu.timer_ppi_asserted[0] as u8);
    data.push(cpu.timer_ppi_asserted[1] as u8);
    data.extend_from_slice(&cpu.tlb_invalidations.to_le_bytes());
    data.extend_from_slice(&cpu.exceptions.to_le_bytes());
    data.extend_from_slice(&cpu.interrupts.to_le_bytes());
    debug_assert_eq!(data.len(), snapshot_size());
    data
}

pub(crate) fn load_arm_snapshot_data(cpu: &mut ArmCpu, data: &[u8]) -> RhetResult<()> {
    if data.len() != snapshot_size() {
        return Err(RhetError::SnapshotError(format!(
            "AArch64 snapshot size {} does not match expected {}",
            data.len(),
            snapshot_size()
        )));
    }
    let mut reader = SnapshotReader::new(data);
    if reader.bytes(SNAPSHOT_MAGIC.len())? != SNAPSHOT_MAGIC.as_slice() {
        return Err(RhetError::SnapshotError(
            "AArch64 snapshot magic mismatch".into(),
        ));
    }
    let mut x = [0u64; 31];
    for value in &mut x {
        *value = reader.u64()?;
    }
    let sp_el0 = reader.u64()?;
    let sp_el1 = reader.u64()?;
    let pc = reader.u64()?;
    let el = match reader.u8()? {
        0 => ExceptionLevel::El0,
        1 => ExceptionLevel::El1,
        other => {
            return Err(RhetError::SnapshotError(format!(
                "AArch64 snapshot has invalid exception level {other}"
            )));
        }
    };
    let sp_sel = match reader.u8()? {
        0 => false,
        1 => true,
        other => {
            return Err(RhetError::SnapshotError(format!(
                "AArch64 snapshot has invalid SP selection flag {other}"
            )));
        }
    };
    let nzcv = reader.u32()?;
    let daif = reader.u32()?;
    let mut sysreg_values = [0u64; 25];
    for value in &mut sysreg_values {
        *value = reader.u64()?;
    }
    let mut v = [[0u64; 2]; 32];
    for reg in &mut v {
        for value in reg {
            *value = reader.u64()?;
        }
    }
    let fpcr = reader.u64()?;
    let fpsr = reader.u64()?;
    let halted = reader.u8()? != 0;
    let wfi = reader.u8()? != 0;
    let wfi_pulse = reader.u8()? != 0;
    let insn_count = reader.u64()?;
    let exclusive_present = reader.u8()?;
    let exclusive_addr = reader.u64()?;
    let exclusive_size = reader.u8()?;
    let exclusive_value = reader.u64()?;
    let exclusive = match exclusive_present {
        0 => None,
        1 => Some(crate::isa::arch::ExclusiveAccess {
            addr: exclusive_addr,
            size: exclusive_size,
            value: exclusive_value,
        }),
        other => {
            return Err(RhetError::SnapshotError(format!(
                "AArch64 snapshot has invalid exclusive flag {other}"
            )));
        }
    };
    let cur_raw = reader.u32()?;
    let hart_id = reader.u32()?;
    let spin_table_base = reader.u64()?;
    let spin_table_wait = read_opt_u64(&mut reader, "spin-table wait")?;
    let boot_entry = read_opt_u64(&mut reader, "boot entry")?;
    let boot_dtb_addr = read_opt_u64(&mut reader, "boot DTB")?;
    let ppi_phys = reader.u8()? != 0;
    let ppi_virt = reader.u8()? != 0;
    let tlb_invalidations = reader.u64()?;
    let exceptions = reader.u64()?;
    let interrupts = reader.u64()?;

    let mut arch = ArchState::new(cpu.mem_base);
    arch.x = x;
    arch.sp_el0 = sp_el0;
    arch.sp_el1 = sp_el1;
    arch.pc = pc;
    arch.pstate.el = el;
    arch.pstate.sp_sel = sp_sel;
    arch.pstate.nzcv = nzcv & 0xF000_0000;
    arch.pstate.daif = daif & 0x3C0;
    let mut sysregs = SysRegFile::new();
    set_sysreg_list(&mut sysregs, &sysreg_values);
    arch.sysregs = sysregs;
    arch.fp_simd.v = v;
    arch.fp_simd.fpcr = fpcr;
    arch.fp_simd.fpsr = fpsr;
    arch.halted = halted;
    arch.wfi = wfi;
    arch.wfi_pulse = wfi_pulse;
    arch.insn_count = insn_count;
    arch.exclusive = exclusive;
    arch.cur_raw = cur_raw;

    cpu.arch = arch;
    cpu.hart_id = hart_id;
    cpu.spin_table_base = spin_table_base;
    cpu.spin_table_wait = spin_table_wait;
    cpu.boot_entry = boot_entry;
    cpu.boot_dtb_addr = boot_dtb_addr;
    cpu.timer_ppi_asserted = [ppi_phys, ppi_virt];
    cpu.tlb_invalidations = tlb_invalidations;
    cpu.exceptions = exceptions;
    cpu.interrupts = interrupts;
    cpu.mmu.flush_all();
    if let Some(jit) = cpu.jit.as_mut() {
        jit.invalidate_all();
    }
    Ok(())
}
