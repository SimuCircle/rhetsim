//! Component class for the PCI host bridge and its ECAM/MMIO windows.

use crate::PciHost;
use rhetsim_component::rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_component::rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_component::rhetsim_core::pio::IoPortDevice;
use rhetsim_component::rhetsim_core::service::{find_any_pio_host, find_pio_host, SharedServices};
use rhetsim_component::rhetsim_core::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_component::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use std::any::Any;
use std::sync::{Arc, Mutex};

/// Canonical manifest kind of the PCI host bridge.
pub const KIND: &str = "rhetsim-bus-pci";
/// QEMU virt/riscv PCI ECAM default base.
pub const DEFAULT_ECAM_BASE: u64 = 0x3000_0000;
/// Default ECAM window size (256 buses).
pub const DEFAULT_ECAM_SIZE: u64 = 0x0100_0000;
/// Default PCI MMIO window base.
pub const DEFAULT_MMIO_BASE: u64 = 0x4000_0000;
/// Default PCI MMIO window size.
pub const DEFAULT_MMIO_SIZE: u64 = 0x4000_0000;

/// Typed manifest configuration for the PCI host bridge.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_component::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_pci_host_config")]
pub struct PciHostConfig {
    /// ECAM config-space window base.
    #[serde(default = "default_ecam_base")]
    pub ecam_base: u64,
    /// ECAM config-space window size.
    #[serde(default = "default_ecam_size")]
    pub ecam_size: u64,
    /// PCI MMIO window base.
    #[serde(default = "default_mmio_base")]
    pub mmio_base: u64,
    /// PCI MMIO window size.
    #[serde(default = "default_mmio_size")]
    pub mmio_size: u64,
    /// Optional machine-host unit id; when set, publish this host for the
    /// machine core and attach the legacy CF8/CFC config ports to its PIO bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

impl Default for PciHostConfig {
    fn default() -> Self {
        Self {
            ecam_base: DEFAULT_ECAM_BASE,
            ecam_size: DEFAULT_ECAM_SIZE,
            mmio_base: DEFAULT_MMIO_BASE,
            mmio_size: DEFAULT_MMIO_SIZE,
            host: None,
        }
    }
}

fn default_ecam_base() -> u64 {
    DEFAULT_ECAM_BASE
}
fn default_ecam_size() -> u64 {
    DEFAULT_ECAM_SIZE
}
fn default_mmio_base() -> u64 {
    DEFAULT_MMIO_BASE
}
fn default_mmio_size() -> u64 {
    DEFAULT_MMIO_SIZE
}

fn validate_pci_host_config(config: &PciHostConfig) -> Result<(), String> {
    if config.ecam_size == 0 || config.mmio_size == 0 {
        return Err("PCI ECAM and MMIO windows must be non-zero".to_string());
    }
    let ecam_end = config
        .ecam_base
        .checked_add(config.ecam_size)
        .ok_or_else(|| "PCI ECAM window overflows u64".to_string())?;
    let mmio_end = config
        .mmio_base
        .checked_add(config.mmio_size)
        .ok_or_else(|| "PCI MMIO window overflows u64".to_string())?;
    if config.ecam_base < mmio_end && config.mmio_base < ecam_end {
        return Err("PCI ECAM and MMIO windows overlap".to_string());
    }
    Ok(())
}

/// Catalog-built PCI host bridge unit.
pub struct PciHostUnit {
    id: UnitId,
    host: Arc<Mutex<PciHost>>,
    base: u64,
    size: u64,
    ecam_base: u64,
    ecam_size: u64,
    mmio_base: u64,
    mmio_size: u64,
    host_id: Option<String>,
    services: SharedServices,
}

impl PciHostUnit {
    /// Build a host unit with the configured windows.
    pub fn new(id: &str, config: &PciHostConfig) -> Self {
        let ecam_end = config.ecam_base + config.ecam_size;
        let mmio_end = config.mmio_base + config.mmio_size;
        let base = config.ecam_base.min(config.mmio_base);
        let size = ecam_end.max(mmio_end) - base;
        let host = Arc::new(Mutex::new(PciHost::with_ecam_base(config.ecam_base)));
        Self {
            id: UnitId::new(id),
            host,
            base,
            size,
            ecam_base: config.ecam_base,
            ecam_size: config.ecam_size,
            mmio_base: config.mmio_base,
            mmio_size: config.mmio_size,
            host_id: None,
            services: SharedServices::default(),
        }
    }

    /// Publish this PCI host for a machine core and optionally name the host.
    fn attach_machine_host(
        &mut self,
        host_id: Option<String>,
        services: SharedServices,
    ) -> OmniResult<()> {
        rhetsim_pci::publish_pci_host(&services, self.id.as_str(), Arc::clone(&self.host))?;
        if let Some(host_id) = host_id {
            rhetsim_pci::publish_pci_host(&services, &host_id, Arc::clone(&self.host))?;
            self.host_id = Some(host_id);
        }
        self.services = services;
        Ok(())
    }

    /// Shared host handle for boot slot services.
    pub fn host(&self) -> Arc<Mutex<PciHost>> {
        Arc::clone(&self.host)
    }

    fn access_len(size: MemAccessSize) -> OmniResult<usize> {
        match size {
            MemAccessSize::U8 => Ok(1),
            MemAccessSize::U16 => Ok(2),
            MemAccessSize::U32 => Ok(4),
            MemAccessSize::U64 => Ok(8),
            MemAccessSize::U128 => Err(OmniError::InvalidAccessSize(16)),
        }
    }
}

impl Unit for PciHostUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self)
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        let host = match &self.host_id {
            Some(host_id) => Some(find_pio_host(&self.services, host_id).ok_or_else(|| {
                OmniError::InvalidConfig(format!(
                    "PCI host '{}': machine host '{}' does not expose a PIO host",
                    self.id, host_id
                ))
            })?),
            None => find_any_pio_host(&self.services),
        };
        if let Some(host) = host {
            host.attach_pio(
                0xcf8,
                8,
                Arc::new(PciConfigIo {
                    host: Arc::clone(&self.host),
                }),
            )?;
        }
        Ok(())
    }

    fn reset(&mut self) -> OmniResult<()> {
        Ok(())
    }

    fn poll_host(&self) {
        if let Ok(mut host) = self.host.lock() {
            host.poll_rx();
        }
    }

    fn needs_host_poll(&self) -> bool {
        true
    }

    fn shared_handle(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        Some(Arc::clone(&self.host) as Arc<dyn Any + Send + Sync>)
    }
}

impl MemTarget for PciHostUnit {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let len = Self::access_len(size)?;
        let addr = self.base + offset;
        let mut data = [0u8; 8];
        let mut host = self
            .host
            .lock()
            .map_err(|_| OmniError::Internal("PCI host lock poisoned".into()))?;
        let ok = if (self.ecam_base..self.ecam_base + self.ecam_size).contains(&addr) {
            host.ecam_read(addr, &mut data[..len])
        } else if (self.mmio_base..self.mmio_base + self.mmio_size).contains(&addr) {
            host.mmio_read(addr, &mut data[..len])
        } else {
            return Err(OmniError::AddressNotMapped(addr));
        };
        if !ok {
            return Err(OmniError::AddressNotMapped(addr));
        }
        Ok(u64::from_le_bytes(data))
    }

    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> OmniResult<()> {
        let len = Self::access_len(size)?;
        let addr = self.base + offset;
        let bytes = value.to_le_bytes();
        let mut host = self
            .host
            .lock()
            .map_err(|_| OmniError::Internal("PCI host lock poisoned".into()))?;
        let ok = if (self.ecam_base..self.ecam_base + self.ecam_size).contains(&addr) {
            host.ecam_write(addr, &bytes[..len])
        } else if (self.mmio_base..self.mmio_base + self.mmio_size).contains(&addr) {
            host.mmio_write(addr, &bytes[..len])
        } else {
            return Err(OmniError::AddressNotMapped(addr));
        };
        if !ok {
            return Err(OmniError::AddressNotMapped(addr));
        }
        Ok(())
    }
}

/// Legacy PCI config mechanism #1 decoder on ports 0xCF8-0xCFF.
struct PciConfigIo {
    host: Arc<Mutex<PciHost>>,
}

impl IoPortDevice for PciConfigIo {
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool {
        match self.host.lock() {
            Ok(mut host) => host.io_read(port, data),
            Err(_) => false,
        }
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        // Port 0xCF9 is also the ACPI FADT reset register; a byte write there
        // belongs to the reset device, while dword config-address writes at
        // 0xCF8 still go to the PCI host.
        if port == 0xcf9 && data.len() == 1 {
            return false;
        }
        match self.host.lock() {
            Ok(mut host) => host.io_write(port, data),
            Err(_) => false,
        }
    }
}

/// Component class metadata and factory for the PCI host bridge.
pub fn pci_host_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(KIND, ComponentCategory::Bus)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE)
        .roles(&[ComponentRole::MmioDevice])
        .config::<PciHostConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<PciHostConfig>()?;
            let mut unit = PciHostUnit::new(ctx.id.as_str(), &config);
            unit.attach_machine_host(config.host, ctx.services.clone())?;
            Ok(Box::new(unit))
        })
        .build()
}

rhetsim_component::register_component!(pci_host_class, PCI_HOST_CLASS_REGISTRATION);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_ecam_and_mmio_windows() {
        let unit = PciHostUnit::new("pci0", &PciHostConfig::default());
        assert_eq!(unit.base(), DEFAULT_ECAM_BASE);
        assert_eq!(
            unit.size(),
            DEFAULT_MMIO_BASE + DEFAULT_MMIO_SIZE - DEFAULT_ECAM_BASE
        );
        // Offset 0 is the host bridge's ECAM config header (vendor 0x8086).
        let header = unit.read(0, MemAccessSize::U32).expect("ecam read");
        assert_eq!(header & 0xffff, 0x8086);
    }

    #[test]
    fn rejects_overlapping_windows() {
        let class = pci_host_class().expect("PCI host class");
        assert!(class
            .validate_config_value(&serde_json::json!({
                "ecam_base": 0x3000_0000u64,
                "ecam_size": 0x0100_0000u64,
                "mmio_base": 0x3000_1000u64,
                "mmio_size": 0x1000u64,
            }))
            .is_err());
    }
}
