//! virtio-iommu device model and IOVA translation.

use crate::host::{find_virtio_pci_host, VirtioPciAttach};
use crate::{DmaPortGuestMem, VirtioBackend, VirtioDesc, VIRTIO_F_VERSION_1};
use rhetsim_kit::behavior::ComponentBehavior;
use rhetsim_kit::class::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::iommu::{DomainId, IommuPerms, IommuProgram};
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use std::sync::{Arc, Mutex};

const VIRTIO_IOMMU_F_INPUT_RANGE: u64 = 1 << 0;
const VIRTIO_IOMMU_F_MAP_UNMAP: u64 = 1 << 2;
const VIRTIO_IOMMU_MAP_F_READ: u32 = 1 << 0;
const VIRTIO_IOMMU_MAP_F_WRITE: u32 = 1 << 1;
const VIRTIO_IOMMU_MAP_F_EXEC: u32 = 1 << 2;
const VIRTIO_IOMMU_MAP_F_KNOWN: u32 =
    VIRTIO_IOMMU_MAP_F_READ | VIRTIO_IOMMU_MAP_F_WRITE | VIRTIO_IOMMU_MAP_F_EXEC;
pub const VIRTIO_IOMMU_S_OK: u8 = 0x00;
pub const VIRTIO_IOMMU_S_UNSUPP: u8 = 0x02;
pub const VIRTIO_IOMMU_S_INVAL: u8 = 0x04;
pub const VIRTQ_DESC_F_WRITE: u16 = 2;
/// Per-descriptor and per-request cap for guest-supplied virtio-iommu data.
const MAX_REQUEST_LEN: usize = 1 << 20;

pub struct VirtioIommu {
    program: Arc<dyn IommuProgram>,
    /// Endpoints attached through this device; reset detaches only these.
    attached_endpoints: Mutex<Vec<u32>>,
}

impl VirtioIommu {
    pub fn new(program: Arc<dyn IommuProgram>) -> Self {
        Self {
            program,
            attached_endpoints: Mutex::new(Vec::new()),
        }
    }

    fn config_byte(&self, offset: u64) -> u8 {
        match offset {
            0..=7 => (1u64 << 12).to_le_bytes()[(offset) as usize],
            8..=15 => 0u64.to_le_bytes()[(offset - 8) as usize],
            16..=23 => u64::MAX.to_le_bytes()[(offset - 16) as usize],
            24..=31 => 0, // domain_range (not advertised)
            32..=35 => 0u32.to_le_bytes()[(offset - 32) as usize],
            36..=39 => 0,
            _ => 0,
        }
    }

    /// Parse a request and return its status byte.
    ///
    /// `request` holds the device-readable part (the request fields) and
    /// `total_len` is the size of the full request including the tail, which
    /// the driver places in a device-writable descriptor.
    fn handle_request(&self, request: &[u8], total_len: usize) -> u8 {
        if request.is_empty() {
            return VIRTIO_IOMMU_S_INVAL;
        }
        let kind = request[0];
        match kind {
            0x01 => {
                // ATTACH: head(4) domain(4) endpoint(4) reserved(8) tail(4).
                if total_len < 24 || request.len() < 12 {
                    return VIRTIO_IOMMU_S_INVAL;
                }
                let domain = u32::from_le_bytes(request[4..8].try_into().unwrap());
                let endpoint = u32::from_le_bytes(request[8..12].try_into().unwrap());
                tracing::debug!(
                    target: "rhetsim::virtio::iommu",
                    endpoint,
                    domain,
                    "iommu attach"
                );
                {
                    let attached = self.attached_endpoints.lock_or_recover();
                    if !attached.contains(&endpoint)
                        && attached.len() >= rhetsim_kit::iommu::MAX_IOMMU_ENDPOINTS
                    {
                        return VIRTIO_IOMMU_S_INVAL;
                    }
                }
                if self.program.attach(endpoint, DomainId(domain)).is_err() {
                    return VIRTIO_IOMMU_S_INVAL;
                }
                {
                    let mut attached = self.attached_endpoints.lock_or_recover();
                    if !attached.contains(&endpoint) {
                        attached.push(endpoint);
                    }
                }
            }
            0x02 => {
                // DETACH: same layout as ATTACH.
                if total_len < 24 || request.len() < 12 {
                    return VIRTIO_IOMMU_S_INVAL;
                }
                let endpoint = u32::from_le_bytes(request[8..12].try_into().unwrap());
                tracing::debug!(target: "rhetsim::virtio::iommu", endpoint, "iommu detach");
                if self.program.detach(endpoint).is_err() {
                    return VIRTIO_IOMMU_S_INVAL;
                }
                self.attached_endpoints
                    .lock_or_recover()
                    .retain(|&attached| attached != endpoint);
            }
            0x03 => {
                // MAP: head(4) domain(4) virt_start(8) virt_end(8)
                // phys_start(8) flags(4) tail(4). virt_end is inclusive.
                if total_len < 40 || request.len() < 36 {
                    return VIRTIO_IOMMU_S_INVAL;
                }
                let domain = u32::from_le_bytes(request[4..8].try_into().unwrap());
                let virt_start = u64::from_le_bytes(request[8..16].try_into().unwrap());
                let virt_end_inclusive = u64::from_le_bytes(request[16..24].try_into().unwrap());
                let phys_start = u64::from_le_bytes(request[24..32].try_into().unwrap());
                let flags = u32::from_le_bytes(request[32..36].try_into().unwrap());
                if flags & !VIRTIO_IOMMU_MAP_F_KNOWN != 0 {
                    return VIRTIO_IOMMU_S_INVAL;
                }
                let Some(virt_end) = virt_end_inclusive.checked_add(1) else {
                    return VIRTIO_IOMMU_S_INVAL;
                };
                let perms = IommuPerms {
                    read: flags & VIRTIO_IOMMU_MAP_F_READ != 0,
                    write: flags & VIRTIO_IOMMU_MAP_F_WRITE != 0,
                };
                tracing::debug!(
                    target: "rhetsim::virtio::iommu",
                    domain,
                    virt_start,
                    virt_end,
                    phys_start,
                    flags,
                    "iommu map"
                );
                if self
                    .program
                    .map(DomainId(domain), virt_start, virt_end, phys_start, perms)
                    .is_err()
                {
                    return VIRTIO_IOMMU_S_INVAL;
                }
            }
            0x04 => {
                // UNMAP: head(4) domain(4) virt_start(8) virt_end(8)
                // reserved(4) tail(4). virt_end is inclusive.
                if total_len < 32 || request.len() < 24 {
                    return VIRTIO_IOMMU_S_INVAL;
                }
                let domain = u32::from_le_bytes(request[4..8].try_into().unwrap());
                let virt_start = u64::from_le_bytes(request[8..16].try_into().unwrap());
                let virt_end_inclusive = u64::from_le_bytes(request[16..24].try_into().unwrap());
                let Some(virt_end) = virt_end_inclusive.checked_add(1) else {
                    return VIRTIO_IOMMU_S_INVAL;
                };
                self.program.unmap(DomainId(domain), virt_start, virt_end);
            }
            0x05 => {
                // PROBE is not advertised.
                return VIRTIO_IOMMU_S_UNSUPP;
            }
            _ => return VIRTIO_IOMMU_S_UNSUPP,
        }
        VIRTIO_IOMMU_S_OK
    }
}

impl VirtioBackend for VirtioIommu {
    fn device_type(&self) -> u16 {
        // VIRTIO_ID_IOMMU (23): PCI device ID 0x1057.
        23
    }

    fn class_code(&self) -> u32 {
        0x0008_8000
    }

    fn features(&self) -> u64 {
        VIRTIO_F_VERSION_1 | VIRTIO_IOMMU_F_INPUT_RANGE | VIRTIO_IOMMU_F_MAP_UNMAP
    }

    fn num_queues(&self) -> u16 {
        2
    }

    fn config_read(&self, offset: u64) -> u8 {
        self.config_byte(offset)
    }

    fn handle(
        &mut self,
        queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> RhetResult<Option<u32>> {
        if queue != 0 {
            return Ok(None);
        }
        // The driver splits each request into a device-readable descriptor
        // (fields) and a device-writable tail descriptor holding the status.
        let mut total_len = 0usize;
        let mut request = Vec::new();
        let mut write: Option<(u64, u32)> = None;
        for desc in chain {
            let len = usize::try_from(desc.len).map_err(|_| {
                RhetError::InvalidConfig("virtio-iommu descriptor length overflow".into())
            })?;
            if len > MAX_REQUEST_LEN {
                return Err(RhetError::InvalidConfig(format!(
                    "virtio-iommu descriptor length {len} exceeds the 1MiB cap"
                )));
            }
            total_len = total_len.checked_add(len).ok_or_else(|| {
                RhetError::InvalidConfig("virtio-iommu request length overflow".into())
            })?;
            if total_len > MAX_REQUEST_LEN {
                return Err(RhetError::InvalidConfig(
                    "virtio-iommu request exceeds the 1MiB cap".into(),
                ));
            }
            if desc.flags & VIRTQ_DESC_F_WRITE != 0 {
                write = Some((desc.addr, desc.len));
            } else {
                request.extend_from_slice(&mem.read_guest(desc.addr, len)?);
            }
        }
        let Some((write_addr, write_len)) = write else {
            return Ok(None);
        };
        if write_len < 4 {
            return Err(RhetError::InvalidConfig(
                "virtio-iommu status descriptor shorter than 4 bytes".into(),
            ));
        }
        let status_offset = u64::from(write_len - 4);
        let status_addr = write_addr.checked_add(status_offset).ok_or_else(|| {
            RhetError::InvalidConfig("virtio-iommu status address overflow".into())
        })?;
        let status = self.handle_request(&request, total_len);
        mem.write_guest(status_addr, &[status])?;
        Ok(Some(write_len))
    }

    fn reset(&mut self) {
        // The TranslationDomain state is shared with other devices; detach
        // only endpoints attached through this virtio-iommu instance and
        // leave every other stream and domain intact.
        let endpoints = std::mem::take(&mut *self.attached_endpoints.lock_or_recover());
        for endpoint in endpoints {
            self.program.reset_stream(endpoint);
            let _ = self.program.detach(endpoint);
        }
    }
}

/// Typed manifest configuration for a host-attached virtio-iommu function.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_virtio_iommu_config")]
pub struct VirtioIommuConfig {
    /// Machine-core host unit id.
    pub host: String,
    /// Explicit TranslationDomain boundary id; defaults to the unit id.
    #[serde(default)]
    pub translation_domain: Option<String>,
    /// Optional IrqDomain boundary id for MSI/MSI-X routing.
    #[serde(default)]
    pub irq_domain: Option<String>,
    /// Stream id used with `irq_domain` routes (defaults to 0).
    #[serde(default)]
    pub stream_id: Option<u32>,
}

fn validate_virtio_iommu_config(config: &VirtioIommuConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("virtio-iommu requires a non-empty host".to_string());
    }
    if config
        .translation_domain
        .as_deref()
        .is_some_and(str::is_empty)
    {
        return Err("virtio-iommu translation_domain must not be empty".to_string());
    }
    if config.irq_domain.as_deref().is_some_and(str::is_empty) {
        return Err("virtio-iommu irq_domain must not be empty".to_string());
    }
    Ok(())
}

/// Catalog-built virtio-iommu PCI function attached to `host`.
pub struct VirtioIommuUnit {
    id: UnitId,
    host_id: String,
    translation_domain: Option<String>,
    irq_domain: Option<String>,
    stream_id: Option<u32>,
}

impl VirtioIommuUnit {
    pub fn new(id: &str, host_id: impl Into<String>) -> Self {
        Self {
            id: UnitId::new(id),
            host_id: host_id.into(),
            translation_domain: None,
            irq_domain: None,
            stream_id: None,
        }
    }

    /// Bind the unit to an explicit TranslationDomain boundary id.
    pub fn with_translation_domain(mut self, id: Option<String>) -> Self {
        self.translation_domain = id;
        self
    }

    /// Route MSI/MSI-X through manifest IrqDomain `irq_domain` for `stream`.
    pub fn with_irq_route(mut self, irq_domain: Option<String>, stream_id: Option<u32>) -> Self {
        self.irq_domain = irq_domain;
        self.stream_id = stream_id;
        self
    }
}

impl Unit for VirtioIommuUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        crate::VIRTIO_IOMMU_PCI_KIND
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        let boundary = self
            .translation_domain
            .as_deref()
            .unwrap_or(self.id.as_str());
        let program = ctx.translation_domain(boundary).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "virtio-iommu '{}': TranslationDomain boundary '{}' is not realized",
                self.id, boundary
            ))
        })?;
        if let Some(host) = find_virtio_pci_host(ctx.registry, &self.host_id) {
            host.prepare_host_io();
            let line = ctx.irq_router.get_line(&self.id, "irq")?;
            host.attach_virtio_iommu(
                self.id.as_str(),
                program,
                &VirtioPciAttach {
                    gsi: Some(line.irq_num),
                    iommu: None,
                    dma_port: None,
                },
            )?;
            return Ok(());
        }
        if let Some(pci_host) =
            rhetsim_virtio_api::host::find_generic_pci_host(ctx.registry, &self.host_id)
        {
            let line = ctx.irq_router.get_line(&self.id, "irq")?;
            let route = match self.irq_domain.as_deref() {
                Some(domain) => {
                    let stream = self.stream_id.unwrap_or(0);
                    Some(ctx.irq_domain_msi_sender(domain, stream).ok_or_else(|| {
                        RhetError::InvalidConfig(format!(
                            "virtio-iommu '{}': IrqDomain boundary '{}' is not realized",
                            self.id, domain
                        ))
                    })?)
                }
                None => None,
            };
            let msi = rhetsim_virtio_api::host::generic_pci_msi_sender(&line, route);
            let bus = ctx.mem_bus.clone().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "virtio-iommu '{}' requires a memory bus for DMA",
                    self.id
                ))
            })?;
            let mem: Arc<dyn GuestMem> = Arc::new(DmaPortGuestMem::from_mem_bus(bus, ctx.world));
            let bdf = rhetsim_virtio_api::host::attach_generic_virtio_iommu(
                &pci_host,
                line.irq_num,
                program,
                mem,
                msi,
            )?;
            pci_host
                .lock_or_recover()
                .register_iommu_range(self.id.as_str(), bdf);
            return Ok(());
        }
        Err(RhetError::InvalidConfig(format!(
            "virtio-iommu '{}': host unit '{}' does not expose a virtio-pci host interface",
            self.id, self.host_id
        )))
    }
}

unit_capabilities! {
    VirtioIommuUnit {
    }
}

/// Component class metadata and factory for a host-attached virtio-iommu.
pub fn virtio_iommu_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(crate::VIRTIO_IOMMU_PCI_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<VirtioIommuUnit>()
        .roles(&[ComponentRole::MmioDevice])
        .singleton(true)
        .behavior(ComponentBehavior::new().with_translation_domain())
        .config::<VirtioIommuConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<VirtioIommuConfig>()?;
            Ok(Box::new(
                VirtioIommuUnit::new(ctx.id.as_str(), config.host)
                    .with_translation_domain(config.translation_domain)
                    .with_irq_route(config.irq_domain, config.stream_id),
            ))
        })
        .build()
}

rhetsim_kit::register_component!(virtio_iommu_class, VIRTIO_IOMMU_CLASS_REGISTRATION);
