//! Bus-backed physical memory access and image loading for the AArch64 CPU.

use crate::cpu::ops::{
    access_size, atomic_rmw_at, clear_overlapping_reservation, compare_and_swap_at, value_mask,
};
use crate::cpu::state::ArmCpu;
use crate::isa::decode::AtomicOp;
use crate::isa::mmu::{AccessFault, AccessType};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::security::SecurityWorld;

impl ArmCpu {
    /// Checked physical bus read used by JIT helpers and fetches.
    pub(crate) fn mem_read_checked(
        &self,
        addr: u64,
        size: usize,
        access: AccessType,
        va: u64,
    ) -> Result<u64, AccessFault> {
        self.bus
            .read(addr, access_size(size), 0, SecurityWorld::Normal)
            .map(|value| value & value_mask(size))
            .map_err(|_| AccessFault::external(access, va))
    }

    /// Checked physical bus write used by JIT helpers.
    pub(crate) fn mem_write_checked(
        &mut self,
        addr: u64,
        size: usize,
        value: u64,
        access: AccessType,
        va: u64,
    ) -> Result<(), AccessFault> {
        self.bus
            .write(addr, access_size(size), value, 0, SecurityWorld::Normal)
            .map_err(|_| AccessFault::external(access, va))
    }

    /// Translate an atomic access address, honoring the Stage-1 MMU when on.
    fn atomic_pa(&self, va: u64) -> Result<u64, AccessFault> {
        if self.arch.sysregs.sctlr_el1 & 1 == 0 {
            Ok(va)
        } else {
            self.mmu.translate_state(
                &self.arch.sysregs,
                self.arch.pstate.el,
                va,
                AccessType::Store,
            )
        }
    }

    /// LSE atomic read-modify-write used by the JIT helper.
    pub(crate) fn atomic_rmw_checked(
        &mut self,
        va: u64,
        size: usize,
        operand: u64,
        op: AtomicOp,
    ) -> Result<u64, AccessFault> {
        let pa = self.atomic_pa(va)?;
        clear_overlapping_reservation(&mut self.arch, va, size);
        atomic_rmw_at(&self.bus, pa, va, size, operand, op)
    }

    /// LSE compare-and-swap used by the JIT helper.
    pub(crate) fn compare_and_swap_checked(
        &mut self,
        va: u64,
        size: usize,
        expected: u64,
        new: u64,
    ) -> Result<u64, AccessFault> {
        let pa = self.atomic_pa(va)?;
        clear_overlapping_reservation(&mut self.arch, va, size);
        compare_and_swap_at(&self.bus, pa, va, size, expected, new)
    }

    /// Load `data` at `offset` bytes from `mem_base` through the memory bus.
    pub fn load_binary(&mut self, data: &[u8], offset: u64) {
        let Some(addr) = self.mem_base.checked_add(offset) else {
            return;
        };
        for (i, &byte) in data.iter().enumerate() {
            let Some(current) = addr.checked_add(i as u64) else {
                return;
            };
            let _ = self.bus.write(
                current,
                MemAccessSize::U8,
                byte as u64,
                0,
                SecurityWorld::Normal,
            );
        }
    }

    /// Read guest physical memory, returning an access fault on bus errors.
    pub fn mem_read(&self, addr: u64, size: usize) -> Result<u64, AccessFault> {
        self.mem_read_checked(addr, size, AccessType::Load, addr)
    }

    /// Write guest physical memory, returning an access fault on bus errors.
    pub fn mem_write(&mut self, addr: u64, size: usize, val: u64) -> Result<(), AccessFault> {
        self.mem_write_checked(addr, size, val, AccessType::Store, addr)
    }

    /// Diagnostic/test read helper: panics instead of silently returning 0
    /// when the memory bus rejects the access.
    pub fn read_memory(&self, addr: u64, size: usize) -> u64 {
        self.mem_read(addr, size).unwrap_or_else(|fault| {
            panic!(
                "AArch64 CPU '{}': memory read at 0x{addr:x} ({size} bytes) failed: {fault:?}",
                self.id.as_str()
            )
        })
    }

    pub(crate) fn validate_load_range(&self, offset: u64, len: u64) -> RhetResult<()> {
        let id = self.id.as_str();
        let addr = self.mem_base.checked_add(offset).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "AArch64 CPU '{id}': load offset 0x{offset:x} overflows address space"
            ))
        })?;
        let end = addr.checked_add(len).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "AArch64 CPU '{id}': load range overflows at 0x{addr:x}"
            ))
        })?;
        if len == 0 {
            return Ok(());
        }
        let mappings = self.bus.dump_mappings(Some(0));
        let mut cursor = addr;
        while cursor < end {
            let Some(mapping) = mappings
                .iter()
                .filter(|mapping| {
                    mapping.attrs.writable
                        && mapping.size > 0
                        && cursor >= mapping.base
                        && cursor < mapping.base.saturating_add(mapping.size)
                })
                .max_by_key(|mapping| mapping.base)
            else {
                return Err(RhetError::InvalidConfig(format!(
                    "AArch64 CPU '{id}': load range [0x{addr:x}..0x{end:x}) is not backed by writable memory"
                )));
            };
            let next = mapping.base.saturating_add(mapping.size).min(end);
            if next <= cursor {
                break;
            }
            cursor = next;
        }
        if cursor < end {
            return Err(RhetError::InvalidConfig(format!(
                "AArch64 CPU '{id}': load range [0x{addr:x}..0x{end:x}) is not backed by writable memory"
            )));
        }
        Ok(())
    }

    pub(crate) fn load_binary_checked(
        &mut self,
        data: &[u8],
        offset: u64,
        label: &str,
    ) -> RhetResult<()> {
        let id = self.id.as_str().to_string();
        self.validate_load_range(offset, data.len() as u64)
            .map_err(|error| RhetError::InvalidConfig(format!("{label} failed: {error}")))?;
        let addr = self.mem_base.checked_add(offset).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "AArch64 CPU '{id}': {label} offset 0x{offset:x} overflows address space"
            ))
        })?;
        for (i, &byte) in data.iter().enumerate() {
            let current = addr.checked_add(i as u64).ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "AArch64 CPU '{id}': {label} address overflows at offset 0x{offset:x}"
                ))
            })?;
            self.bus
                .write(
                    current,
                    MemAccessSize::U8,
                    byte as u64,
                    0,
                    SecurityWorld::Normal,
                )
                .map_err(|error| {
                    RhetError::InvalidConfig(format!(
                        "AArch64 CPU '{id}': {label} failed at 0x{current:x}: {error}"
                    ))
                })?;
        }
        Ok(())
    }

    pub(crate) fn fill_zero_checked(&mut self, offset: u64, len: u64) -> RhetResult<()> {
        let id = self.id.as_str().to_string();
        self.validate_load_range(offset, len)?;
        if len == 0 {
            return Ok(());
        }
        let addr = self.mem_base.checked_add(offset).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "AArch64 CPU '{id}': zero-fill offset 0x{offset:x} overflows address space"
            ))
        })?;
        for i in 0..len {
            let current = addr.checked_add(i).ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "AArch64 CPU '{id}': zero-fill address overflows at offset 0x{offset:x}"
                ))
            })?;
            self.bus
                .write(current, MemAccessSize::U8, 0, 0, SecurityWorld::Normal)
                .map_err(|error| {
                    RhetError::InvalidConfig(format!(
                        "AArch64 CPU '{id}': zero-fill failed at 0x{current:x}: {error}"
                    ))
                })?;
        }
        Ok(())
    }
}
