//! Slot-owned modern virtio-pci endpoint (A7.4a).
//!
//! The unit owns a shared [`VirtioPci`] device and exposes a [`SlotEndpoint`]
//! hook that attaches a thin `PciFunction` adapter to the container's
//! [`PciHost`] at the slot's fixed BDF. Guest visibility and power gating are
//! controlled by the root-port slot model.

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::rhetsim_core::irq::{MsiDesc, MsiSender};
use rhetsim_kit::unit::{
    unit_capabilities, QuiesceStatus, SlotBinding, SlotEndpoint, Unit, UnitCaps, UnitId,
    UnitPowerState,
};
use rhetsim_kit::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ModelDesc, ModelGuarantees,
};
use rhetsim_pci::{PciFunction, PciHost};
use rhetsim_virtio::{NullKicker, VirtioBackend, VirtioPci};
use rhetsim_virtio_blk::VirtioBlk;
use rhetsim_virtio_net::{NetBackendKind, VirtioNet};
use std::any::Any;
use std::sync::{Arc, Mutex};

/// Manifest kind of the slot-owned virtio-pci component.
pub const KIND: &str = "rhetsim-misc-hotplug-virtio-pci";

/// Device backend exposed by the slot-owned virtio-pci endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotVirtioDevice {
    /// virtio-blk over an in-memory disk.
    #[default]
    Blk,
    /// virtio-net with a null backend.
    Net,
}

fn default_disk_bytes() -> u64 {
    4096
}

/// Typed configuration for the slot-owned virtio-pci endpoint.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct VirtioPciSlotConfig {
    /// Backend device type.
    #[serde(default)]
    pub device: SlotVirtioDevice,
    /// In-memory disk size for the block backend.
    #[serde(default = "default_disk_bytes")]
    pub disk_bytes: u64,
}

impl Default for VirtioPciSlotConfig {
    fn default() -> Self {
        Self {
            device: SlotVirtioDevice::Blk,
            disk_bytes: default_disk_bytes(),
        }
    }
}

type SharedMsiSender = Arc<Mutex<Option<Arc<dyn MsiSender>>>>;

struct DeferredMsiSender {
    inner: SharedMsiSender,
}

impl MsiSender for DeferredMsiSender {
    fn send_msi(&self, desc: &MsiDesc) -> RhetResult<()> {
        let sender = self
            .inner
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(Arc::clone));
        match sender {
            Some(sender) => sender.send_msi(desc),
            None => Ok(()),
        }
    }

    fn set_irq_line(&self, gsi: u32, level: bool) -> RhetResult<()> {
        let sender = self
            .inner
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(Arc::clone));
        match sender {
            Some(sender) => sender.set_irq_line(gsi, level),
            None => Ok(()),
        }
    }
}

/// `PciFunction` adapter over the shared `VirtioPci` instance.
struct SharedVirtioPci {
    bdf: (u8, u8, u8),
    device: Arc<Mutex<VirtioPci>>,
}

impl SharedVirtioPci {
    fn with<T>(&self, f: impl FnOnce(&mut VirtioPci) -> T, default: T) -> T {
        match self.device.lock() {
            Ok(mut guard) => f(&mut guard),
            Err(_) => default,
        }
    }
}

impl PciFunction for SharedVirtioPci {
    fn bdf(&self) -> (u8, u8, u8) {
        self.bdf
    }

    fn config_read(&mut self, offset: usize, size: usize) -> u32 {
        self.with(|device| device.config_read(offset, size), 0xffff_ffff)
    }

    fn config_write(&mut self, offset: usize, size: usize, value: u32) {
        self.with(|device| device.config_write(offset, size, value), ());
    }

    fn bar0(&self) -> Option<(u64, u64)> {
        self.with(|device| device.bar0(), None)
    }

    fn mmio_read(&mut self, offset: u64, data: &mut [u8]) -> bool {
        self.with(|device| device.mmio_read(offset, data), false)
    }

    fn mmio_write(&mut self, offset: u64, data: &[u8]) -> bool {
        self.with(|device| device.mmio_write(offset, data), false)
    }

    fn poll_rx(&mut self) {
        self.with(|device| device.poll_rx(), ());
    }
}

/// Slot-owned virtio-pci endpoint unit.
pub struct HotplugVirtioPci {
    id: UnitId,
    device: Arc<Mutex<VirtioPci>>,
    msi: SharedMsiSender,
    attached: bool,
}

impl HotplugVirtioPci {
    fn bdf_from_binding(binding: &SlotBinding) -> RhetResult<(u8, u8, u8)> {
        binding.bdf.ok_or_else(|| {
            RhetError::InvalidConfig("virtio-pci slot requires a fixed endpoint BDF".into())
        })
    }
}

impl Unit for HotplugVirtioPci {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        KIND
    }

    fn quiesce(&mut self) -> QuiesceStatus {
        QuiesceStatus::Ready
    }

    fn set_power(&mut self, state: UnitPowerState) -> RhetResult<()> {
        if state == UnitPowerState::On || state == UnitPowerState::Off {
            if let Ok(mut device) = self.device.lock() {
                device.reset_slot();
            }
        }
        Ok(())
    }

    fn shutdown(&mut self) -> RhetResult<()> {
        if let Ok(mut device) = self.device.lock() {
            device.reset_slot();
        }
        Ok(())
    }
}

unit_capabilities! {
    HotplugVirtioPci {
        slot_endpoint: |this| {
            Some(this)
        },
    }
}

impl SlotEndpoint for HotplugVirtioPci {
    fn attach(&mut self, host: &mut dyn Any, binding: &SlotBinding) -> RhetResult<()> {
        if self.attached {
            return Ok(());
        }
        let bdf = Self::bdf_from_binding(binding)?;
        let pci = host
            .downcast_mut::<PciHost>()
            .ok_or(RhetError::NotSupported(
                "slot host is not a PCI host bridge",
            ))?;
        if let Some(line) = binding.intx.and_then(|line| u8::try_from(line).ok()) {
            if let Ok(mut device) = self.device.lock() {
                device.set_interrupt_line(line);
            }
        }
        pci.bind_slot_function(
            bdf,
            Box::new(SharedVirtioPci {
                bdf,
                device: Arc::clone(&self.device),
            }),
        )?;
        if let Some(sender) = pci.endpoint_msi_sender_for(binding.intx) {
            if let Ok(mut slot) = self.msi.lock() {
                *slot = Some(sender);
            }
        }
        pci.set_slot_presence(bdf, true)?;
        if pci.slot_state(bdf).is_some_and(|slot| slot.power_on) {
            pci.set_slot_power(bdf, false)?;
        }
        self.attached = true;
        Ok(())
    }

    fn detach(&mut self, host: &mut dyn Any, binding: &SlotBinding) -> RhetResult<()> {
        if !self.attached {
            return Ok(());
        }
        let bdf = Self::bdf_from_binding(binding)?;
        let pci = host
            .downcast_mut::<PciHost>()
            .ok_or(RhetError::NotSupported(
                "slot host is not a PCI host bridge",
            ))?;
        let detach = pci.detach_slot_function(bdf);
        let presence = pci.set_slot_presence(bdf, false);
        if let Ok(mut slot) = self.msi.lock() {
            *slot = None;
        }
        self.attached = false;
        detach?;
        presence?;
        Ok(())
    }

    fn set_power(&mut self, host: &mut dyn Any, binding: &SlotBinding, on: bool) -> RhetResult<()> {
        let bdf = Self::bdf_from_binding(binding)?;
        let pci = host
            .downcast_mut::<PciHost>()
            .ok_or(RhetError::NotSupported(
                "slot host is not a PCI host bridge",
            ))?;
        pci.set_slot_power(bdf, on)
    }

    fn set_attention(
        &mut self,
        host: &mut dyn Any,
        binding: &SlotBinding,
        asserted: bool,
    ) -> RhetResult<()> {
        let bdf = Self::bdf_from_binding(binding)?;
        let pci = host
            .downcast_mut::<PciHost>()
            .ok_or(RhetError::NotSupported(
                "slot host is not a PCI host bridge",
            ))?;
        pci.set_slot_attention(bdf, asserted)
    }
}

fn build_backend(config: &VirtioPciSlotConfig) -> RhetResult<Box<dyn VirtioBackend>> {
    match config.device {
        SlotVirtioDevice::Blk => {
            if config.disk_bytes == 0 || config.disk_bytes > 16 * 1024 * 1024 {
                return Err(RhetError::InvalidConfig(
                    "virtio-pci slot disk_bytes must be in 1..=16777216".into(),
                ));
            }
            Ok(Box::new(VirtioBlk::new(vec![
                0u8;
                config.disk_bytes as usize
            ])))
        }
        SlotVirtioDevice::Net => {
            let net = VirtioNet::with_kind(
                [0x52, 0x54, 0x00, 0x12, 0x34, 0x56],
                NetBackendKind::Null,
                Arc::new(NullKicker),
            )?;
            Ok(Box::new(net))
        }
    }
}

/// Component class metadata and factory for the slot-owned virtio-pci endpoint.
pub fn hotplug_virtio_pci_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(KIND, ComponentCategory::Misc)
        .version(env!("CARGO_PKG_VERSION"))
        .explicit_caps(UnitCaps::empty())
        .roles(&[ComponentRole::MmioDevice])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)
            .guarantees(ModelGuarantees::FUNCTIONAL)])
        .config::<VirtioPciSlotConfig>()
        .unit_factory(|ctx| {
            let config: VirtioPciSlotConfig = ctx.config()?;
            let backend = build_backend(&config)?;
            let mem: Arc<dyn GuestMem> = Arc::new(match &ctx.mem_bus {
                Some(bus) => rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::from_mem_bus(
                    Arc::clone(bus),
                    ctx.world,
                ),
                None => rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::empty(),
            });
            let msi: SharedMsiSender = Arc::new(Mutex::new(None));
            let device = VirtioPci::new(
                (0, 0, 0),
                backend,
                mem,
                Arc::new(DeferredMsiSender {
                    inner: Arc::clone(&msi),
                }),
            );
            Ok(Box::new(HotplugVirtioPci {
                id: ctx.id.clone(),
                device: Arc::new(Mutex::new(device)),
                msi,
                attached: false,
            }))
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_kit::registry::DomainPath;
    use rhetsim_kit::unit::RealizeCtx;
    use rhetsim_kit::ComponentBuildCtx;

    fn unit() -> Box<dyn Unit> {
        let class = hotplug_virtio_pci_class().expect("class");
        let id = UnitId::new("slot0");
        let domain = DomainPath::root();
        let value = serde_json::json!({});
        let ctx = ComponentBuildCtx {
            id: &id,
            domain: &domain,
            kind: KIND,
            config: &value,
            backend: Default::default(),
            timing: Default::default(),
            fidelity: FidelityLevel::Functional,
            manifest_dir: std::path::Path::new("."),
            boot: None,
            mem_bus: None,
            world: Default::default(),
            function_reset: None,
            clock: None,
            timeline: None,
            trace_sink: None,
            services: Default::default(),
        };
        let rhetsim_kit::ComponentFactory::Unit(factory) =
            class.factory_for(FidelityLevel::Functional)
        else {
            panic!("unit factory");
        };
        factory(&ctx).expect("build unit")
    }

    #[test]
    fn attaches_to_host_and_gates_config_on_power() {
        let mut device = unit();
        let mut irq = rhetsim_kit::bus::irq_bus::IrqRouter::new();
        let registry = rhetsim_kit::rhetsim_core::registry::UnitRegistry::new();
        let mut ctx = RealizeCtx {
            mem_bus: None,
            hart_id: None,
            initiator_id: 0,
            dma_ports: None,
            translation_domains: None,
            irq_domains: None,
            irq_router: &mut irq,
            registry: &registry,
            shared_providers: &[],
            shared_timers: &[],
            world: Default::default(),
        };
        device.realize(&mut ctx).expect("realize");

        let mut host = PciHost::with_ecam_base(0x3000_0000);
        let bdf = (1, 0, 0);
        host.declare_slot(bdf, Some((0x4000_0000, 0x4000)), true)
            .expect("declare");
        let binding = SlotBinding {
            bdf: Some(bdf),
            intx: Some(32),
            window: Some((0x4000_0000, 0x4000)),
            guest_requests: true,
        };
        device
            .capability_mut::<rhetsim_kit::unit::SlotEndpointCapability>()
            .expect("endpoint")
            .attach(&mut host, &binding)
            .expect("attach");
        let endpoint = 0x3000_0000 + (1 << 20);
        let mut data = [0u8; 4];
        // Present but powered off: hidden.
        assert!(host.ecam_read(endpoint, &mut data));
        assert_eq!(u32::from_le_bytes(data), 0xffff_ffff);
        device.set_power(UnitPowerState::On).expect("unit power on");
        device
            .capability_mut::<rhetsim_kit::unit::SlotEndpointCapability>()
            .expect("endpoint")
            .set_power(&mut host, &binding, true)
            .expect("power on");
        assert!(host.ecam_read(endpoint, &mut data));
        assert_eq!(u32::from_le_bytes(data) & 0xffff, 0x1af4);
        assert_eq!(u32::from_le_bytes(data) >> 16, 0x1040 + 2);
        // BAR assignment succeeds inside the slot window.
        assert!(host.ecam_write(endpoint + 0x10, &0x4000_0000u32.to_le_bytes()));
        assert!(host.ecam_read(endpoint + 0x10, &mut data));
        assert_eq!(u32::from_le_bytes(data) & !0xf, 0x4000_0000);
        // Power cycle resets guest-visible config and BAR assignment.
        device
            .set_power(UnitPowerState::Off)
            .expect("unit power off");
        device
            .capability_mut::<rhetsim_kit::unit::SlotEndpointCapability>()
            .expect("endpoint")
            .set_power(&mut host, &binding, false)
            .expect("power off");
        assert!(host.ecam_read(endpoint, &mut data));
        assert_eq!(u32::from_le_bytes(data), 0xffff_ffff);
        device.set_power(UnitPowerState::On).expect("unit power on");
        device
            .capability_mut::<rhetsim_kit::unit::SlotEndpointCapability>()
            .expect("endpoint")
            .set_power(&mut host, &binding, true)
            .expect("power on");
        assert!(host.ecam_read(endpoint, &mut data));
        assert_eq!(u32::from_le_bytes(data) & 0xffff, 0x1af4);
        assert!(host.ecam_read(endpoint + 0x10, &mut data));
        assert_eq!(u32::from_le_bytes(data) & !0xf, 0);
        device
            .capability_mut::<rhetsim_kit::unit::SlotEndpointCapability>()
            .expect("endpoint")
            .detach(&mut host, &binding)
            .expect("detach");
        assert!(host.ecam_read(endpoint, &mut data));
        assert_eq!(u32::from_le_bytes(data), 0xffff_ffff);
    }
}
