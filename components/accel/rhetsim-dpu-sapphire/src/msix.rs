//! MSI-X helpers for the heterogeneous SoC endpoint.
//!
//! Vector 0 is the firmware ring/doorbell notification; vector 1 is the DMA
//! completion. The table/PBA layout comes from `rhetsim_pci::msix`; this
//! module owns the endpoint's interrupt-remap and delivery policy.

use crate::regs::MSIX_VECTORS;
use crate::State;
use rhetsim_kit::iommu::DeviceId;
use rhetsim_kit::sync::MutexExt;
use std::sync::{Arc, Mutex};

/// Queue one MSI-X vector. If the function or entry is masked (or MSI-X is
/// globally disabled), set the PBA bit and leave delivery to `flush_pending`.
/// The actual `send_msi` call runs without the state lock.
pub(crate) fn queue_msi(state: &Arc<Mutex<State>>, vector: usize) {
    if vector >= MSIX_VECTORS {
        return;
    }
    let (sender, desc) = {
        let mut guard = state.lock_or_recover();
        let control = guard.config.read(0x42, 2) as u16;
        if control & 0x8000 == 0 || control & 0x4000 != 0 || guard.msix.is_masked(vector) {
            guard.msix.set_pending(vector);
            return;
        }
        guard.msix.clear_pending(vector);
        let device = DeviceId(guard.device_id);
        let desc = if guard.irq_remap.has_entries(device) {
            match guard.irq_remap.lookup(device, vector as u32) {
                Ok(desc) => desc,
                Err(_) => {
                    // A programmed remap table is authoritative: a missing or
                    // masked vector stays pending instead of silently using
                    // the guest table.
                    guard.msix.set_pending(vector);
                    return;
                }
            }
        } else {
            let Some(desc) = guard.msix.descriptor(vector) else {
                guard.msix.set_pending(vector);
                return;
            };
            desc
        };
        (Arc::clone(&guard.msi), desc)
    };
    if sender.send_msi(&desc).is_err() {
        state.lock_or_recover().msix.set_pending(vector);
    }
}

/// Retry every PBA-pending vector after an unmask or MSI-X enable.
pub(crate) fn flush_pending(state: &Arc<Mutex<State>>) {
    let pending = state.lock_or_recover().msix.pending();
    for vector in 0..MSIX_VECTORS {
        if pending & (1u64 << vector) != 0 {
            queue_msi(state, vector);
        }
    }
}
