//! Component class for the PCI host bridge and its ECAM/MMIO windows.

use crate::PciHost;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::pio::IoPortDevice;
use rhetsim_kit::service::{find_any_pio_host, find_pio_host, SharedServices};
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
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
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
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
    /// Optional 64-bit prefetchable MMIO window base. Must be paired with
    /// `mmio64_size`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mmio64_base: Option<u64>,
    /// Optional 64-bit prefetchable MMIO window size. Must be paired with
    /// `mmio64_base`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mmio64_size: Option<u64>,
    /// Optional machine-host unit id; when set, publish this host for the
    /// machine core and attach the legacy CF8/CFC config ports to its PIO bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// First interrupt source used for root-port INTx lines in device-tree
    /// descriptions.
    #[serde(default = "default_intx_irq_base")]
    pub intx_irq_base: u32,
    /// Attach the Q35-style ICH9 LPC function at `00:1f.0` for x86 firmware.
    #[serde(default)]
    pub x86_lpc: bool,
}

impl Default for PciHostConfig {
    fn default() -> Self {
        Self {
            ecam_base: DEFAULT_ECAM_BASE,
            ecam_size: DEFAULT_ECAM_SIZE,
            mmio_base: DEFAULT_MMIO_BASE,
            mmio_size: DEFAULT_MMIO_SIZE,
            mmio64_base: None,
            mmio64_size: None,
            host: None,
            intx_irq_base: default_intx_irq_base(),
            x86_lpc: false,
        }
    }
}

fn default_intx_irq_base() -> u32 {
    32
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
    match (config.mmio64_base, config.mmio64_size) {
        (None, None) => {}
        (Some(base), Some(size)) => {
            if size == 0 {
                return Err("PCI 64-bit MMIO window must be non-zero".to_string());
            }
            let end = base
                .checked_add(size)
                .ok_or_else(|| "PCI 64-bit MMIO window overflows u64".to_string())?;
            if base < ecam_end && config.ecam_base < end {
                return Err("PCI 64-bit MMIO window overlaps the ECAM window".to_string());
            }
            if base < mmio_end && config.mmio_base < end {
                return Err("PCI 64-bit MMIO window overlaps the MMIO window".to_string());
            }
        }
        _ => {
            return Err("PCI mmio64_base and mmio64_size must be configured together".to_string());
        }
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
    mmio64_base: Option<u64>,
    mmio64_size: Option<u64>,
    host_id: Option<String>,
    services: SharedServices,
}

impl PciHostUnit {
    /// Build a host unit with the configured windows.
    pub fn new(id: &str, config: &PciHostConfig) -> Self {
        let ecam_end = config.ecam_base + config.ecam_size;
        let mmio_end = config.mmio_base + config.mmio_size;
        let mut base = config.ecam_base.min(config.mmio_base);
        let mut end = ecam_end.max(mmio_end);
        if let (Some(mmio64_base), Some(mmio64_size)) = (config.mmio64_base, config.mmio64_size) {
            base = base.min(mmio64_base);
            end = end.max(mmio64_base + mmio64_size);
        }
        let size = end - base;
        let mut pci_host = PciHost::with_ecam_base(config.ecam_base);
        pci_host.set_intx_irq_base(config.intx_irq_base);
        pci_host.set_windows(rhetsim_pci::PciHostWindows {
            ecam_base: config.ecam_base,
            ecam_size: config.ecam_size,
            mmio_base: config.mmio_base,
            mmio_size: config.mmio_size,
            mmio64_base: config.mmio64_base,
            mmio64_size: config.mmio64_size,
        });
        if config.x86_lpc {
            pci_host.enable_x86_lpc();
        }
        let host = Arc::new(Mutex::new(pci_host));
        Self {
            id: UnitId::new(id),
            host,
            base,
            size,
            ecam_base: config.ecam_base,
            ecam_size: config.ecam_size,
            mmio_base: config.mmio_base,
            mmio_size: config.mmio_size,
            mmio64_base: config.mmio64_base,
            mmio64_size: config.mmio64_size,
            host_id: None,
            services: SharedServices::default(),
        }
    }

    /// Publish this PCI host for a machine core and optionally name the host.
    fn attach_machine_host(
        &mut self,
        host_id: Option<String>,
        services: SharedServices,
    ) -> RhetResult<()> {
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

    fn is_mmio_addr(&self, addr: u64) -> bool {
        if (self.mmio_base..self.mmio_base + self.mmio_size).contains(&addr) {
            return true;
        }
        self.mmio64_base
            .zip(self.mmio64_size)
            .is_some_and(|(base, size)| (base..base + size).contains(&addr))
    }

    fn access_len(size: MemAccessSize) -> RhetResult<usize> {
        match size {
            MemAccessSize::U8 => Ok(1),
            MemAccessSize::U16 => Ok(2),
            MemAccessSize::U32 => Ok(4),
            MemAccessSize::U64 => Ok(8),
            MemAccessSize::U128 => Err(RhetError::InvalidAccessSize(16)),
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

    fn realize(&mut self, _ctx: &mut RealizeCtx) -> RhetResult<()> {
        let host = match &self.host_id {
            Some(host_id) => Some(find_pio_host(&self.services, host_id).ok_or_else(|| {
                RhetError::InvalidConfig(format!(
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

    fn reset(&mut self) -> RhetResult<()> {
        Ok(())
    }
}

impl rhetsim_kit::unit::HostPoll for PciHostUnit {
    fn poll_host(&self) {
        let mut host = self.host.lock_or_recover();
        host.poll_rx();
    }

    fn needs_host_poll(&self) -> bool {
        true
    }
}

unit_capabilities! {
    PciHostUnit {
        mem_target: |this| {
            Some(this)
        },
        shared<std::sync::Mutex<PciHost>>: |this| {
            Some(Arc::clone(&this.host))
        },
        host_poll: |this| {
            Some(this)
        },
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

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let len = Self::access_len(size)?;
        let addr = self.base + offset;
        let mut data = [0u8; 8];
        let mut host = self.host.lock_or_recover();
        let mmio = !(self.ecam_base..self.ecam_base + self.ecam_size).contains(&addr)
            && self.is_mmio_addr(addr);
        let ok = if (self.ecam_base..self.ecam_base + self.ecam_size).contains(&addr) {
            host.ecam_read(addr, &mut data[..len])
        } else if mmio {
            host.mmio_read(addr, &mut data[..len])
        } else {
            return Err(RhetError::AddressNotMapped(addr));
        };
        if !ok {
            if mmio {
                // An absent or powered-off PCIe function does not abort the
                // host access; reads return zero (for example virtio's
                // device_status reset poll).
                return Ok(u64::from_le_bytes(data));
            }
            return Err(RhetError::AddressNotMapped(addr));
        }
        Ok(u64::from_le_bytes(data))
    }

    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        let len = Self::access_len(size)?;
        let addr = self.base + offset;
        let bytes = value.to_le_bytes();
        let mut host = self.host.lock_or_recover();
        let mmio = !(self.ecam_base..self.ecam_base + self.ecam_size).contains(&addr)
            && self.is_mmio_addr(addr);
        let ok = if (self.ecam_base..self.ecam_base + self.ecam_size).contains(&addr) {
            host.ecam_write(addr, &bytes[..len])
        } else if mmio {
            host.mmio_write(addr, &bytes[..len])
        } else {
            return Err(RhetError::AddressNotMapped(addr));
        };
        if !ok {
            if mmio {
                // Writes to an absent or powered-off function are ignored.
                return Ok(());
            }
            return Err(RhetError::AddressNotMapped(addr));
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
        let mut host = self.host.lock_or_recover();
        host.io_read(port, data)
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        // Port 0xCF9 is also the ACPI FADT reset register; a byte write there
        // belongs to the reset device, while dword config-address writes at
        // 0xCF8 still go to the PCI host.
        if port == 0xcf9 && data.len() == 1 {
            return false;
        }
        let mut host = self.host.lock_or_recover();
        host.io_write(port, data)
    }
}

/// Component class metadata and factory for the PCI host bridge.
pub fn pci_host_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(KIND, ComponentCategory::Bus)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(
            rhetsim_kit::behavior::ComponentBehavior::new()
                .with_attach(rhetsim_kit::behavior::AttachRole::PciHost)
                .with_system_description(rhetsim_kit::system_desc::SystemDescriptionBehavior {
                    formats: crate::system_desc::behavior_formats(),
                    interrupt_spec: None,
                }),
        )
        .unit_caps::<PciHostUnit>()
        .roles(&[ComponentRole::MmioDevice, ComponentRole::SystemDescriber])
        .system_describer(crate::system_desc::describer)
        .config::<PciHostConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<PciHostConfig>()?;
            let mut unit = PciHostUnit::new(ctx.id.as_str(), &config);
            unit.attach_machine_host(config.host, ctx.services.clone())?;
            Ok(Box::new(unit))
        })
        .build()
}

rhetsim_kit::register_component!(pci_host_class, PCI_HOST_CLASS_REGISTRATION);
