//! Host-side command channel to the M5-D inner Linux virtio service.

use crate::memory::DpuMemory;
use crate::regs::{
    M5D_CMD_OFFSET, M5D_CMP_OFFSET, M5D_MAX_DESCS, M5D_READY_MAGIC, M5D_READY_OFFSET, M5D_VERSION,
};
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::sync::MutexExt;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const COMMAND_BYTES: usize = 24 + M5D_MAX_DESCS * 16;
pub const COMPLETION_BYTES: usize = 24;

#[derive(Clone, Copy, Debug)]
pub struct VirtioChainDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u32,
}

pub struct VirtioService {
    dram: Arc<DpuMemory>,
    shared_offset: u64,
    seq: Mutex<u64>,
}

impl VirtioService {
    pub fn new(dram: Arc<DpuMemory>, shared_offset: u64) -> Self {
        Self {
            dram,
            shared_offset,
            seq: Mutex::new(0),
        }
    }

    /// Reset the command sequence (child-domain power cycle).
    pub fn reset(&self) {
        {
            let mut seq = self.seq.lock_or_recover();
            *seq = 0;
        }
    }

    pub fn write_bulk(&self, offset: u64, data: &[u8]) -> OmniResult<()> {
        self.dram.write_bytes(self.shared_offset + offset, data)
    }

    pub fn read_bulk(&self, offset: u64, out: &mut [u8]) -> OmniResult<()> {
        self.dram.read_bytes(self.shared_offset + offset, out)
    }

    fn read_ready(&self) -> OmniResult<(u64, u32)> {
        let mut data = [0u8; 16];
        self.read_bulk(M5D_READY_OFFSET, &mut data)?;
        Ok((
            u64::from_le_bytes(data[0..8].try_into().unwrap()),
            u32::from_le_bytes(data[8..12].try_into().unwrap()),
        ))
    }

    pub fn ready(&self) -> bool {
        self.read_ready()
            .map(|(magic, version)| magic == M5D_READY_MAGIC && version == M5D_VERSION)
            .unwrap_or(false)
    }

    pub fn submit(&self, queue: u16, descs: &[VirtioChainDesc]) -> OmniResult<u32> {
        if descs.is_empty() || descs.len() > M5D_MAX_DESCS {
            return Err(OmniError::InvalidConfig(format!(
                "virtio chain has {} descriptors (limit {M5D_MAX_DESCS})",
                descs.len()
            )));
        }
        let mut seq_guard = self.seq.lock_or_recover();
        *seq_guard = seq_guard.wrapping_add(1);
        let seq = *seq_guard;

        let mut command = [0u8; COMMAND_BYTES];
        command[0..8].copy_from_slice(&seq.to_le_bytes());
        command[8..12].copy_from_slice(&(descs.len() as u32).to_le_bytes());
        command[12..16].copy_from_slice(&u32::from(queue).to_le_bytes());
        for (index, desc) in descs.iter().enumerate() {
            let base = 24 + index * 16;
            command[base..base + 8].copy_from_slice(&desc.addr.to_le_bytes());
            command[base + 8..base + 12].copy_from_slice(&desc.len.to_le_bytes());
            command[base + 12..base + 16].copy_from_slice(&desc.flags.to_le_bytes());
        }
        self.write_bulk(M5D_CMD_OFFSET, &command)?;

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let mut completion = [0u8; COMPLETION_BYTES];
            self.read_bulk(M5D_CMP_OFFSET, &mut completion)?;
            let done = u64::from_le_bytes(completion[0..8].try_into().unwrap());
            if done == seq {
                return Ok(u32::from_le_bytes(completion[8..12].try_into().unwrap()));
            }
            if Instant::now() >= deadline {
                return Err(OmniError::Internal(format!(
                    "inner virtio service timed out (seq {seq})"
                )));
            }
            thread::sleep(Duration::from_micros(50));
        }
    }
}
