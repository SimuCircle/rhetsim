//! NPU MMIO register read/write via the MemTarget contract.

use super::device::{Npu, NpuState};
use super::regs::*;
use crate::desc::{completion, ABI_VERSION};
use rhetsim_kit::error::OmniResult;
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::sync::RwLockExt;

impl MemTarget for Npu {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        MMIO_SIZE
    }

    fn read(&self, offset: u64, _size: MemAccessSize) -> OmniResult<u64> {
        let state = self.state.read_or_recover();
        let value = match offset {
            REG_VERSION => ABI_VERSION,
            REG_CAPS => CAPS,
            REG_CONTROL => state.control,
            REG_STATUS => state.status,
            REG_QUEUE_BASE_LO => state.queue_base as u32,
            REG_QUEUE_BASE_HI => (state.queue_base >> 32) as u32,
            REG_QUEUE_SIZE => state.queue_size,
            REG_QUEUE_TAIL => state.queue_tail,
            REG_QUEUE_HEAD => state.queue_head,
            REG_IRQ_STATUS => state.irq_status,
            REG_IRQ_ENABLE => state.irq_enable,
            REG_ERROR => state.error,
            REG_LAST_COMPUTE_LO => state.metrics.last.compute_ns as u32,
            REG_LAST_COMPUTE_HI => (state.metrics.last.compute_ns >> 32) as u32,
            REG_LAST_MEMORY_LO => state.metrics.last.memory_ns as u32,
            REG_LAST_MEMORY_HI => (state.metrics.last.memory_ns >> 32) as u32,
            REG_LAST_DURATION_LO => state.metrics.last.duration_ns as u32,
            REG_LAST_DURATION_HI => (state.metrics.last.duration_ns >> 32) as u32,
            REG_LAST_MACS_LO => state.metrics.last.macs as u32,
            REG_LAST_MACS_HI => (state.metrics.last.macs >> 32) as u32,
            REG_LAST_BYTES_LO => state.metrics.last.bytes as u32,
            REG_LAST_BYTES_HI => (state.metrics.last.bytes >> 32) as u32,
            REG_TOTAL_COMPUTE_LO => state.metrics.total_compute_ns as u32,
            REG_TOTAL_COMPUTE_HI => (state.metrics.total_compute_ns >> 32) as u32,
            REG_TOTAL_MEMORY_LO => state.metrics.total_memory_ns as u32,
            REG_TOTAL_MEMORY_HI => (state.metrics.total_memory_ns >> 32) as u32,
            REG_TOTAL_DURATION_LO => state.metrics.total_duration_ns as u32,
            REG_TOTAL_DURATION_HI => (state.metrics.total_duration_ns >> 32) as u32,
            REG_TOTAL_MACS_LO => state.metrics.total_macs as u32,
            REG_TOTAL_MACS_HI => (state.metrics.total_macs >> 32) as u32,
            REG_TOTAL_BYTES_LO => state.metrics.total_bytes as u32,
            REG_TOTAL_BYTES_HI => (state.metrics.total_bytes >> 32) as u32,
            REG_DESCRIPTOR_COUNT_LO => state.metrics.descriptors as u32,
            REG_DESCRIPTOR_COUNT_HI => (state.metrics.descriptors >> 32) as u32,
            _ => 0,
        };
        Ok(u64::from(value))
    }

    fn write(&self, offset: u64, _size: MemAccessSize, val: u64) -> OmniResult<()> {
        let mut trigger = false;
        let mut reset = false;
        let asserted = {
            let mut state = self.state.write_or_recover();
            let value = val as u32;
            match offset {
                REG_CONTROL => {
                    state.control = value;
                    if value & 2 != 0 {
                        let queue_size = state.queue_size;
                        *state = NpuState {
                            queue_size,
                            ..NpuState::default()
                        };
                        reset = true;
                    }
                }
                REG_QUEUE_BASE_LO => {
                    state.queue_base = (state.queue_base & !0xFFFF_FFFF) | u64::from(value);
                }
                REG_QUEUE_BASE_HI => {
                    state.queue_base = (state.queue_base & 0xFFFF_FFFF) | (u64::from(value) << 32);
                }
                REG_QUEUE_SIZE => {
                    if value.is_power_of_two() && (16..=256).contains(&value) {
                        state.queue_size = value;
                    } else {
                        state.error = completion::QUEUE_ERROR;
                        state.status = STATUS_ERROR;
                    }
                }
                REG_QUEUE_TAIL => {
                    state.queue_tail = value;
                }
                REG_IRQ_STATUS => {
                    state.irq_status &= !value;
                }
                REG_IRQ_ENABLE => {
                    state.irq_enable = value;
                }
                REG_DOORBELL => {
                    trigger = value & 1 != 0;
                }
                _ => {}
            }
            state.irq_status & state.irq_enable != 0
        };

        if reset {
            let _ = self.irq.set(false);
        } else if trigger {
            self.trace_event("mmio", "doorbell");
            self.process_queue();
        } else {
            let _ = self.irq.set(asserted);
        }
        Ok(())
    }
}
