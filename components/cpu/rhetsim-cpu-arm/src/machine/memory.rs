//! Bus-backed physical memory access and image loading for the AArch64 CPU.

use crate::machine::state::ArmCpu;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::security::SecurityWorld;

fn access_size(size: usize) -> MemAccessSize {
    match size {
        1 => MemAccessSize::U8,
        2 => MemAccessSize::U16,
        4 => MemAccessSize::U32,
        8 => MemAccessSize::U64,
        _ => MemAccessSize::U8,
    }
}

impl ArmCpu {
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

    pub fn mem_read(&self, addr: u64, size: usize) -> u64 {
        self.bus
            .read(addr, access_size(size), 0, SecurityWorld::Normal)
            .unwrap_or(0)
    }

    pub fn mem_write(&mut self, addr: u64, size: usize, val: u64) {
        let _ = self
            .bus
            .write(addr, access_size(size), val, 0, SecurityWorld::Normal);
    }

    pub fn read_memory(&self, addr: u64, size: usize) -> u64 {
        self.mem_read(addr, size)
    }
}
