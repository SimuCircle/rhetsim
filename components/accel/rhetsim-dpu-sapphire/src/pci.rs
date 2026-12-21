//! PCIe function contract, MSI-X/FLR handling, and SR-IOV VF operations.

use super::device::{RiscvSocDevice, State};
use super::dma::DmaRegs;
use super::msix;
use super::regs::*;
use rhetsim_kit::checker::{Checker, Violation};
use rhetsim_kit::error::RhetError;
use rhetsim_kit::iommu::{DeviceId, DomainId, IommuAccess, IommuPerms};
use rhetsim_kit::rhetsim_core::irq::MsiDesc;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::time::ClockDomain;
use rhetsim_pci::{PciFunction, MAX_VFS};
use rhetsim_virtio_api::BackendStats;
use std::sync::Arc;

impl RiscvSocDevice {
    /// Program a host-side MSI-X remap entry for this function.
    pub fn program_irq_remap(
        &self,
        vector: u32,
        desc: MsiDesc,
    ) -> rhetsim_kit::error::RhetResult<()> {
        if vector as usize >= MSIX_VECTORS {
            return Err(RhetError::InvalidConfig(format!(
                "MSI-X vector {vector} is out of range (max {})",
                MSIX_VECTORS - 1
            )));
        }
        let state = self.state.lock_or_recover();
        state
            .irq_remap
            .program(DeviceId(state.device_id), vector, desc)
    }

    /// Look up the programmed remap entry.
    pub fn irq_remap(&self, vector: u32) -> rhetsim_kit::error::RhetResult<MsiDesc> {
        let state = self.state.lock_or_recover();
        state.irq_remap.lookup(DeviceId(state.device_id), vector)
    }

    /// Inject one MSI-X vector from the host side (diagnostics/fault tests).
    pub fn raise_msi_vector(&self, vector: u32) -> rhetsim_kit::error::RhetResult<()> {
        if vector as usize >= MSIX_VECTORS {
            return Err(RhetError::InvalidConfig(format!(
                "MSI-X vector {vector} is out of range (max {})",
                MSIX_VECTORS - 1
            )));
        }
        msix::queue_msi(&self.state, vector as usize);
        Ok(())
    }

    /// Function-level reset (FLR): invalidate this function's interrupt
    /// remaps and pending MSI-X bits.
    pub fn reset_function(&self) -> rhetsim_kit::error::RhetResult<()> {
        let device = {
            let mut state = self.state.lock_or_recover();
            state.irq_remap.invalidate_device(DeviceId(state.device_id));
            state.msix.clear_all_pending();
            state.mbox_status = 0;
            state.mbox_rx = 0;
            state.dma_generation = state.dma_generation.wrapping_add(1);
            let inner_size = state.dma.inner_size;
            state.dma = DmaRegs {
                inner_size,
                ..DmaRegs::default()
            };
            for vf in 0..MAX_VFS {
                reset_vf_locked(&mut state, vf);
            }
            state.device_id
        };
        self.dma.cancel_pending();
        if let Some(timeline) = &self.timeline {
            let mut timeline = timeline.lock_or_recover();
            timeline.record_observed(
                self.host_bridge.sim_now_ns(),
                ClockDomain::KvmHost,
                "soc.flr",
                format!("device={device}"),
            );
        }
        Ok(())
    }

    /// FLR for one VF: detach its IOMMU domain and invalidate only its IRQs.
    pub fn reset_vf(&self, vf: usize) -> rhetsim_kit::error::RhetResult<()> {
        let device = {
            let mut state = self.state.lock_or_recover();
            reset_vf_locked(&mut state, vf)
        };
        if let Some(device) = device {
            if let Some(timeline) = &self.timeline {
                let mut timeline = timeline.lock_or_recover();
                timeline.record_observed(
                    self.host_bridge.sim_now_ns(),
                    ClockDomain::KvmHost,
                    "soc.vf_flr",
                    format!("vf={vf} device={device:#x}"),
                );
            }
        }
        Ok(())
    }

    /// Program a mapping in a VF's private IOMMU domain.
    pub fn program_vf_mapping(
        &self,
        vf: usize,
        iova_start: u64,
        iova_end: u64,
        pa_start: u64,
        perms: IommuPerms,
    ) -> rhetsim_kit::error::RhetResult<()> {
        let device = self.ensure_vf_attached(vf)?;
        let state = self.state.lock_or_recover();
        state
            .vf_iommu
            .map(DomainId(device), iova_start, iova_end, pa_start, perms)
    }

    /// Run a DMA copy whose host address is an IOVA in the VF's domain.
    pub fn submit_vf_dma(
        &self,
        vf: usize,
        host_iova: u64,
        inner_addr: u64,
        len: u32,
        op: u32,
    ) -> rhetsim_kit::error::RhetResult<()> {
        let device = self.ensure_vf_attached(vf)?;
        let access = if op == DMA_OP_COPY_D2H {
            IommuAccess::Write
        } else {
            IommuAccess::Read
        };
        let pa = {
            let state = self.state.lock_or_recover();
            state
                .vf_iommu
                .translate(DeviceId(device), host_iova, u64::from(len), access)?
        };
        self.dma
            .copy_translated(pa, inner_addr, len, op)
            .map_err(|code| {
                RhetError::Internal(format!("VF {vf} DMA failed with status code {code}"))
            })
    }

    /// Program a host-side MSI-X remap entry for a VF.
    pub fn program_vf_irq(
        &self,
        vf: usize,
        vector: u32,
        desc: MsiDesc,
    ) -> rhetsim_kit::error::RhetResult<()> {
        if vector as usize >= MSIX_VECTORS {
            return Err(RhetError::InvalidConfig(format!(
                "MSI-X vector {vector} is out of range (max {})",
                MSIX_VECTORS - 1
            )));
        }
        let device = self.ensure_vf_attached(vf)?;
        let state = self.state.lock_or_recover();
        state.irq_remap.program(DeviceId(device), vector, desc)
    }

    /// Look up a VF's remapped interrupt.
    pub fn vf_irq(&self, vf: usize, vector: u32) -> rhetsim_kit::error::RhetResult<MsiDesc> {
        let device = self.vf_device_id(vf)?;
        let state = self.state.lock_or_recover();
        state.irq_remap.lookup(DeviceId(device), vector)
    }

    /// Inject a VF interrupt through its remap entry.
    pub fn raise_vf_msi(&self, vf: usize, vector: u32) -> rhetsim_kit::error::RhetResult<()> {
        let device = self.vf_device_id(vf)?;
        let (sender, desc) = {
            let state = self.state.lock_or_recover();
            let desc = state.irq_remap.lookup(DeviceId(device), vector)?;
            (Arc::clone(&state.msi), desc)
        };
        sender.send_msi(&desc)
    }

    /// Checker violations recorded by the per-VF IOMMU.
    pub fn vf_iommu_violations(&self) -> Vec<Violation> {
        self.state.lock_or_recover().vf_checker.violations()
    }

    /// Virtio-net data-plane counters for an enabled VF (D4 benchmarks).
    pub fn vf_net_stats(&self, vf: usize) -> Option<BackendStats> {
        let state = self.state.lock_or_recover();
        state.vf_virtio.get(vf)?.as_ref()?.backend_stats()
    }

    /// DMA rule violations recorded by the endpoint's checker (checker v1).
    pub fn dma_violations(&self) -> Vec<Violation> {
        self.state.lock_or_recover().dma_checker.violations()
    }

    fn vf_device_id(&self, vf: usize) -> rhetsim_kit::error::RhetResult<u32> {
        let state = self.state.lock_or_recover();
        let bdf = state
            .config
            .sriov_vf_bdf(vf)
            .ok_or_else(|| RhetError::InvalidConfig(format!("SR-IOV VF {vf} is not enabled")))?;
        Ok(bdf_device_id(bdf))
    }

    fn ensure_vf_attached(&self, vf: usize) -> rhetsim_kit::error::RhetResult<u32> {
        let mut state = self.state.lock_or_recover();
        let bdf = state
            .config
            .sriov_vf_bdf(vf)
            .ok_or_else(|| RhetError::InvalidConfig(format!("SR-IOV VF {vf} is not enabled")))?;
        let device = bdf_device_id(bdf);
        if state.vf_attached[vf] != Some(device) {
            if let Some(old) = state.vf_attached[vf].take() {
                state.vf_iommu.detach(DeviceId(old));
            }
            state.vf_iommu.attach(DeviceId(device), DomainId(device));
            state.vf_attached[vf] = Some(device);
        }
        Ok(device)
    }
}

fn bdf_device_id((bus, device, function): (u8, u8, u8)) -> u32 {
    (u32::from(bus) << 8) | (u32::from(device) << 3) | u32::from(function)
}

pub(super) fn reset_vf_locked(state: &mut State, vf: usize) -> Option<u32> {
    if vf >= MAX_VFS {
        return None;
    }
    if let Some(Some(virtio)) = state.vf_virtio.get_mut(vf) {
        virtio.reset_vf();
    }
    let device = state.vf_attached[vf]
        .take()
        .or_else(|| state.config.sriov_vf_bdf(vf).map(bdf_device_id));
    if let Some(device) = device {
        state.vf_iommu.reset_domain(DomainId(device));
        state.irq_remap.invalidate_device(DeviceId(device));
    }
    device
}

impl PciFunction for RiscvSocDevice {
    fn bdf(&self) -> (u8, u8, u8) {
        self.bdf
    }

    fn config_read(&mut self, offset: usize, size: usize) -> u32 {
        self.state.lock_or_recover().config.read(offset, size)
    }

    fn config_write(&mut self, offset: usize, size: usize, value: u32) {
        let mut flush = false;
        let flr = {
            let mut state = self.state.lock_or_recover();
            state.config.write(offset, size, value);
            let flr = state.config.take_flr();
            let enabled = state.config.msix_function_enabled();
            if !enabled {
                state.msix.clear_all_pending();
            } else if offset < 0x44 && offset + size > 0x42 {
                flush = true;
            }
            flr
        };
        if flush {
            msix::flush_pending(&self.state);
        }
        if flr {
            let _ = self.reset_function();
            if let Some(sink) = &self.flr_sink {
                let _ = sink.reset_function();
            }
        }
    }

    fn bar0(&self) -> Option<(u64, u64)> {
        let state = self.state.lock_or_recover();
        let base = state.config.bar0_base();
        (base != 0).then_some((base, u64::from(BAR_SIZE)))
    }

    fn bar0_is_64(&self) -> bool {
        self.state.lock_or_recover().config.bar0_is_64()
    }

    fn clear_sriov_vf_bar0(&mut self) {
        self.state.lock_or_recover().config.clear_sriov_vf_bar0();
    }

    fn sriov_vf_bdf(&self, index: usize) -> Option<(u8, u8, u8)> {
        self.state.lock_or_recover().config.sriov_vf_bdf(index)
    }

    fn sriov_vf_config_read(&mut self, index: usize, offset: usize, size: usize) -> u32 {
        let mut state = self.state.lock_or_recover();
        if let Some(Some(virtio)) = state.vf_virtio.get_mut(index) {
            return virtio.config_read(offset, size);
        }
        state.config.sriov_vf_config_read(index, offset, size)
    }

    fn sriov_vf_config_write(&mut self, index: usize, offset: usize, size: usize, value: u32) {
        let mut flr = false;
        {
            let mut state = self.state.lock_or_recover();
            if let Some(Some(virtio)) = state.vf_virtio.get_mut(index) {
                let touches_control = offset <= 0xa9 && offset + size > 0xa8;
                let mut control = if touches_control {
                    virtio.config_read(0xa8, 2)
                } else {
                    0
                };
                if touches_control {
                    for byte in 0..size.min(4) {
                        let position = offset + byte;
                        if (0xa8..0xaa).contains(&position) {
                            let shift = 8 * (position - 0xa8);
                            let mask = 0xffu32 << shift;
                            control = (control & !mask) | (((value >> (8 * byte)) & 0xff) << shift);
                        }
                    }
                }
                virtio.config_write(offset, size, value);
                if touches_control && control & 0x8000 != 0 {
                    flr = true;
                }
            } else if state
                .config
                .sriov_vf_config_write(index, offset, size, value)
            {
                flr = true;
            }
        }
        if flr {
            let _ = self.reset_vf(index);
        }
    }

    fn sriov_vf_bar0(&self, index: usize) -> Option<(u64, u64)> {
        self.state
            .lock_or_recover()
            .config
            .sriov_vf_bar0_aperture(index)
    }

    fn sriov_vf_mmio_read(&mut self, index: usize, offset: u64, data: &mut [u8]) -> bool {
        let mut state = self.state.lock_or_recover();
        match state.vf_virtio.get_mut(index) {
            Some(Some(virtio)) => virtio.mmio_read(offset, data),
            _ => false,
        }
    }

    fn sriov_vf_mmio_write(&mut self, index: usize, offset: u64, data: &[u8]) -> bool {
        let mut state = self.state.lock_or_recover();
        match state.vf_virtio.get_mut(index) {
            Some(Some(virtio)) => virtio.mmio_write(offset, data),
            _ => false,
        }
    }

    fn poll_rx(&mut self) {
        let mut state = self.state.lock_or_recover();
        for virtio in state.vf_virtio.iter_mut().flatten() {
            virtio.poll_rx();
        }
    }

    fn mmio_read(&mut self, offset: u64, data: &mut [u8]) -> bool {
        if offset < WINDOW_OFFSET {
            self.control_read(offset, data);
            return true;
        }
        let relative = offset - WINDOW_OFFSET;
        if relative + data.len() as u64 > SHARED_WINDOW_SIZE {
            return false;
        }
        self.inner_mem
            .read_bytes(SHARED_DRAM_OFFSET + relative, data)
            .is_ok()
    }

    fn mmio_write(&mut self, offset: u64, data: &[u8]) -> bool {
        if offset < WINDOW_OFFSET {
            self.control_write(offset, data);
            return true;
        }
        let relative = offset - WINDOW_OFFSET;
        if relative + data.len() as u64 > SHARED_WINDOW_SIZE {
            return false;
        }
        self.inner_mem
            .write_bytes(SHARED_DRAM_OFFSET + relative, data)
            .is_ok()
    }
}
