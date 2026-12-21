//! virtio-rng device backend.
//!
//! The guest submits device-writable buffers and the device fills them from
//! the configured host entropy source (by default `/dev/urandom`).

use rhetsim_kit::class::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use rhetsim_virtio_api::host::{
    attach_generic_virtio_pci_bound, find_generic_pci_host, find_virtio_pci_host,
    generic_pci_msi_sender, VirtioPciAttach,
};
use rhetsim_virtio_api::{VirtioBackend, VirtioDesc, VIRTIO_F_VERSION_1};
use std::fs::File;
use std::io::Read;
use std::sync::Arc;

pub const VIRTQ_DESC_F_WRITE: u16 = 2;

/// Host entropy source used to fill guest buffers.
pub trait RngSource: Send {
    fn fill(&mut self, buf: &mut [u8]) -> RhetResult<()>;
}

/// Reads entropy from the host's `/dev/urandom`.
/// Guest-controllable per-descriptor cap (C4 hardening).
const MAX_DESC_LEN: usize = 1 << 20;

pub struct Urandom {
    file: File,
}

impl Urandom {
    pub fn new() -> RhetResult<Self> {
        let file = File::open("/dev/urandom")
            .map_err(|error| RhetError::Internal(format!("open /dev/urandom: {error}")))?;
        Ok(Self { file })
    }
}

impl RngSource for Urandom {
    fn fill(&mut self, buf: &mut [u8]) -> RhetResult<()> {
        self.file
            .read_exact(buf)
            .map_err(|error| RhetError::Internal(format!("read /dev/urandom: {error}")))
    }
}

/// virtio-rng (device ID 4, one queue, no config space fields).
pub struct VirtioRng {
    source: Box<dyn RngSource>,
}

impl VirtioRng {
    pub fn new() -> RhetResult<Self> {
        Ok(Self {
            source: Box::new(Urandom::new()?),
        })
    }

    pub fn with_source(source: Box<dyn RngSource>) -> Self {
        Self { source }
    }
}

impl VirtioBackend for VirtioRng {
    fn device_type(&self) -> u16 {
        4
    }

    fn class_code(&self) -> u32 {
        0x00_ff_00
    }

    fn features(&self) -> u64 {
        VIRTIO_F_VERSION_1
    }

    fn num_queues(&self) -> u16 {
        1
    }

    fn config_read(&self, _offset: u64) -> u8 {
        0
    }

    fn handle(
        &mut self,
        _queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> RhetResult<Option<u32>> {
        let mut written = 0u32;
        for desc in chain {
            if desc.flags & VIRTQ_DESC_F_WRITE == 0 {
                continue;
            }
            if desc.len as usize > MAX_DESC_LEN {
                return Err(RhetError::InvalidState(
                    "virtio-rng descriptor exceeds the 1MiB cap".to_string(),
                ));
            }
            let mut data = vec![0u8; desc.len as usize];
            self.source.fill(&mut data)?;
            mem.write_guest(desc.addr, &data)?;
            written = written.saturating_add(desc.len);
        }
        Ok(Some(written))
    }

    fn reset(&mut self) {}
}

/// Component class kind for a host-attached virtio-rng PCI function.
pub const VIRTIO_RNG_PCI_KIND: &str = "rhetsim-io-virtio-rng-pci";

/// Typed manifest configuration for a host-attached virtio-rng.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_virtio_rng_pci_config")]
pub struct VirtioRngPciConfig {
    /// Machine-core host unit id.
    pub host: String,
    /// Optional virtio-iommu unit id.
    #[serde(default)]
    pub iommu: Option<String>,
    /// Optional IrqDomain boundary id for MSI/MSI-X routing.
    #[serde(default)]
    pub irq_domain: Option<String>,
    /// Stream id used with `irq_domain` routes (defaults to 0).
    #[serde(default)]
    pub stream_id: Option<u32>,
}

fn validate_virtio_rng_pci_config(config: &VirtioRngPciConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("virtio-rng requires a non-empty host".to_string());
    }
    if config.iommu.as_deref().is_some_and(str::is_empty) {
        return Err("virtio-rng iommu must not be empty".to_string());
    }
    if config.irq_domain.as_deref().is_some_and(str::is_empty) {
        return Err("virtio-rng irq_domain must not be empty".to_string());
    }
    Ok(())
}

/// Catalog-built host-attached virtio-rng function.
pub struct VirtioRngPciUnit {
    id: UnitId,
    host_id: String,
    iommu: Option<String>,
    irq_domain: Option<String>,
    stream_id: Option<u32>,
}

impl VirtioRngPciUnit {
    pub fn new(id: &str, host_id: impl Into<String>, iommu: Option<String>) -> Self {
        Self {
            id: UnitId::new(id),
            host_id: host_id.into(),
            iommu,
            irq_domain: None,
            stream_id: None,
        }
    }

    /// Route MSI/MSI-X through manifest IrqDomain `irq_domain` for `stream`.
    pub fn with_irq_route(mut self, irq_domain: Option<String>, stream_id: Option<u32>) -> Self {
        self.irq_domain = irq_domain;
        self.stream_id = stream_id;
        self
    }
}

impl Unit for VirtioRngPciUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        VIRTIO_RNG_PCI_KIND
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        if let Some(host) = find_virtio_pci_host(ctx.registry, &self.host_id) {
            host.prepare_host_io();
            let line = ctx.irq_router.get_line(&self.id, "irq")?;
            let backend = VirtioRng::new()?;
            let dma_port = if self.iommu.is_some() {
                let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-pci unit '{}': iommu requires a boundary DmaPort",
                        self.id
                    ))
                })?;
                Some(rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::new(
                    lookup,
                    format!("{}.dma", self.id),
                    rhetsim_kit::security::SecurityWorld::Normal,
                ))
            } else {
                None
            };
            host.attach_virtio_pci(
                self.id.as_str(),
                Box::new(backend),
                &VirtioPciAttach {
                    gsi: Some(line.irq_num),
                    iommu: self.iommu.clone(),
                    dma_port,
                },
            )?;
            return Ok(());
        }
        if let Some(pci_host) = find_generic_pci_host(ctx.registry, &self.host_id) {
            let line = ctx.irq_router.get_line(&self.id, "irq")?;
            let route = match self.irq_domain.as_deref() {
                Some(domain) => {
                    let stream = self.stream_id.unwrap_or(0);
                    Some(ctx.irq_domain_msi_sender(domain, stream).ok_or_else(|| {
                        RhetError::InvalidConfig(format!(
                            "virtio-rng '{}': IrqDomain boundary '{}' is not realized",
                            self.id, domain
                        ))
                    })?)
                }
                None => None,
            };
            let msi = generic_pci_msi_sender(&line, route);
            let backend: Box<dyn VirtioBackend> = Box::new(VirtioRng::new()?);
            let mut identity_mem: Option<Arc<dyn GuestMem>> = None;
            let mut dma_port: Option<rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem> = None;
            let mem: Arc<dyn GuestMem> = if let Some(iommu_id) = self.iommu.as_deref() {
                let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-rng '{}': iommu '{}' requires a boundary DmaPort",
                        self.id, iommu_id
                    ))
                })?;
                let bus = ctx.mem_bus.clone().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-rng '{}' requires a memory bus for DMA",
                        self.id
                    ))
                })?;
                identity_mem = Some(Arc::new(
                    rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::from_mem_bus(
                        bus, ctx.world,
                    ),
                ));
                let port = rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::new(
                    lookup,
                    format!("{}.dma", self.id),
                    rhetsim_kit::security::SecurityWorld::Normal,
                );
                dma_port = Some(port.clone());
                Arc::new(port)
            } else {
                let bus = ctx.mem_bus.clone().ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "virtio-rng '{}' requires a memory bus for DMA",
                        self.id
                    ))
                })?;
                Arc::new(
                    rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::from_mem_bus(
                        bus, ctx.world,
                    ),
                )
            };
            let backend: Box<dyn VirtioBackend> = if let Some(identity) = identity_mem {
                Box::new(rhetsim_virtio_api::AccessPlatformBackend::with_identity(
                    backend, identity,
                ))
            } else {
                backend
            };
            attach_generic_virtio_pci_bound(
                &pci_host,
                line.irq_num,
                backend,
                mem,
                msi,
                self.iommu.as_deref(),
                dma_port.as_ref(),
            )?;
            return Ok(());
        }
        Err(RhetError::InvalidConfig(format!(
            "virtio-rng '{}': host unit '{}' does not expose a virtio-pci host interface",
            self.id, self.host_id
        )))
    }
}

unit_capabilities! {
    VirtioRngPciUnit {
    }
}

/// Component class metadata and factory for a host-attached virtio-rng.
pub fn virtio_rng_pci_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(VIRTIO_RNG_PCI_KIND, ComponentCategory::Char)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<VirtioRngPciUnit>()
        .roles(&[ComponentRole::MmioDevice])
        .config::<VirtioRngPciConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<VirtioRngPciConfig>()?;
            Ok(Box::new(
                VirtioRngPciUnit::new(ctx.id.as_str(), config.host, config.iommu)
                    .with_irq_route(config.irq_domain, config.stream_id),
            ))
        })
        .build()
}

rhetsim_kit::register_component!(virtio_rng_pci_class, VIRTIO_RNG_PCI_CLASS_REGISTRATION);
