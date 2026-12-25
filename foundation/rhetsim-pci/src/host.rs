//! PCI host bridge, root ports, ECAM window and device MMIO routing.

use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::irq::IrqSink;
use rhetsim_core::service::SharedServices;
use rhetsim_core::sync::MutexExt;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::config::{PciConfig, MAX_VFS};
use super::slot::RootPort;
use super::PciFunction;

/// Base address of the PCIe ECAM region (bus 0 configuration space).
pub const ECAM_BASE: u64 = 0xE000_0000;
/// Default manifest PCIe ECAM window base (QEMU virt/riscv layout).
pub const DEFAULT_ECAM_BASE: u64 = 0x3000_0000;
/// Default manifest PCIe ECAM window size (256 buses).
pub const DEFAULT_ECAM_SIZE: u64 = 0x0100_0000;
/// Default manifest PCIe MMIO window base.
pub const DEFAULT_MMIO_BASE: u64 = 0x4000_0000;
/// Default manifest PCIe MMIO window size.
pub const DEFAULT_MMIO_SIZE: u64 = 0x4000_0000;
/// Number of 1 MiB ECAM bus windows implemented.
pub const ECAM_BUSES: u64 = 16;
/// Size of the ECAM region in bytes.
pub const ECAM_SIZE: u64 = ECAM_BUSES << 20;

/// Device numbers of the root ports on bus 0. Each is a multiple of four so
/// an endpoint's INTA# swizzles to the root port's INTA#.
pub const ROOT_PORT_DEVICES: [u8; 7] = [0x04, 0x08, 0x0c, 0x10, 0x14, 0x18, 0x1c];
/// Maximum number of root ports (and therefore endpoints).
pub const MAX_ROOT_PORTS: usize = ROOT_PORT_DEVICES.len();
/// First GSI used for root-port INTx routing (matches the DSDT `_PRT`).
pub const ROOT_PORT_GSI_BASE: u8 = 16;
/// Default controller IRQ number of root-port 0 INTA.
pub const ROOT_PORT_DEFAULT_INTX_IRQ_BASE: u32 = 32;
/// Number of controller IRQ lines reserved per root port.
pub const ROOT_PORT_INTX_LINES: u32 = 4;
/// Memory/config windows exposed by a PCI host bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciHostWindows {
    /// ECAM (MMCONFIG) window base.
    pub ecam_base: u64,
    /// ECAM window size (1 MiB per bus).
    pub ecam_size: u64,
    /// 32-bit PCI MMIO window base.
    pub mmio_base: u64,
    /// 32-bit PCI MMIO window size.
    pub mmio_size: u64,
    /// Optional 64-bit prefetchable MMIO window base.
    pub mmio64_base: Option<u64>,
    /// Optional 64-bit prefetchable MMIO window size.
    pub mmio64_size: Option<u64>,
}

impl Default for PciHostWindows {
    fn default() -> Self {
        Self {
            ecam_base: ECAM_BASE,
            ecam_size: ECAM_SIZE,
            mmio_base: 0x4000_0000,
            mmio_size: 0x4000_0000,
            mmio64_base: None,
            mmio64_size: None,
        }
    }
}
pub(super) const ROOT_PORT_FIRST_BUS: u8 = 1;

/// Service key for a machine host's shared [`PciHost`].
pub fn pci_host_service_key(host_id: &str) -> String {
    format!("pci.host:{host_id}")
}

/// Publish a shared PCI host instance for the machine core named `host_id`.
pub fn publish_pci_host(
    services: &SharedServices,
    host_id: &str,
    host: Arc<Mutex<PciHost>>,
) -> RhetResult<()> {
    services.replace(
        pci_host_service_key(host_id),
        host as Arc<dyn std::any::Any + Send + Sync>,
    )
}

/// Find the PCI host published for `host_id`.
pub fn find_pci_host(services: &SharedServices, host_id: &str) -> Option<Arc<Mutex<PciHost>>> {
    services.get_typed::<Mutex<PciHost>>(&pci_host_service_key(host_id))
}

/// Find any published PCI host (used when a machine core omits an explicit link).
pub fn find_any_pci_host(services: &SharedServices) -> Option<Arc<Mutex<PciHost>>> {
    for key in services.keys() {
        if key.starts_with("pci.host:") {
            if let Some(host) = services.get_typed::<Mutex<PciHost>>(&key) {
                return Some(host);
            }
        }
    }
    None
}

/// The PCI host bridge: legacy config space, BAR routing and device MMIO.
pub struct PciHost {
    config_address: u32,
    host_bridge: HostBridge,
    /// x86 ICH9 LPC (00:1f.0); firmware such as OVMF reads its PMBASE.
    lpc: Option<HostBridge>,
    pub(super) root_ports: Vec<RootPort>,
    /// ECAM and MMIO windows advertised to firmware/guests.
    windows: PciHostWindows,
    /// Controller IRQ number of root-port 0 INTA (default 32, RISC-V PLIC).
    intx_irq_base: u32,
    /// VIOT range start bus keyed by virtio-iommu unit id, used to derive the
    /// endpoint id bound to dependent devices' DMA ports.
    iommu_ranges: BTreeMap<String, u8>,
    /// Optional sink for root-port INTx hotplug interrupts.
    pub(super) slot_irq_handler: Option<Box<dyn FnMut(u8, bool) + Send>>,
    /// Current level driven to each root port's INTx line.
    pub(super) slot_irq_levels: [bool; MAX_ROOT_PORTS],
    /// Optional interrupt sink for endpoint INTx lines.
    pub(super) endpoint_irq_sink: Option<std::sync::Arc<dyn IrqSink>>,
}

impl Default for PciHost {
    fn default() -> Self {
        Self::new()
    }
}

impl PciHost {
    pub fn new() -> Self {
        let mut host = Self::with_ecam_base(ECAM_BASE);
        host.enable_x86_lpc();
        host
    }

    /// Attach the Q35-style ICH9 LPC function at `00:1f.0`.
    ///
    /// Firmware such as OVMF reads the LPC PMBASE/ACPI_CNTL registers while
    /// bringing up its ACPI timer and boot manager.
    pub fn enable_x86_lpc(&mut self) {
        if self.lpc.is_none() {
            self.lpc = Some(HostBridge {
                bdf: (0, 0x1f, 0),
                config: x86_lpc_config(),
            });
        }
    }

    /// Build a host bridge whose ECAM window starts at `ecam_base`.
    ///
    /// The x86 machine keeps the legacy 0xE000_0000 default; RISC-V virt uses
    /// the QEMU-compatible 0x3000_0000 window.
    pub fn with_ecam_base(ecam_base: u64) -> Self {
        let config = {
            // Q35-style host bridge / DRAM controller.
            let mut config = PciConfig::new(0x8086, 0x29c0, 0, 0x0006_0000, 0);
            config.data_mut()[0x06] |= 0x80; // fast back-to-back capable
            config
        };
        Self {
            config_address: 0,
            host_bridge: HostBridge {
                bdf: (0, 0, 0),
                config,
            },
            lpc: None,
            root_ports: Vec::new(),
            windows: PciHostWindows {
                ecam_base,
                ..PciHostWindows::default()
            },
            intx_irq_base: ROOT_PORT_DEFAULT_INTX_IRQ_BASE,
            iommu_ranges: BTreeMap::new(),
            slot_irq_handler: None,
            slot_irq_levels: [false; MAX_ROOT_PORTS],
            endpoint_irq_sink: None,
        }
    }

    /// Set the controller IRQ number used for root-port 0 INTA.
    pub fn set_intx_irq_base(&mut self, base: u32) {
        self.intx_irq_base = base;
    }

    /// The controller IRQ number used for root-port 0 INTA.
    pub fn intx_irq_base(&self) -> u32 {
        self.intx_irq_base
    }

    /// Replace the ECAM and MMIO window configuration.
    pub fn set_windows(&mut self, windows: PciHostWindows) {
        self.windows = windows;
    }

    /// Current ECAM and MMIO window configuration.
    pub fn windows(&self) -> PciHostWindows {
        self.windows
    }

    /// Record the VIOT bus range of a virtio-iommu function allocated at
    /// `bdf`: devices on buses `(bdf.0, 255]` map to endpoint ids relative to
    /// `bdf.0 + 1`.
    pub fn register_iommu_range(&mut self, id: &str, bdf: (u8, u8, u8)) {
        self.iommu_ranges
            .insert(id.to_string(), bdf.0.wrapping_add(1));
    }

    /// First bus covered by the virtio-iommu unit `id`, if registered.
    pub fn iommu_range_start_bus(&self, id: &str) -> Option<u8> {
        self.iommu_ranges.get(id).copied()
    }

    /// Wire endpoint and root-port slot interrupts to `sink`.
    ///
    /// Slot endpoints use their fixed slot INTx line through
    /// [`PciHost::endpoint_msi_sender_for`]; root-port hotplug events use the
    /// INTB pin line (`intx_irq_base + port * 4 + 1`).
    pub fn wire_irq_sink(&mut self, sink: std::sync::Arc<dyn IrqSink>) {
        self.endpoint_irq_sink = Some(std::sync::Arc::clone(&sink));
        let base = self.intx_irq_base;
        self.set_root_port_irq_handler(Box::new(move |gsi: u8, level: bool| {
            let port = u32::from(gsi.saturating_sub(ROOT_PORT_GSI_BASE));
            let irq = base + port * ROOT_PORT_INTX_LINES + 1;
            let _ = if level {
                sink.raise(irq)
            } else {
                sink.lower(irq)
            };
        }));
    }

    /// Ensure root ports up to `index` exist.
    pub(super) fn ensure_root_ports(&mut self, index: usize) {
        while self.root_ports.len() <= index {
            let next = self.root_ports.len();
            self.root_ports
                .push(RootPort::new(next, ROOT_PORT_FIRST_BUS + next as u8));
        }
    }

    /// Root-port index whose bus carries `bdf`, when `bdf` is on bus 0.
    fn root_port_index_by_device(&self, device: u8) -> Option<usize> {
        (device != 0 && device != 0x1f)
            .then(|| {
                self.root_ports
                    .iter()
                    .position(|port| port.device == device)
            })
            .flatten()
    }

    /// BDF for the next endpoint, creating a root port if needed.
    pub fn next_bdf(&mut self) -> Option<(u8, u8, u8)> {
        if let Some(port) = self
            .root_ports
            .iter()
            .find(|port| port.functions[0].is_none() && port.slot.is_none())
        {
            return Some((port.secondary(), 0, 0));
        }
        if self.root_ports.len() >= MAX_ROOT_PORTS {
            return None;
        }
        let index = self.root_ports.len();
        let secondary = ROOT_PORT_FIRST_BUS + index as u8;
        self.root_ports.push(RootPort::new(index, secondary));
        Some((secondary, 0, 0))
    }

    /// Attach a function at the BDF's root port and function index.
    pub fn add_device(&mut self, device: Box<dyn PciFunction>) -> RhetResult<()> {
        let (bus, device_number, function) = device.bdf();
        let port = self
            .root_ports
            .iter_mut()
            .find(|port| port.secondary() == bus)
            .ok_or_else(|| RhetError::InvalidConfig(format!("no PCIe root port on bus {bus}")))?;
        if device_number != 0 || function as usize >= port.functions.len() {
            return Err(RhetError::InvalidConfig(format!(
                "invalid endpoint BDF {bus:02x}:{device_number:02x}.{function}"
            )));
        }
        if port.slot.is_some() {
            return Err(RhetError::InvalidConfig(format!(
                "PCIe bus {bus} is a declared hotplug slot; use bind_slot_function"
            )));
        }
        if port.functions[function as usize].is_some() {
            return Err(RhetError::InvalidConfig(format!(
                "PCIe function {bus:02x}:{device_number:02x}.{function} is already occupied"
            )));
        }
        port.functions[function as usize] = Some(device);
        Ok(())
    }

    fn device(&mut self, bdf: (u8, u8, u8)) -> Option<&mut dyn PciFunction> {
        let (bus, device, function) = bdf;
        if bus == 0 {
            if device == 0 && function == 0 {
                return Some(&mut self.host_bridge);
            }
            if device == 0x1f && function == 0 {
                return self.lpc.as_mut().map(|lpc| lpc as &mut dyn PciFunction);
            }
            return self
                .root_ports
                .iter_mut()
                .find(|port| device == port.device && function == 0)
                .map(|port| port as &mut dyn PciFunction);
        }
        let port = self
            .root_ports
            .iter_mut()
            .find(|port| port.secondary() == bus && device == 0)?;
        if !Self::port_visible(port) {
            return None;
        }
        port.functions
            .get_mut(function as usize)?
            .as_mut()
            .map(|endpoint| &mut **endpoint as &mut dyn PciFunction)
    }

    /// Whether functions behind `port` are visible to the guest.
    ///
    /// Ports without a declared slot are always visible. A declared slot
    /// gates both PF and SR-IOV VF configuration/MMIO on physical presence
    /// and power.
    fn port_visible(port: &RootPort) -> bool {
        port.slot
            .as_ref()
            .is_none_or(|slot| slot.present && slot.power_on)
    }

    /// Find the PF that owns a VF BDF and the VF index.
    fn sriov_vf(&mut self, bdf: (u8, u8, u8)) -> Option<(&mut dyn PciFunction, usize)> {
        for port in &mut self.root_ports {
            if !Self::port_visible(port) {
                continue;
            }
            for slot in port.functions.iter_mut() {
                let Some(device) = slot else {
                    continue;
                };
                let pf = &mut **device;
                for index in 0..MAX_VFS {
                    if pf.sriov_vf_bdf(index) == Some(bdf) {
                        return Some((pf, index));
                    }
                }
            }
        }
        None
    }

    fn decode_address(&self) -> Option<(u8, u8, u8, usize)> {
        if self.config_address & 0x8000_0000 == 0 {
            return None;
        }
        let bus = ((self.config_address >> 16) & 0xff) as u8;
        let device = ((self.config_address >> 11) & 0x1f) as u8;
        let function = ((self.config_address >> 8) & 0x07) as u8;
        let register = (self.config_address & 0xfc) as usize;
        Some((bus, device, function, register))
    }

    fn decode_ecam(&self, addr: u64, len: usize) -> Option<((u8, u8, u8), usize)> {
        let offset = addr.checked_sub(self.windows.ecam_base)?;
        let end = offset.checked_add(len as u64)?;
        if end > self.windows.ecam_size {
            return None;
        }
        let register = (offset & 0xfff) as usize;
        if register + len > 0x1000 {
            return None;
        }
        let bus = ((offset >> 20) & 0xff) as u8;
        let device = ((offset >> 15) & 0x1f) as u8;
        let function = ((offset >> 12) & 0x07) as u8;
        Some(((bus, device, function), register))
    }

    /// Handle an ECAM (MMCONFIG) read; returns false outside the window.
    pub fn ecam_read(&mut self, addr: u64, data: &mut [u8]) -> bool {
        let Some((bdf, register)) = self.decode_ecam(addr, data.len()) else {
            return false;
        };
        tracing::debug!(
            target: "rhetsim::pci",
            bdf = ?bdf,
            register,
            size = data.len(),
            "pci ecam read"
        );
        let mut offset = 0;
        while offset < data.len() {
            let size = (data.len() - offset).min(4);
            let direct = self
                .device(bdf)
                .map(|dev| dev.config_read(register + offset, size));
            let value = match direct {
                Some(value) => value,
                None => self.sriov_vf(bdf).map_or(0xffff_ffff, |(pf, index)| {
                    pf.sriov_vf_config_read(index, register + offset, size)
                }),
            };
            for (index, byte) in data[offset..offset + size].iter_mut().enumerate() {
                *byte = (value >> (8 * index.min(3))) as u8;
            }
            offset += size;
        }
        tracing::debug!(target: "rhetsim::pci", data = ?data, "pci ecam read result");
        true
    }

    /// Handle an ECAM (MMCONFIG) write; returns false outside the window.
    pub fn ecam_write(&mut self, addr: u64, data: &[u8]) -> bool {
        let Some((bdf, register)) = self.decode_ecam(addr, data.len()) else {
            return false;
        };
        tracing::debug!(
            target: "rhetsim::pci",
            bdf = ?bdf,
            register,
            data = ?data,
            "pci ecam write"
        );
        let mut offset = 0;
        while offset < data.len() {
            let size = (data.len() - offset).min(4);
            let mut value = 0u32;
            for (index, byte) in data[offset..offset + size].iter().enumerate() {
                value |= (*byte as u32) << (8 * index.min(3));
            }
            let mut handled = false;
            if bdf.0 == 0 && bdf.2 == 0 {
                if let Some(port_index) = self.root_port_index_by_device(bdf.1) {
                    if self.root_ports[port_index].slot.is_some()
                        && self.write_slot_register(port_index, register + offset, size, value)
                    {
                        handled = true;
                    }
                }
            }
            if !handled {
                if let Some(dev) = self.device(bdf) {
                    dev.config_write(register + offset, size, value);
                    handled = true;
                }
            }
            if !handled {
                if let Some((pf, index)) = self.sriov_vf(bdf) {
                    pf.sriov_vf_config_write(index, register + offset, size, value);
                }
            }
            if bdf.0 != 0 {
                self.enforce_bar_windows(bdf, register + offset, size);
            }
            offset += size;
        }
        true
    }

    /// Handle a legacy config-space I/O read.
    ///
    /// Mechanism #1 exposes the address register at CF8h-CFBh and the data
    /// register at CFCh-CFFh. Partial-width accesses are byte-lane accurate in
    /// both windows; writes to CF8h-CFBh update only the addressed address
    /// bytes and clear reserved bits.
    pub fn io_read(&mut self, port: u16, data: &mut [u8]) -> bool {
        if !(0xcf8..=0xcff).contains(&port) || usize::from(port).saturating_add(data.len()) > 0xd00
        {
            return false;
        }
        if data.is_empty() {
            return true;
        }
        tracing::debug!(
            target: "rhetsim::pci",
            port,
            size = data.len(),
            address = self.config_address,
            "pci io read"
        );
        let mut offset = 0usize;
        while offset < data.len() {
            let current = usize::from(port) + offset;
            if current < 0xcfc {
                let len = (data.len() - offset).min(0xcfc - current);
                let start = current - 0xcf8;
                let address = self.config_address.to_le_bytes();
                data[offset..offset + len].copy_from_slice(&address[start..start + len]);
                offset += len;
                continue;
            }
            let len = data.len() - offset;
            let Some((bus, device, function, register)) = self.decode_address() else {
                data[offset..offset + len].fill(0xff);
                offset += len;
                continue;
            };
            let config_offset = register + (current - 0xcfc);
            let bdf = (bus, device, function);
            let value = if let Some(dev) = self.device(bdf) {
                dev.config_read(config_offset, len)
            } else if let Some((pf, index)) = self.sriov_vf(bdf) {
                pf.sriov_vf_config_read(index, config_offset, len)
            } else {
                0xffff_ffff
            };
            for (index, byte) in data[offset..offset + len].iter_mut().enumerate() {
                *byte = (value >> (8 * index.min(3))) as u8;
            }
            offset += len;
        }
        tracing::debug!(target: "rhetsim::pci", data = ?data, "pci io read result");
        true
    }

    /// Handle a legacy config-space I/O write.
    pub fn io_write(&mut self, port: u16, data: &[u8]) -> bool {
        if !(0xcf8..=0xcff).contains(&port) || usize::from(port).saturating_add(data.len()) > 0xd00
        {
            return false;
        }
        if data.is_empty() {
            return true;
        }
        tracing::debug!(
            target: "rhetsim::pci",
            port,
            data = ?data,
            "pci io write"
        );
        const ADDRESS_MASK: u32 = 0x80ff_fffc;
        let mut offset = 0usize;
        while offset < data.len() {
            let current = usize::from(port) + offset;
            if current < 0xcfc {
                let len = (data.len() - offset).min(0xcfc - current);
                let start = current - 0xcf8;
                for index in 0..len {
                    let shift = 8 * (start + index);
                    let mask = 0xffu32 << shift;
                    let byte = u32::from(data[offset + index]);
                    self.config_address = (self.config_address & !mask) | (byte << shift);
                }
                self.config_address &= ADDRESS_MASK;
                tracing::debug!(
                    target: "rhetsim::pci",
                    address = self.config_address,
                    "pci config address"
                );
                offset += len;
                continue;
            }
            let len = data.len() - offset;
            if let Some((bus, device, function, register)) = self.decode_address() {
                let mut value = 0u32;
                for (index, byte) in data[offset..offset + len].iter().enumerate() {
                    value |= u32::from(*byte) << (8 * index.min(3));
                }
                let config_offset = register + (current - 0xcfc);
                let bdf = (bus, device, function);
                let mut handled = false;
                if bdf.0 == 0 && bdf.2 == 0 {
                    if let Some(port_index) = self.root_port_index_by_device(bdf.1) {
                        if self.root_ports[port_index].slot.is_some()
                            && self.write_slot_register(port_index, config_offset, len, value)
                        {
                            handled = true;
                        }
                    }
                }
                if !handled {
                    if let Some(dev) = self.device(bdf) {
                        dev.config_write(config_offset, len, value);
                    } else if let Some((pf, index)) = self.sriov_vf(bdf) {
                        pf.sriov_vf_config_write(index, config_offset, len, value);
                    }
                }
                if bdf.0 != 0 {
                    self.enforce_bar_windows(bdf, config_offset, len);
                }
            }
            offset += len;
        }
        true
    }

    pub fn mmio_read(&mut self, addr: u64, data: &mut [u8]) -> bool {
        if self.ecam_read(addr, data) {
            return true;
        }
        for port in &mut self.root_ports {
            if !Self::port_visible(port) {
                continue;
            }
            for endpoint in port.functions.iter_mut().flatten() {
                // PCI COMMAND.MEMORY_ENABLE (bit 1) gates BAR decode.
                if endpoint.config_read(0x04, 2) & 0x2 == 0 {
                    continue;
                }
                if let Some((base, size)) = endpoint.bar0() {
                    if base != 0 {
                        if let Some(offset) = addr.checked_sub(base) {
                            if offset
                                .checked_add(data.len() as u64)
                                .is_some_and(|end| end <= size)
                            {
                                return endpoint.mmio_read(offset, data);
                            }
                        }
                    }
                }
            }
        }
        for port in &mut self.root_ports {
            if !Self::port_visible(port) {
                continue;
            }
            for endpoint in port.functions.iter_mut().flatten() {
                for index in 0..MAX_VFS {
                    let aperture = endpoint.sriov_vf_bar0(index);
                    if let Some((base, size)) = aperture {
                        if base != 0 && endpoint.sriov_vf_config_read(index, 0x04, 2) & 0x2 != 0 {
                            if let Some(offset) = addr.checked_sub(base) {
                                if offset
                                    .checked_add(data.len() as u64)
                                    .is_some_and(|end| end <= size)
                                {
                                    return endpoint.sriov_vf_mmio_read(index, offset, data);
                                }
                            }
                        }
                    }
                }
            }
        }
        false
    }

    pub fn mmio_write(&mut self, addr: u64, data: &[u8]) -> bool {
        if self.ecam_write(addr, data) {
            return true;
        }
        for port in &mut self.root_ports {
            if !Self::port_visible(port) {
                continue;
            }
            for endpoint in port.functions.iter_mut().flatten() {
                if endpoint.config_read(0x04, 2) & 0x2 == 0 {
                    continue;
                }
                if let Some((base, size)) = endpoint.bar0() {
                    if base != 0 {
                        if let Some(offset) = addr.checked_sub(base) {
                            if offset
                                .checked_add(data.len() as u64)
                                .is_some_and(|end| end <= size)
                            {
                                return endpoint.mmio_write(offset, data);
                            }
                        }
                    }
                }
            }
        }
        for port in &mut self.root_ports {
            if !Self::port_visible(port) {
                continue;
            }
            for endpoint in port.functions.iter_mut().flatten() {
                for index in 0..MAX_VFS {
                    let aperture = endpoint.sriov_vf_bar0(index);
                    if let Some((base, size)) = aperture {
                        if base != 0 && endpoint.sriov_vf_config_read(index, 0x04, 2) & 0x2 != 0 {
                            if let Some(offset) = addr.checked_sub(base) {
                                if offset
                                    .checked_add(data.len() as u64)
                                    .is_some_and(|end| end <= size)
                                {
                                    return endpoint.sriov_vf_mmio_write(index, offset, data);
                                }
                            }
                        }
                    }
                }
            }
        }
        false
    }

    /// Poll every function for host-side receive data.
    pub fn poll_rx(&mut self) {
        for port in &mut self.root_ports {
            if !Self::port_visible(port) {
                continue;
            }
            for endpoint in port.functions.iter_mut().flatten() {
                endpoint.poll_rx();
            }
        }
    }

    pub fn lock_error() -> RhetError {
        RhetError::Internal("PCI bus lock poisoned".into())
    }
}

struct HostBridge {
    bdf: (u8, u8, u8),
    config: PciConfig,
}

/// ICH9 LPC bridge at 00:1f.0 (Q35 platform).
///
/// Firmware such as OVMF reads the ACPI PM base from PMBASE (config 0x40)
/// while bringing up the platform; with no LPC device the read returns
/// 0xffffffff and the firmware computes an invalid port and spins.
fn x86_lpc_config() -> PciConfig {
    let mut config = PciConfig::new(0x8086, 0x2918, 0x02, 0x0006_0100, 0);
    config.data_mut()[0x0e] = 0x80; // multifunction device
    config.data_mut()[0x40..0x42].copy_from_slice(&0x0600u16.to_le_bytes());
    config.data_mut()[0x44] = 0x10; // ACPI_CNTL: ACPI enable
    config
}

impl PciFunction for HostBridge {
    fn bdf(&self) -> (u8, u8, u8) {
        self.bdf
    }

    fn config_read(&mut self, offset: usize, size: usize) -> u32 {
        self.config.read(offset, size)
    }

    fn config_write(&mut self, offset: usize, size: usize, value: u32) {
        self.config.write(offset, size, value);
    }

    fn bar0(&self) -> Option<(u64, u64)> {
        None
    }

    fn mmio_read(&mut self, _offset: u64, _data: &mut [u8]) -> bool {
        false
    }

    fn mmio_write(&mut self, _offset: u64, _data: &[u8]) -> bool {
        false
    }
}

/// ECAM (MMCONFIG) memory window backed by a shared [`PciHost`].
pub struct PciEcamTarget {
    /// Shared host bridge.
    pub pci: std::sync::Arc<std::sync::Mutex<PciHost>>,
    /// Window base address.
    pub base: u64,
    /// Window size.
    pub size: u64,
}

fn mem_access_len(size: rhetsim_core::mem::MemAccessSize) -> RhetResult<usize> {
    use rhetsim_core::mem::MemAccessSize;
    match size {
        MemAccessSize::U8 => Ok(1),
        MemAccessSize::U16 => Ok(2),
        MemAccessSize::U32 => Ok(4),
        MemAccessSize::U64 => Ok(8),
        MemAccessSize::U128 => Err(RhetError::InvalidAccessSize(16)),
    }
}

impl rhetsim_core::mem::MemTarget for PciEcamTarget {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn read(&self, offset: u64, size: rhetsim_core::mem::MemAccessSize) -> RhetResult<u64> {
        let len = mem_access_len(size)?;
        let mut data = [0u8; 8];
        let addr = self.base + offset;
        let mut pci = self.pci.lock_or_recover();
        if !pci.ecam_read(addr, &mut data[..len]) {
            return Err(RhetError::AddressNotMapped(addr));
        }
        Ok(u64::from_le_bytes(data))
    }
    fn write(
        &self,
        offset: u64,
        size: rhetsim_core::mem::MemAccessSize,
        value: u64,
    ) -> RhetResult<()> {
        let len = mem_access_len(size)?;
        let bytes = value.to_le_bytes();
        let addr = self.base + offset;
        let mut pci = self.pci.lock_or_recover();
        if !pci.ecam_write(addr, &bytes[..len]) {
            return Err(RhetError::AddressNotMapped(addr));
        }
        Ok(())
    }
}

/// PCI MMIO window that routes BAR accesses to attached functions.
pub struct PciMmioTarget {
    /// Shared host bridge.
    pub pci: std::sync::Arc<std::sync::Mutex<PciHost>>,
    /// Window base address.
    pub base: u64,
    /// Window size.
    pub size: u64,
}

impl rhetsim_core::mem::MemTarget for PciMmioTarget {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn read(&self, offset: u64, size: rhetsim_core::mem::MemAccessSize) -> RhetResult<u64> {
        let len = mem_access_len(size)?;
        let mut data = [0u8; 8];
        let addr = self.base + offset;
        let mut pci = self.pci.lock_or_recover();
        if !pci.mmio_read(addr, &mut data[..len]) {
            return Err(RhetError::AddressNotMapped(addr));
        }
        Ok(u64::from_le_bytes(data))
    }
    fn write(
        &self,
        offset: u64,
        size: rhetsim_core::mem::MemAccessSize,
        value: u64,
    ) -> RhetResult<()> {
        let len = mem_access_len(size)?;
        let bytes = value.to_le_bytes();
        let addr = self.base + offset;
        let mut pci = self.pci.lock_or_recover();
        if !pci.mmio_write(addr, &bytes[..len]) {
            return Err(RhetError::AddressNotMapped(addr));
        }
        Ok(())
    }
}
