//! PCIe root-port hotplug slot state and operations.

use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::irq::{IrqSink, MsiDesc, MsiSender};

use super::host::PciHostWindows;
use super::host::{
    PciHost, MAX_ROOT_PORTS, ROOT_PORT_DEVICES, ROOT_PORT_FIRST_BUS, ROOT_PORT_GSI_BASE,
};
use super::PciFunction;
use crate::MAX_VFS;

// PCIe capability offsets (relative to the capability at config 0x40).
const PCIE_CAP: usize = 0x40;
const PCIE_SLTCAP: usize = PCIE_CAP + 0x14;
const PCIE_SLTCTL: usize = PCIE_CAP + 0x18;
const PCIE_SLTSTA: usize = PCIE_CAP + 0x1a;

// Slot Capabilities advertised by a declared hotplug slot. NCCS means the
// port does not issue command-completed events; state changes are visible
// immediately in Slot Status.
const SLTCAP_ATTN_IND: u32 = 0x0000_0008;
const SLTCAP_PWR_IND: u32 = 0x0000_0010;
const SLTCAP_HOTPLUG_SURPRISE: u32 = 0x0000_0020;
const SLTCAP_HOTPLUG_CAPABLE: u32 = 0x0000_0040;
const SLTCAP_POWER_CONTROLLER: u32 = 0x0000_0002;
const SLTCAP_NO_COMMAND_COMPLETED: u32 = 0x0004_0000;

// Slot Control.
const SLTCTL_PDCE: u16 = 0x0008;
const SLTCTL_HPIE: u16 = 0x0020;
const SLTCTL_AIC: u16 = 0x00c0;
const SLTCTL_ATTN_IND_ON: u16 = 0x0040;
const SLTCTL_PIC: u16 = 0x0300;
const SLTCTL_PWR_IND_ON: u16 = 0x0100;
const SLTCTL_PWR_IND_OFF: u16 = 0x0300;
const SLTCTL_PCC: u16 = 0x0400;
const SLTCTL_DLLSCE: u16 = 0x1000;
const SLTCTL_ENABLE_MASK: u16 = 0x7fff & !(SLTCTL_AIC | SLTCTL_PIC | SLTCTL_PCC);

// Slot Status.
const SLTSTA_PDC: u16 = 0x0008;
const SLTSTA_PDS: u16 = 0x0040;
const SLTSTA_DLLSC: u16 = 0x0100;

/// Guest-visible state of a declared root-port hotplug slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciSlotState {
    /// Whether the slot was declared through [`PciHost::declare_slot`].
    pub declared: bool,
    /// Physical presence state.
    pub present: bool,
    /// Whether the slot is powered and its function config/BAR is visible.
    pub power_on: bool,
    /// Attention indicator state.
    pub attention: bool,
    /// Fixed MMIO window `(base, size)`, when declared.
    pub window: Option<(u64, u64)>,
    /// Whether guest-initiated power/attention writes are accepted.
    pub guest_requests: bool,
}

/// Mediated request produced by a guest write to Slot Control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestSlotAction {
    /// Guest requested slot power on.
    PowerOn,
    /// Guest requested slot power off.
    PowerOff,
    /// Guest requested an attention indicator state.
    Attention {
        /// Desired indicator state.
        asserted: bool,
    },
}

/// Guest request paired with the target endpoint BDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuestSlotRequest {
    /// Endpoint BDF of the slot.
    pub bdf: (u8, u8, u8),
    /// Requested action.
    pub action: GuestSlotAction,
    /// Whether the slot policy permits guest power/attention requests.
    pub allowed: bool,
}

/// Routes legacy endpoint INTx line operations to an [`IrqSink`].
pub struct IrqSinkMsiSender {
    /// Interrupt sink receiving the legacy INTx operations.
    pub sink: std::sync::Arc<dyn IrqSink>,
    /// Fixed IRQ line to drive instead of the descriptor vector, if any.
    pub fixed_irq: Option<u32>,
}

impl IrqSinkMsiSender {
    /// Build an MSI sender over `sink`, optionally pinning the target line.
    pub fn new(sink: std::sync::Arc<dyn IrqSink>, fixed_irq: Option<u32>) -> Self {
        Self { sink, fixed_irq }
    }
}

impl MsiSender for IrqSinkMsiSender {
    fn send_msi(&self, desc: &MsiDesc) -> RhetResult<()> {
        // Non-x86 platforms have no hardware MSI decoder: the message address
        // must lie in the platform MSI window and the data word carries the
        // target INTID/line. When the line is pinned (slot INTx), the data
        // word must name that same line. Delivery is an edge-style pulse.
        desc.validate_message()?;
        let irq = match self.fixed_irq {
            Some(irq) if desc.data == irq => irq,
            Some(irq) => {
                return Err(RhetError::InvalidConfig(format!(
                    "MSI data {:#x} does not match pinned IRQ line {irq}",
                    desc.data
                )));
            }
            None => desc.data,
        };
        if irq == 0 {
            return Err(RhetError::InvalidConfig(
                "MSI data must name a non-zero target IRQ".to_string(),
            ));
        }
        self.sink.pulse(irq)
    }

    fn set_irq_line(&self, gsi: u32, level: bool) -> RhetResult<()> {
        let irq = self.fixed_irq.unwrap_or(gsi);
        if level {
            self.sink.raise(irq)
        } else {
            self.sink.lower(irq)
        }
    }
}

/// A PCIe root port: a type-1 function with a PCIe capability.
pub(super) struct RootPortSlot {
    bdf: (u8, u8, u8),
    pub(super) present: bool,
    pub(super) power_on: bool,
    attention: bool,
    window: Option<(u64, u64)>,
    guest_requests: bool,
    control: u16,
    pdc: bool,
    dllsc: bool,
    requests: Vec<GuestSlotRequest>,
}

impl RootPortSlot {
    fn new(bdf: (u8, u8, u8), window: Option<(u64, u64)>, guest_requests: bool) -> Self {
        Self {
            bdf,
            present: false,
            power_on: false,
            attention: false,
            window,
            guest_requests,
            control: 0,
            pdc: false,
            dllsc: false,
            requests: Vec::new(),
        }
    }

    fn control_word(&self) -> u16 {
        let mut control = self.control;
        if !self.power_on {
            control |= SLTCTL_PCC;
        }
        let aic = if self.attention {
            SLTCTL_ATTN_IND_ON
        } else {
            SLTCTL_AIC
        };
        control = (control & !SLTCTL_AIC) | aic;
        let pic = if self.power_on {
            SLTCTL_PWR_IND_ON
        } else {
            SLTCTL_PWR_IND_OFF
        };
        control = (control & !SLTCTL_PIC) | pic;
        control
    }

    fn status_word(&self) -> u16 {
        let mut status = 0;
        if self.present {
            status |= SLTSTA_PDS;
        }
        if self.pdc {
            status |= SLTSTA_PDC;
        }
        if self.dllsc {
            status |= SLTSTA_DLLSC;
        }
        status
    }

    fn state(&self) -> PciSlotState {
        PciSlotState {
            declared: true,
            present: self.present,
            power_on: self.power_on,
            attention: self.attention,
            window: self.window,
            guest_requests: self.guest_requests,
        }
    }
}

pub(super) struct RootPort {
    pub(super) device: u8,
    /// Host-assigned secondary bus number; authoritative for routing.
    host_bus: u8,
    config: BridgeConfig,
    pub(super) functions: Vec<Option<Box<dyn PciFunction>>>,
    pub(super) slot: Option<RootPortSlot>,
}

impl RootPort {
    pub(super) fn new(index: usize, secondary: u8) -> Self {
        Self {
            device: ROOT_PORT_DEVICES[index],
            host_bus: secondary,
            config: BridgeConfig::new(index, secondary),
            functions: (0..8).map(|_| None).collect(),
            slot: None,
        }
    }

    fn enable_slot(
        &mut self,
        index: usize,
        bdf: (u8, u8, u8),
        window: Option<(u64, u64)>,
        guest_requests: bool,
    ) -> RhetResult<()> {
        if bdf.0 != self.host_bus {
            return Err(RhetError::InvalidConfig(format!(
                "slot endpoint BDF {:02x}:{:02x}.{} is not on root-port bus {}",
                bdf.0, bdf.1, bdf.2, self.host_bus
            )));
        }
        if self.slot.is_some() {
            return Err(RhetError::InvalidConfig(format!(
                "root port {index} already has a hotplug slot"
            )));
        }
        if self.functions.iter().any(Option::is_some) {
            return Err(RhetError::InvalidConfig(format!(
                "root port {index} already has an endpoint function"
            )));
        }
        self.slot = Some(RootPortSlot::new(bdf, window, guest_requests));
        let cap = SLTCAP_HOTPLUG_CAPABLE
            | SLTCAP_HOTPLUG_SURPRISE
            | SLTCAP_POWER_CONTROLLER
            | SLTCAP_ATTN_IND
            | SLTCAP_PWR_IND
            | SLTCAP_NO_COMMAND_COMPLETED
            | ((index as u32 + 1) << 19);
        self.config.data[PCIE_SLTCAP..PCIE_SLTCAP + 4].copy_from_slice(&cap.to_le_bytes());
        self.config.data[PCIE_SLTCAP + 4..PCIE_SLTCAP + 6].copy_from_slice(&0u16.to_le_bytes());
        self.config.data[PCIE_SLTCAP + 6..PCIE_SLTCAP + 8].copy_from_slice(&0u16.to_le_bytes());
        // PCIe Capabilities register bit 8 (config 0x43 bit 0): slot
        // implemented. linux pcie_cap_has_sltctl() checks this flag before
        // binding pciehp or exposing Slot Control/Status.
        self.config.data[PCIE_CAP + 3] |= 0x01;
        // Root-port hotplug uses INTB while downstream endpoint INTA (the
        // standard swizzle from device 0) uses INTA. Linux resolves the two
        // to separate interrupt-map entries so pciehp and virtio-pci do not
        // share a threaded INTx line.
        self.config.data[0x3d] = 0x02;
        Ok(())
    }

    fn config_bytes(&self) -> [u8; 256] {
        let mut data = self.config.data;
        if let Some(slot) = &self.slot {
            data[PCIE_SLTCTL..PCIE_SLTCTL + 2].copy_from_slice(&slot.control_word().to_le_bytes());
            data[PCIE_SLTSTA..PCIE_SLTSTA + 2].copy_from_slice(&slot.status_word().to_le_bytes());
            // Link Status (config 0x52): Data Link Layer Link Active follows
            // slot presence and power so pciehp sees link down/up transitions.
            let link_status = if slot.present && slot.power_on {
                0x2012u16
            } else {
                0
            };
            data[0x52..0x54].copy_from_slice(&link_status.to_le_bytes());
        }
        data
    }

    pub(super) fn secondary(&self) -> u8 {
        self.host_bus
    }
}

impl PciFunction for RootPort {
    fn bdf(&self) -> (u8, u8, u8) {
        (0, self.device, 0)
    }

    fn config_read(&mut self, offset: usize, size: usize) -> u32 {
        if self.slot.is_none() {
            return self.config.read(offset, size);
        }
        let data = self.config_bytes();
        let mut value = 0u32;
        for index in 0..size.min(4) {
            value |= u32::from(data.get(offset + index).copied().unwrap_or(0)) << (8 * index);
        }
        value
    }

    fn config_write(&mut self, offset: usize, size: usize, value: u32) {
        // Slot Control/Status writes are intercepted by PciHost; keep the
        // static config path for callers invoking the function directly.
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

struct BridgeConfig {
    data: [u8; 256],
}

impl BridgeConfig {
    fn new(index: usize, secondary: u8) -> Self {
        let mut data = [0u8; 256];
        data[0x00..0x02].copy_from_slice(&0x8086u16.to_le_bytes());
        data[0x02..0x04].copy_from_slice(&(0x2940u16 + 2 * index as u16).to_le_bytes());
        data[0x08] = 0x02; // revision
        data[0x09..0x0c].copy_from_slice(&[0x00, 0x04, 0x06]); // PCI-to-PCI bridge
        data[0x0e] = 0x01; // header type 1
        data[0x06] = 0x10; // status: capabilities list
        data[0x18] = 0; // primary bus
        data[0x19] = secondary;
        data[0x1a] = secondary; // subordinate bus
        data[0x34] = 0x40; // capability pointer
        data[0x3c] = ROOT_PORT_GSI_BASE.wrapping_add(index as u8);
        data[0x3d] = 0x01; // INTA#

        // PCIe capability: version 2, root port.
        data[0x40] = 0x10;
        data[0x41] = 0x00;
        data[0x42] = 0x42; // version 2 | root port << 4
        data[0x44..0x48].copy_from_slice(&0u32.to_le_bytes()); // device caps
        let link_caps = 0x12u32 | ((index as u32 + 1) << 24); // 5 GT/s, x1
        data[0x4c..0x50].copy_from_slice(&link_caps.to_le_bytes());
        // Link status: speed 2 (5 GT/s), width 1, DLL link active.
        data[0x52..0x54].copy_from_slice(&0x2012u16.to_le_bytes());
        Self { data }
    }

    fn read(&self, offset: usize, size: usize) -> u32 {
        let mut value = 0u32;
        for index in 0..size.min(4) {
            value |= u32::from(self.data.get(offset + index).copied().unwrap_or(0)) << (8 * index);
        }
        value
    }

    fn write(&mut self, offset: usize, size: usize, value: u32) {
        for index in 0..size.min(4) {
            let byte_offset = offset + index;
            if Self::is_writable(byte_offset) {
                self.data[byte_offset] = ((value >> (8 * index)) & 0xff) as u8;
            }
        }
    }

    fn is_writable(offset: usize) -> bool {
        // Root Status (PCIe capability + 0x20, config 0x60) is read-only in
        // this model. Its PME status bit is write-1-to-clear in hardware, but
        // there is no PME source, so a write must not set it: Linux clears it
        // by writing 1, and storing that write would leave a permanent
        // pending PME that the shared INTx handler reports as spurious.
        // Primary/secondary/subordinate bus numbers (0x18..=0x1a) are
        // host-assigned and immutable: guest renumbering must not move or
        // orphan endpoints behind a root port.
        matches!(
            offset,
            0x04..=0x05
                | 0x1c..=0x1f
                | 0x20..=0x2b
                | 0x3c
                | 0x3e..=0x3f
                | 0x48..=0x49
                | 0x50..=0x51
                | 0x58..=0x59
                | 0x5c..=0x5d
        )
    }
}

impl PciHost {
    /// Find the declared slot port matching an endpoint BDF.
    fn slot_port_index(&self, bdf: (u8, u8, u8)) -> Option<usize> {
        let (bus, device, function) = bdf;
        if bus == 0 || device != 0 || function > 7 {
            return None;
        }
        let index = usize::from(bus.checked_sub(ROOT_PORT_FIRST_BUS)?);
        if index >= MAX_ROOT_PORTS {
            return None;
        }
        self.root_ports
            .iter()
            .position(|port| port.slot.as_ref().is_some_and(|slot| slot.bdf == bdf))
    }

    /// Declare a root-port hotplug slot with a fixed endpoint BDF.
    ///
    /// The root port is created if necessary. The slot starts absent and
    /// powered off; `window` limits guest BAR assignment when present.
    pub fn declare_slot(
        &mut self,
        bdf: (u8, u8, u8),
        window: Option<(u64, u64)>,
        guest_requests: bool,
    ) -> RhetResult<()> {
        let (bus, device, function) = bdf;
        if bus == 0 || device != 0 || function > 7 {
            return Err(RhetError::InvalidConfig(format!(
                "invalid slot endpoint BDF {bus:02x}:{device:02x}.{function}"
            )));
        }
        let index = usize::from(bus - ROOT_PORT_FIRST_BUS);
        if index >= MAX_ROOT_PORTS {
            return Err(RhetError::InvalidConfig(format!(
                "slot bus {bus} exceeds {} root ports",
                MAX_ROOT_PORTS
            )));
        }
        if let Some(window) = window {
            if window.1 == 0 {
                return Err(RhetError::InvalidConfig(format!(
                    "slot {bus:02x}:{device:02x}.{function} MMIO window is zero"
                )));
            }
        }
        self.ensure_root_ports(index);
        self.root_ports[index].enable_slot(index, bdf, window, guest_requests)
    }

    /// Attach a function to a declared slot. Visibility is still gated by
    /// presence and power.
    pub fn bind_slot_function(
        &mut self,
        bdf: (u8, u8, u8),
        device: Box<dyn PciFunction>,
    ) -> RhetResult<()> {
        if device.bdf() != bdf {
            return Err(RhetError::InvalidConfig(format!(
                "slot function BDF {:02x}:{:02x}.{} does not match slot BDF {:02x}:{:02x}.{}",
                device.bdf().0,
                device.bdf().1,
                device.bdf().2,
                bdf.0,
                bdf.1,
                bdf.2
            )));
        }
        let Some(index) = self.slot_port_index(bdf) else {
            return Err(RhetError::InvalidConfig(format!(
                "no declared slot at {:02x}:{:02x}.{}",
                bdf.0, bdf.1, bdf.2
            )));
        };
        let port = &mut self.root_ports[index];
        let target = port
            .functions
            .get_mut(usize::from(bdf.2))
            .ok_or_else(|| RhetError::InvalidConfig("invalid slot function".into()))?;
        if target.is_some() {
            return Err(RhetError::InvalidConfig(format!(
                "PCIe slot function {:02x}:{:02x}.{} is already occupied",
                bdf.0, bdf.1, bdf.2
            )));
        }
        *target = Some(device);
        Ok(())
    }

    /// Detach a function from a declared slot before presence is removed.
    pub fn detach_slot_function(&mut self, bdf: (u8, u8, u8)) -> RhetResult<()> {
        let Some(index) = self.slot_port_index(bdf) else {
            return Err(RhetError::InvalidConfig(format!(
                "no declared slot at {:02x}:{:02x}.{}",
                bdf.0, bdf.1, bdf.2
            )));
        };
        let port = &mut self.root_ports[index];
        let Some(slot) = port.functions.get_mut(usize::from(bdf.2)) else {
            return Err(RhetError::InvalidConfig("invalid slot function".into()));
        };
        *slot = None;
        Ok(())
    }

    /// Set physical presence of a declared slot.
    pub fn set_slot_presence(&mut self, bdf: (u8, u8, u8), present: bool) -> RhetResult<()> {
        let Some(index) = self.slot_port_index(bdf) else {
            return Err(RhetError::InvalidConfig(format!(
                "no declared slot at {:02x}:{:02x}.{}",
                bdf.0, bdf.1, bdf.2
            )));
        };
        {
            let slot = self.root_ports[index].slot.as_mut().expect("slot port");
            if slot.present != present {
                slot.present = present;
                slot.pdc = true;
                if !present {
                    // Keep the slot power controller state until the guest
                    // (pciehp) removes the device and turns power off; config
                    // and BAR visibility are already gated by `present`.
                    slot.dllsc = true;
                }
            }
        }
        self.refresh_slot_irq(index);
        Ok(())
    }

    /// Set power of a declared slot. Power requires presence.
    pub fn set_slot_power(&mut self, bdf: (u8, u8, u8), on: bool) -> RhetResult<()> {
        let Some(index) = self.slot_port_index(bdf) else {
            return Err(RhetError::InvalidConfig(format!(
                "no declared slot at {:02x}:{:02x}.{}",
                bdf.0, bdf.1, bdf.2
            )));
        };
        {
            let slot = self.root_ports[index].slot.as_mut().expect("slot port");
            if on && !slot.present {
                return Err(RhetError::InvalidConfig(format!(
                    "slot {:02x}:{:02x}.{} is absent",
                    bdf.0, bdf.1, bdf.2
                )));
            }
            if slot.power_on != on {
                slot.power_on = on;
                slot.dllsc = true;
            }
        }
        self.refresh_slot_irq(index);
        Ok(())
    }

    /// Set attention indicator of a declared slot.
    pub fn set_slot_attention(&mut self, bdf: (u8, u8, u8), asserted: bool) -> RhetResult<()> {
        let Some(index) = self.slot_port_index(bdf) else {
            return Err(RhetError::InvalidConfig(format!(
                "no declared slot at {:02x}:{:02x}.{}",
                bdf.0, bdf.1, bdf.2
            )));
        };
        if let Some(slot) = self.root_ports[index].slot.as_mut() {
            slot.attention = asserted;
        }
        Ok(())
    }

    /// Current state of a declared slot.
    pub fn slot_state(&self, bdf: (u8, u8, u8)) -> Option<PciSlotState> {
        let index = self.slot_port_index(bdf)?;
        self.root_ports[index]
            .slot
            .as_ref()
            .map(RootPortSlot::state)
    }

    /// Drain guest power/attention requests queued by Slot Control writes.
    pub fn take_guest_slot_requests(&mut self) -> Vec<GuestSlotRequest> {
        let mut requests = Vec::new();
        for port in &mut self.root_ports {
            if let Some(slot) = port.slot.as_mut() {
                requests.append(&mut slot.requests);
            }
        }
        requests
    }

    /// Install the sink used for root-port hotplug INTx lines.
    pub fn set_root_port_irq_handler(&mut self, handler: Box<dyn FnMut(u8, bool) + Send>) {
        self.slot_irq_handler = Some(handler);
        for index in 0..self.root_ports.len() {
            let level = self.slot_irq_level(index);
            if level != self.slot_irq_levels[index] {
                self.slot_irq_levels[index] = level;
                let gsi = ROOT_PORT_GSI_BASE.wrapping_add(index as u8);
                if let Some(handler) = self.slot_irq_handler.as_mut() {
                    handler(gsi, level);
                }
            }
        }
    }

    /// Install the interrupt sink used by slot endpoint INTx lines.
    pub fn set_endpoint_irq_sink(&mut self, sink: std::sync::Arc<dyn IrqSink>) {
        self.endpoint_irq_sink = Some(sink);
    }

    /// MsiSender adapter for slot endpoints that routes INTx and MSI/MSI-X
    /// pulses to the sink installed by [`PciHost::set_endpoint_irq_sink`].
    pub fn endpoint_msi_sender(&self) -> Option<std::sync::Arc<dyn MsiSender>> {
        self.endpoint_msi_sender_for(None)
    }

    /// MsiSender adapter for a slot endpoint, optionally fixing the target
    /// IRQ line (the guest's Interrupt Line register holds a Linux virtual
    /// IRQ number, not the platform source). MSI data must encode the fixed
    /// line; unpinned senders route MSI data directly as the target line.
    pub fn endpoint_msi_sender_for(
        &self,
        fixed_irq: Option<u32>,
    ) -> Option<std::sync::Arc<dyn MsiSender>> {
        self.endpoint_irq_sink.as_ref().map(|sink| {
            std::sync::Arc::new(IrqSinkMsiSender {
                sink: std::sync::Arc::clone(sink),
                fixed_irq,
            }) as std::sync::Arc<dyn MsiSender>
        })
    }

    fn slot_irq_level(&self, index: usize) -> bool {
        let Some(slot) = self
            .root_ports
            .get(index)
            .and_then(|port| port.slot.as_ref())
        else {
            return false;
        };
        if slot.control & SLTCTL_HPIE == 0 {
            return false;
        }
        (slot.pdc && slot.control & SLTCTL_PDCE != 0)
            || (slot.dllsc && slot.control & SLTCTL_DLLSCE != 0)
    }

    fn refresh_slot_irq(&mut self, index: usize) {
        let level = self.slot_irq_level(index);
        if self.slot_irq_levels.get(index).copied() == Some(level) {
            return;
        }
        self.slot_irq_levels[index] = level;
        let gsi = ROOT_PORT_GSI_BASE.wrapping_add(index as u8);
        if let Some(handler) = self.slot_irq_handler.as_mut() {
            handler(gsi, level);
        }
    }

    /// Intercept Slot Control/Status writes on a root-port slot.
    pub(super) fn write_slot_register(
        &mut self,
        index: usize,
        register: usize,
        size: usize,
        value: u32,
    ) -> bool {
        let end = register.saturating_add(size);
        let control_range = PCIE_SLTCTL..PCIE_SLTCTL + 2;
        let status_range = PCIE_SLTSTA..PCIE_SLTSTA + 2;
        if end <= control_range.start
            || register >= status_range.end
            || (end <= status_range.start && register >= control_range.end)
        {
            return false;
        }
        let mut changed_control = false;
        let mut changed_status = false;
        {
            let Some(slot) = self.root_ports[index].slot.as_mut() else {
                return false;
            };
            // Overlay the written bytes onto the current computed words.
            let mut control = slot.control_word();
            let mut status_written = 0u16;
            for byte_index in 0..size.min(4) {
                let position = register + byte_index;
                let byte = ((value >> (8 * byte_index)) & 0xff) as u8;
                if control_range.contains(&position) {
                    let shift = (position - PCIE_SLTCTL) * 8;
                    control = (control & !(0xffu16 << shift)) | (u16::from(byte) << shift);
                    changed_control = true;
                } else if status_range.contains(&position) {
                    let shift = (position - PCIE_SLTSTA) * 8;
                    status_written |= u16::from(byte) << shift;
                    changed_status = true;
                }
            }
            if changed_control {
                let new_pcc = control & SLTCTL_PCC != 0;
                let new_attention = control & SLTCTL_AIC == SLTCTL_ATTN_IND_ON;
                slot.control = control & SLTCTL_ENABLE_MASK;
                let desired_power_on = !new_pcc;
                if slot.present {
                    // Queue guest writes even when slot policy disables
                    // guest requests so the platform can record an explicit
                    // denial instead of silently dropping the write.
                    if desired_power_on != slot.power_on {
                        let action = if desired_power_on {
                            GuestSlotAction::PowerOn
                        } else {
                            GuestSlotAction::PowerOff
                        };
                        let bdf = slot.bdf;
                        slot.requests.push(GuestSlotRequest {
                            bdf,
                            action,
                            allowed: slot.guest_requests,
                        });
                    }
                    if new_attention != slot.attention {
                        let bdf = slot.bdf;
                        slot.requests.push(GuestSlotRequest {
                            bdf,
                            action: GuestSlotAction::Attention {
                                asserted: new_attention,
                            },
                            allowed: slot.guest_requests,
                        });
                    }
                } else if !desired_power_on && slot.power_on {
                    // Guest cleanup after removal: accept power-off of an
                    // absent slot directly so pciehp's disable path completes.
                    slot.power_on = false;
                    slot.dllsc = true;
                }
            }
            if changed_status {
                if status_written & SLTSTA_PDC != 0 {
                    slot.pdc = false;
                }
                if status_written & SLTSTA_DLLSC != 0 {
                    slot.dllsc = false;
                }
            }
        }
        if changed_control || changed_status {
            self.refresh_slot_irq(index);
        }
        true
    }

    fn bar_in_window(base: u64, size: u64, window: (u64, u64)) -> bool {
        if base == 0 {
            return true;
        }
        let Some(end) = base.checked_add(size) else {
            return false;
        };
        let Some(window_end) = window.0.checked_add(window.1) else {
            return false;
        };
        base >= window.0 && end <= window_end
    }

    fn bar_allowed(
        windows: PciHostWindows,
        base: u64,
        size: u64,
        slot_window: Option<(u64, u64)>,
        is_64: bool,
    ) -> bool {
        if base == 0 {
            return true;
        }
        if let Some(window) = slot_window {
            return Self::bar_in_window(base, size, window);
        }
        if windows.mmio_size > 0
            && Self::bar_in_window(base, size, (windows.mmio_base, windows.mmio_size))
        {
            return true;
        }
        if is_64 {
            if let (Some(base64), Some(size64)) = (windows.mmio64_base, windows.mmio64_size) {
                if size64 > 0 && Self::bar_in_window(base, size, (base64, size64)) {
                    return true;
                }
            }
        }
        false
    }

    /// Reject BAR assignments outside a slot's declared MMIO window or the
    /// host bridge's MMIO windows. 64-bit BAR0 is validated at its high-dword
    /// commit point so the low/high pair is applied atomically.
    pub(super) fn enforce_bar_windows(
        &mut self,
        bdf: (u8, u8, u8),
        write_offset: usize,
        write_size: usize,
    ) {
        let (bus, device, function_index) = bdf;
        if bus == 0 || device != 0 {
            return;
        }
        let Some(index) = self
            .root_ports
            .iter()
            .position(|port| port.secondary() == bus)
        else {
            return;
        };
        let slot_window = self.root_ports[index]
            .slot
            .as_ref()
            .and_then(|slot| slot.window);
        let windows = self.windows();
        let Some(function) = self.root_ports[index]
            .functions
            .get_mut(usize::from(function_index))
            .and_then(Option::as_mut)
        else {
            return;
        };
        let overlaps = |start: usize, len: usize, at: usize, size: usize| {
            start < at + size && at < start + len
        };
        let is_64 = function.bar0_is_64();
        let touches_low = overlaps(write_offset, write_size, 0x10, 4);
        let touches_high = overlaps(write_offset, write_size, 0x14, 4);
        let validate_bar = if is_64 { touches_high } else { touches_low };
        if validate_bar {
            if let Some((base, size)) = function.bar0() {
                if !Self::bar_allowed(windows, base, size, slot_window, is_64) {
                    function.clear_bar0();
                }
            }
        }
        for vf in 0..MAX_VFS {
            let Some((base, size)) = function.sriov_vf_bar0(vf) else {
                continue;
            };
            if !Self::bar_allowed(windows, base, size, slot_window, true) {
                function.clear_sriov_vf_bar0();
                break;
            }
        }
    }
}

impl rhetsim_core::pci::PciSlotHost for PciHost {
    fn bind_slot_function(
        &mut self,
        bdf: (u8, u8, u8),
        device: Box<dyn PciFunction>,
    ) -> RhetResult<()> {
        PciHost::bind_slot_function(self, bdf, device)
    }

    fn detach_slot_function(&mut self, bdf: (u8, u8, u8)) -> RhetResult<()> {
        PciHost::detach_slot_function(self, bdf)
    }

    fn set_slot_presence(&mut self, bdf: (u8, u8, u8), present: bool) -> RhetResult<()> {
        PciHost::set_slot_presence(self, bdf, present)
    }

    fn set_slot_power(&mut self, bdf: (u8, u8, u8), on: bool) -> RhetResult<()> {
        PciHost::set_slot_power(self, bdf, on)
    }

    fn set_slot_attention(&mut self, bdf: (u8, u8, u8), asserted: bool) -> RhetResult<()> {
        PciHost::set_slot_attention(self, bdf, asserted)
    }

    fn slot_power_on(&self, bdf: (u8, u8, u8)) -> Option<bool> {
        PciHost::slot_state(self, bdf).map(|slot| slot.power_on)
    }

    fn endpoint_msi_sender_for(
        &self,
        fixed_irq: Option<u32>,
    ) -> Option<std::sync::Arc<dyn MsiSender>> {
        PciHost::endpoint_msi_sender_for(self, fixed_irq)
    }
}
