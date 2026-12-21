//! In-memory virtio-blk backend over the endpoint's virtio SRAM.

use crate::memory::DpuMemory;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::GuestMem;
use rhetsim_virtio_api::{BackendStats, VirtioBackend, VirtioDesc, VIRTIO_F_VERSION_1};
use std::sync::Arc;

const VIRTQ_DESC_F_WRITE: u16 = 2;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const SECTOR_SIZE: u64 = 512;
const IO_CHUNK: usize = 64 * 1024;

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
    ) -> RhetResult<Option<u32>> {
        if chain.len() < 2 {
            return Ok(Some(0));
        }
        let header = &chain[0];
        if header.flags & VIRTQ_DESC_F_WRITE != 0 || header.len < 16 {
            return Err(RhetError::InvalidConfig(
                "virtio-blk request header must be device-readable and at least 16 bytes".into(),
            ));
        }
        let Some(status_index) = chain
            .iter()
            .enumerate()
            .skip(1)
            .rev()
            .find_map(|(index, desc)| (desc.flags & VIRTQ_DESC_F_WRITE != 0).then_some(index))
        else {
            return Err(RhetError::InvalidConfig(
                "virtio-blk request has no device-writable status descriptor after the header"
                    .into(),
            ));
        };
        if chain[status_index].len == 0 {
            return Err(RhetError::InvalidConfig(
                "virtio-blk status descriptor must be at least 1 byte".into(),
            ));
        }
        let header = mem.read_guest(header.addr, 16)?;
        let request = u32::from_le_bytes(header[0..4].try_into().unwrap());
        let sector = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let mut status = 0u8;
        let mut written = 1u32;
        let offset = sector.saturating_mul(SECTOR_SIZE);
        let image_size = self.mem.size();
        let mut chunk_buf = Vec::new();
        match request {
            0 => {
                let mut position = offset;
                for (index, desc) in chain.iter().enumerate() {
                    if index == 0 || index == status_index || desc.flags & VIRTQ_DESC_F_WRITE == 0 {
                        continue;
                    }
                    let len = u64::from(desc.len);
                    if position.checked_add(len).is_none_or(|end| end > image_size) {
                        status = 1;
                        break;
                    }
                    let mut remaining = len;
                    let mut guest_off = desc.addr;
                    let mut local_off = position;
                    let mut failed = false;
                    while remaining > 0 {
                        let chunk = remaining.min(IO_CHUNK as u64) as usize;
                        chunk_buf.resize(chunk, 0);
                        if self
                            .mem
                            .read_bytes(local_off, &mut chunk_buf[..chunk])
                            .is_err()
                        {
                            status = 1;
                            failed = true;
                            break;
                        }
                        let Some(next_guest) = guest_off.checked_add(chunk as u64) else {
                            status = 1;
                            failed = true;
                            break;
                        };
                        mem.write_guest(guest_off, &chunk_buf[..chunk])?;
                        guest_off = next_guest;
                        local_off += chunk as u64;
                        remaining -= chunk as u64;
                        written = written.saturating_add(chunk as u32);
                    }
                    if failed {
                        break;
                    }
                    position += len;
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
                    let len = u64::from(desc.len);
                    if position.checked_add(len).is_none_or(|end| end > image_size) {
                        status = 1;
                        break;
                    }
                    let mut remaining = len;
                    let mut guest_off = desc.addr;
                    let mut local_off = position;
                    let mut failed = false;
                    while remaining > 0 {
                        let chunk = remaining.min(IO_CHUNK as u64) as usize;
                        let Some(next_guest) = guest_off.checked_add(chunk as u64) else {
                            status = 1;
                            failed = true;
                            break;
                        };
                        let data = mem.read_guest(guest_off, chunk)?;
                        if self.mem.write_bytes(local_off, &data).is_err() {
                            status = 1;
                            failed = true;
                            break;
                        }
                        guest_off = next_guest;
                        local_off += chunk as u64;
                        remaining -= chunk as u64;
                    }
                    if failed {
                        break;
                    }
                    position += len;
                }
                self.stats.frames_tx += 1;
                self.stats.bytes_tx = self.stats.bytes_tx.saturating_add(
                    chain
                        .iter()
                        .enumerate()
                        .filter(|(index, desc)| {
                            *index > 0
                                && *index < status_index
                                && desc.flags & VIRTQ_DESC_F_WRITE == 0
                        })
                        .map(|(_, desc)| u64::from(desc.len))
                        .sum::<u64>(),
                );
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
    pub fn sector_capacity(&self) -> u64 {
        self.sectors
    }
}
