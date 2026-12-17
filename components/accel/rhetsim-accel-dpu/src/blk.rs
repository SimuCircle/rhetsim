//! In-memory virtio-blk backend over the endpoint's virtio SRAM.

use crate::memory::DpuMemory;
use rhetsim_component::rhetsim_core::error::OmniResult;
use rhetsim_component::rhetsim_core::mem::GuestMem;
use rhetsim_virtio_api::{BackendStats, VirtioBackend, VirtioDesc, VIRTIO_F_VERSION_1};
use std::sync::Arc;

const VIRTQ_DESC_F_WRITE: u16 = 2;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const SECTOR_SIZE: u64 = 512;

/// Virtio-blk device backed by a byte-addressable SRAM image.
pub struct SramVirtioBlk {
    mem: Arc<DpuMemory>,
    sectors: u64,
    stats: BackendStats,
}

impl SramVirtioBlk {
    pub fn new(mem: Arc<DpuMemory>) -> Self {
        let sectors = mem.size() / SECTOR_SIZE;
        Self {
            mem,
            sectors,
            stats: BackendStats::default(),
        }
    }
}

impl VirtioBackend for SramVirtioBlk {
    fn device_type(&self) -> u16 {
        2
    }

    fn class_code(&self) -> u32 {
        0x0001_0000
    }

    fn features(&self) -> u64 {
        VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_FLUSH
    }

    fn num_queues(&self) -> u16 {
        1
    }

    fn config_read(&self, offset: u64) -> u8 {
        match offset {
            0..=7 => (self.sectors >> (offset * 8)) as u8,
            _ => 0,
        }
    }

    fn handle(
        &mut self,
        _queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> OmniResult<Option<u32>> {
        if chain.len() < 2 {
            return Ok(Some(0));
        }
        let header = mem.read_guest(chain[0].addr, 16)?;
        let request = u32::from_le_bytes(header[0..4].try_into().unwrap());
        let sector = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let Some(status_index) = chain
            .iter()
            .rposition(|desc| desc.flags & VIRTQ_DESC_F_WRITE != 0)
        else {
            return Ok(Some(0));
        };
        let mut status = 0u8;
        let mut written = 1u32;
        let offset = sector.saturating_mul(SECTOR_SIZE);
        match request {
            0 => {
                let mut position = offset;
                for (index, desc) in chain.iter().enumerate() {
                    if index == 0 || index == status_index || desc.flags & VIRTQ_DESC_F_WRITE == 0 {
                        continue;
                    }
                    let mut buffer = vec![0u8; desc.len as usize];
                    if self.mem.read_bytes(position, &mut buffer).is_err() {
                        status = 1;
                        break;
                    }
                    mem.write_guest(desc.addr, &buffer)?;
                    position += buffer.len() as u64;
                    written += buffer.len() as u32;
                }
                self.stats.frames_rx += 1;
                self.stats.bytes_rx += u64::from(written.saturating_sub(1));
            }
            1 => {
                let mut position = offset;
                for (index, desc) in chain.iter().enumerate() {
                    if index == 0 || index == status_index {
                        continue;
                    }
                    if desc.flags & VIRTQ_DESC_F_WRITE != 0 {
                        continue;
                    }
                    let data = mem.read_guest(desc.addr, desc.len as usize)?;
                    if self.mem.write_bytes(position, &data).is_err() {
                        status = 1;
                        break;
                    }
                    position += data.len() as u64;
                }
                self.stats.frames_tx += 1;
                self.stats.bytes_tx +=
                    u64::from(chain[1..status_index].iter().map(|d| d.len).sum::<u32>());
            }
            4 => {}
            _ => status = 1,
        }
        mem.write_guest(chain[status_index].addr, &[status])?;
        Ok(Some(if request == 0 { written } else { 1 }))
    }

    fn reset(&mut self) {
        self.stats = BackendStats::default();
    }

    fn stats(&self) -> Option<BackendStats> {
        Some(self.stats)
    }
}

impl SramVirtioBlk {
    #[cfg(test)]
    pub(crate) fn sector_capacity(&self) -> u64 {
        self.sectors
    }
}
