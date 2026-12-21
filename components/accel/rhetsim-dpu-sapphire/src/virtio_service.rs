//! Host-side command channel to the M5-D inner Linux virtio service.

use crate::memory::DpuMemory;
use crate::regs::{
    M5D_CMD_OFFSET, M5D_CMP_OFFSET, M5D_MAX_DESCS, M5D_READY_MAGIC, M5D_READY_OFFSET, M5D_VERSION,
};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::sync::MutexExt;
use std::sync::{Arc, Mutex};

pub(crate) const COMMAND_BYTES: usize = 24 + M5D_MAX_DESCS * 16;
pub const COMPLETION_BYTES: usize = 24;
/// Simulated-time budget for one inner-service command (nanoseconds).
pub const SERVICE_TIMEOUT_NS: u64 = 2_000_000_000;

#[derive(Clone, Copy, Debug)]
pub struct VirtioChainDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u32,
}

/// Result of a non-blocking inner-service submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirtioSubmit {
    /// The inner service completed the command synchronously.
    Complete(u32),
    /// The command is written and waiting for a completion poll.
    Pending,
}

struct PendingCommand {
    seq: u64,
    deadline_ns: Option<u64>,
}

#[derive(Default)]
struct ServiceState {
    seq: u64,
    pending: Option<PendingCommand>,
}

pub struct VirtioService {
    dram: Arc<DpuMemory>,
    shared_offset: u64,
    state: Mutex<ServiceState>,
    /// Optional simulated-time source in nanoseconds for deterministic
    /// completion timeouts (no wall-clock waits).
    time_source: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
}

impl VirtioService {
    pub fn new(dram: Arc<DpuMemory>, shared_offset: u64) -> Self {
        Self {
            dram,
            shared_offset,
            state: Mutex::new(ServiceState::default()),
            time_source: None,
        }
    }

    /// Attach the simulated-time source used for pending-command timeouts.
    pub fn with_time_source(mut self, source: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        self.time_source = Some(source);
        self
    }

    /// Reset the command sequence and discard any pending command (child-domain
    /// power cycle or device reset).
    pub fn reset(&self) {
        let mut state = self.state.lock_or_recover();
        state.seq = 0;
        state.pending = None;
    }

    pub fn write_bulk(&self, offset: u64, data: &[u8]) -> RhetResult<()> {
        self.dram.write_bytes(self.shared_offset + offset, data)
    }

    pub fn read_bulk(&self, offset: u64, out: &mut [u8]) -> RhetResult<()> {
        self.dram.read_bytes(self.shared_offset + offset, out)
    }

    fn read_ready(&self) -> RhetResult<(u64, u32)> {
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

    /// Whether a submitted command is still waiting for completion.
    pub fn has_pending(&self) -> bool {
        self.state.lock_or_recover().pending.is_some()
    }

    /// Poll a pending command's completion without blocking. Returns `None`
    /// while the inner service is still working, or the used length once the
    /// completion sequence matches. A pending command older than
    /// [`SERVICE_TIMEOUT_NS`] on the simulated-time source fails deterministically.
    pub fn poll(&self) -> RhetResult<Option<u32>> {
        let mut state = self.state.lock_or_recover();
        self.poll_locked(&mut state)
    }

    fn poll_locked(&self, state: &mut ServiceState) -> RhetResult<Option<u32>> {
        let Some(pending) = state.pending.as_ref() else {
            return Ok(None);
        };
        let mut completion = [0u8; COMPLETION_BYTES];
        self.read_bulk(M5D_CMP_OFFSET, &mut completion)?;
        let done = u64::from_le_bytes(completion[0..8].try_into().unwrap());
        if done == pending.seq {
            let used = u32::from_le_bytes(completion[8..12].try_into().unwrap());
            state.pending = None;
            return Ok(Some(used));
        }
        if let (Some(deadline), Some(source)) = (pending.deadline_ns, &self.time_source) {
            if source() >= deadline {
                let seq = pending.seq;
                state.pending = None;
                return Err(RhetError::Internal(format!(
                    "inner virtio service timed out (seq {seq})"
                )));
            }
        }
        Ok(None)
    }

    /// Write a command if none is pending, or poll the existing pending one.
    /// Never sleeps or waits on wall-clock time.
    pub fn submit(&self, queue: u16, descs: &[VirtioChainDesc]) -> RhetResult<VirtioSubmit> {
        if descs.is_empty() || descs.len() > M5D_MAX_DESCS {
            return Err(RhetError::InvalidConfig(format!(
                "virtio chain has {} descriptors (limit {M5D_MAX_DESCS})",
                descs.len()
            )));
        }
        let mut state = self.state.lock_or_recover();
        if state.pending.is_some() {
            return match self.poll_locked(&mut state)? {
                Some(used) => Ok(VirtioSubmit::Complete(used)),
                None => Ok(VirtioSubmit::Pending),
            };
        }
        state.seq = state.seq.wrapping_add(1);
        if state.seq == 0 {
            state.seq = 1;
        }
        let seq = state.seq;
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
        let deadline_ns = self
            .time_source
            .as_ref()
            .map(|source| source().saturating_add(SERVICE_TIMEOUT_NS));
        self.write_bulk(M5D_CMD_OFFSET, &command)?;
        state.pending = Some(PendingCommand { seq, deadline_ns });
        match self.poll_locked(&mut state)? {
            Some(used) => Ok(VirtioSubmit::Complete(used)),
            None => Ok(VirtioSubmit::Pending),
        }
    }
}
