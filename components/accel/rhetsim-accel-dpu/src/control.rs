//! DPU control-window MMIO read/write and doorbell handling.

use super::device::RiscvSocDevice;
use super::msix;
use super::pci::reset_vf_locked;
use super::regs::*;
use rhetsim_kit::sync::MutexExt;

impl RiscvSocDevice {
    fn raise_plic(&self, source: u32) {
        if let Some(bridge) = &self.bridge {
            bridge.raise_plic(source);
        }
    }

    pub(super) fn control_read(&self, offset: u64, data: &mut [u8]) {
        let state = self.state.lock_or_recover();
        let mut done_raw = [0u8; 8];
        let done = self
            .inner_mem
            .read_bytes(SHARED_DRAM_OFFSET, &mut done_raw)
            .map(|_| u64::from_le_bytes(done_raw) == DONE_MAGIC)
            .unwrap_or(false);
        let status = 1u32 | if done { 2 } else { 0 };
        let hart_count = HART_COUNT as u32;
        for (index, byte) in data.iter_mut().enumerate() {
            let at = offset + index as u64;
            *byte = match at {
                0x00..=0x03 => MAGIC.to_le_bytes()[at as usize],
                0x04..=0x07 => VERSION.to_le_bytes()[(at - 0x04) as usize],
                HOST_DOORBELL_OFFSET..=0x0b => {
                    state.host_doorbell.to_le_bytes()[(at - HOST_DOORBELL_OFFSET) as usize]
                }
                STATUS_OFFSET..=0x0f => status.to_le_bytes()[(at - STATUS_OFFSET) as usize],
                HART_COUNT_OFFSET..=0x13 => {
                    hart_count.to_le_bytes()[(at - HART_COUNT_OFFSET) as usize]
                }
                FEATURES_OFFSET..=0x17 => FEATURES.to_le_bytes()[(at - FEATURES_OFFSET) as usize],
                at if (DMA_ID_OFFSET..DMA_REG_END).contains(&at) => state.dma.read_byte(at),
                at if (JOB_ID_OFFSET..JOB_VERSION_OFFSET).contains(&at) => {
                    JOB_ID.to_le_bytes()[(at - JOB_ID_OFFSET) as usize]
                }
                at if (JOB_VERSION_OFFSET..JOB_CAPS_OFFSET).contains(&at) => {
                    JOB_VERSION.to_le_bytes()[(at - JOB_VERSION_OFFSET) as usize]
                }
                at if (JOB_CAPS_OFFSET..JOB_QUEUE_BASE_OFFSET).contains(&at) => {
                    JOB_CAPS.to_le_bytes()[(at - JOB_CAPS_OFFSET) as usize]
                }
                at if (JOB_QUEUE_BASE_OFFSET..JOB_QUEUE_SIZE_OFFSET).contains(&at) => {
                    JOB_QUEUE_BASE.to_le_bytes()[(at - JOB_QUEUE_BASE_OFFSET) as usize]
                }
                at if (JOB_QUEUE_SIZE_OFFSET..JOB_QUEUE_COUNT_OFFSET).contains(&at) => {
                    (JOB_QUEUE_BYTES as u32).to_le_bytes()[(at - JOB_QUEUE_SIZE_OFFSET) as usize]
                }
                at if (JOB_QUEUE_COUNT_OFFSET..JOB_DOORBELL_OFFSET).contains(&at) => {
                    (JOB_QUEUE_COUNT as u32).to_le_bytes()[(at - JOB_QUEUE_COUNT_OFFSET) as usize]
                }
                at if (WHITELIST_OFFSET..WHITELIST_END).contains(&at) => {
                    state.whitelist[(at - WHITELIST_OFFSET) as usize]
                }
                at if (MBOX_STATUS_OFFSET..MBOX_RX_OFFSET).contains(&at) => {
                    state.mbox_status.to_le_bytes()[(at - MBOX_STATUS_OFFSET) as usize]
                }
                at if (MBOX_RX_OFFSET..MBOX_RX_OFFSET + 4).contains(&at) => {
                    state.mbox_rx.to_le_bytes()[(at - MBOX_RX_OFFSET) as usize]
                }
                at if at >= MSIX_TABLE_OFFSET
                    && at < MSIX_TABLE_OFFSET + MSIX_TABLE_BYTES as u64 =>
                {
                    state.msix.read_table_byte(at - MSIX_TABLE_OFFSET)
                }
                at if (MSIX_PBA_OFFSET..MSIX_PBA_OFFSET + 8).contains(&at) => {
                    state.msix.read_pba_byte(at - MSIX_PBA_OFFSET)
                }
                _ => 0,
            };
        }
    }

    pub(super) fn control_write(&self, offset: u64, data: &[u8]) {
        if (JOB_DOORBELL_OFFSET..JOB_REG_END).contains(&offset) {
            self.raise_job_doorbells(offset, data);
            return;
        }
        let mut start_dma = false;
        let mut raise_legacy = false;
        let mut flush = false;
        {
            let mut state = self.state.lock_or_recover();
            if offset == HOST_DOORBELL_OFFSET && data.len() >= 4 {
                state.host_doorbell = u32::from_le_bytes(data[..4].try_into().unwrap());
                raise_legacy = true;
            } else if (DMA_ID_OFFSET..DMA_REG_END).contains(&offset) {
                start_dma = state.dma.write_bytes(offset, data);
            } else if offset >= WHITELIST_OFFSET && offset + data.len() as u64 <= WHITELIST_END {
                let start = (offset - WHITELIST_OFFSET) as usize;
                state.whitelist[start..start + data.len()].copy_from_slice(data);
            } else if offset == MBOX_CMD_OFFSET && data.len() >= 4 {
                let command = u32::from_le_bytes(data[..4].try_into().unwrap());
                let op = command & 0xff;
                let vf = ((command >> MBOX_VF_SHIFT) & 0xf) as usize;
                let payload = command >> MBOX_PAYLOAD_SHIFT;
                let vfs = state.config.sriov_enabled_vfs() as usize;
                let (status, response) = if vf >= vfs {
                    (MBOX_STATUS_ERROR, 0)
                } else {
                    match op {
                        MBOX_OP_PING => (MBOX_STATUS_ACK, payload),
                        MBOX_OP_QUERY => (
                            MBOX_STATUS_ACK,
                            state.config.sriov_num_vfs() as u32 | ((vfs as u32) << 8),
                        ),
                        MBOX_OP_RESET => {
                            state.config.sriov_vf_flr(vf);
                            reset_vf_locked(&mut state, vf);
                            (MBOX_STATUS_ACK, 0)
                        }
                        _ => (MBOX_STATUS_ERROR, 0),
                    }
                };
                state.mbox_status = status;
                state.mbox_rx = response;
            } else if offset >= MSIX_TABLE_OFFSET
                && offset + data.len() as u64 <= MSIX_TABLE_OFFSET + MSIX_TABLE_BYTES as u64
            {
                state
                    .msix
                    .write_table_bytes(offset - MSIX_TABLE_OFFSET, data);
                flush = true;
            }
        }
        if start_dma {
            self.dma.start();
            let _ = self.sample_time_bridge("dma_start");
        }
        if raise_legacy {
            self.raise_plic(PLIC_LEGACY_SOURCE);
            let _ = self.sample_time_bridge("host_doorbell");
        }
        if flush {
            msix::flush_pending(&self.state);
        }
    }

    fn raise_job_doorbells(&self, offset: u64, data: &[u8]) {
        let mut index = 0usize;
        while index + 4 <= data.len() {
            let at = offset + index as u64;
            if at.is_multiple_of(4)
                && (JOB_DOORBELL_OFFSET..JOB_REG_END).contains(&at)
                && at + 4 <= JOB_REG_END
            {
                let value = u32::from_le_bytes(data[index..index + 4].try_into().unwrap());
                let queue = ((at - JOB_DOORBELL_OFFSET) / 4) as usize;
                if value != 0 && queue < JOB_QUEUE_COUNT {
                    self.raise_plic(PLIC_QUEUE_SOURCE + queue as u32);
                }
            }
            index += 4;
        }
    }
}
