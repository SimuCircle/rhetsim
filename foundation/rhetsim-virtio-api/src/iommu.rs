//! Virtio-IOMMU contract: IOVA translation and access-platform wrapper.

use crate::{BackendStats, VirtioBackend, VirtioDesc};
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::iommu::{DeviceId, DomainId, Iommu, IommuAccess, IommuPerms};
use rhetsim_core::mem::GuestMem;
use std::sync::Arc;

pub const VIRTIO_F_ACCESS_PLATFORM: u64 = 1 << 33;

/// VIOT endpoint ID for a PCI function.
///
/// The ACPI VIOT PCI range numbers endpoints as `endpoint_start +
/// ((bus - range_start_bus) << 8) + device << 3 + function`; this matches the
/// IDs Linux derives from the table.
pub fn viot_endpoint(bdf: (u8, u8, u8), range_start_bus: u8) -> u32 {
    let bus_offset = u32::from(bdf.0.wrapping_sub(range_start_bus));
    let devfn = (u32::from(bdf.1) << 3) | u32::from(bdf.2);
    (bus_offset << 8) | devfn
}

pub struct IovaMap {
    iommu: Iommu,
}

impl Default for IovaMap {
    fn default() -> Self {
        Self::new()
    }
}

impl IovaMap {
    pub fn new() -> Self {
        Self {
            iommu: Iommu::new(),
        }
    }

    /// The underlying E3 IOMMU (domains, mappings, interrupt remaps).
    #[allow(dead_code)] // reserved for per-VF domains and interrupt remap wiring
    pub fn iommu(&self) -> &Iommu {
        &self.iommu
    }

    pub fn attach(&self, endpoint: u32, domain: u32) {
        self.iommu.attach(DeviceId(endpoint), DomainId(domain));
    }

    pub fn detach(&self, endpoint: u32) {
        self.iommu.detach(DeviceId(endpoint));
    }

    pub fn add(&self, domain: u32, virt_start: u64, virt_end: u64, phys_start: u64) {
        let _ = self.iommu.map(
            DomainId(domain),
            virt_start,
            virt_end,
            phys_start,
            IommuPerms::rw(),
        );
    }

    pub fn remove(&self, domain: u32, virt_start: u64, virt_end: u64) {
        self.iommu.unmap(DomainId(domain), virt_start, virt_end);
    }

    pub fn clear(&self) {
        self.iommu.clear_all();
    }

    /// Translate an IOVA for the domain the endpoint is attached to.
    #[allow(dead_code)] // read compatibility wrapper used by tests and callers
    pub fn translate_endpoint(&self, endpoint: u32, addr: u64, len: u64) -> Option<u64> {
        self.translate_endpoint_access(endpoint, addr, len, IommuAccess::Read)
    }

    /// Translate an IOVA for an endpoint with an explicit access direction.
    pub fn translate_endpoint_access(
        &self,
        endpoint: u32,
        addr: u64,
        len: u64,
        access: IommuAccess,
    ) -> Option<u64> {
        self.iommu
            .translate(DeviceId(endpoint), addr, len, access)
            .ok()
    }

    /// Translate an IOVA in a specific domain.
    #[allow(dead_code)] // compatibility helper for virtualization tests
    pub fn translate_domain(&self, domain: u32, addr: u64, len: u64) -> Option<u64> {
        self.iommu
            .translate_domain(DomainId(domain), addr, len, IommuAccess::Read)
            .ok()
    }

    /// Translate an IOVA without a domain filter (single-device users).
    pub fn translate(&self, addr: u64, len: u64) -> Option<u64> {
        self.translate_access(addr, len, IommuAccess::Read)
    }

    /// Translate without a domain filter with an explicit access direction.
    pub fn translate_access(&self, addr: u64, len: u64, access: IommuAccess) -> Option<u64> {
        self.iommu.translate_any(addr, len, access).ok()
    }
}

pub struct IovaGuestMem {
    mem: Arc<dyn GuestMem>,
    map: Arc<IovaMap>,
    /// VIOT endpoint ID; when set, translation is limited to its domain.
    endpoint: Option<u32>,
}

impl IovaGuestMem {
    pub fn new(mem: Arc<dyn GuestMem>, map: Arc<IovaMap>) -> Self {
        Self {
            mem,
            map,
            endpoint: None,
        }
    }

    pub fn with_endpoint(mem: Arc<dyn GuestMem>, map: Arc<IovaMap>, endpoint: u32) -> Self {
        Self {
            mem,
            map,
            endpoint: Some(endpoint),
        }
    }

    fn translate(&self, addr: u64, len: u64, access: IommuAccess) -> Option<u64> {
        let translated = match self.endpoint {
            Some(endpoint) => self
                .map
                .translate_endpoint_access(endpoint, addr, len, access),
            None => self.map.translate_access(addr, len, access),
        };
        if translated.is_none() && std::env::var_os("RHETSIM_IOMMU_DEBUG").is_some() {
            eprintln!(
                "iommu: no translation for endpoint {:?} addr {addr:#x} len {len:#x}",
                self.endpoint
            );
        }
        translated
    }
}

impl GuestMem for IovaGuestMem {
    fn read_guest(&self, addr: u64, len: usize) -> OmniResult<Vec<u8>> {
        let gpa = self
            .translate(addr, len as u64, IommuAccess::Read)
            .ok_or(OmniError::AddressNotMapped(addr))?;
        self.mem.read_guest(gpa, len)
    }

    fn write_guest(&self, addr: u64, data: &[u8]) -> OmniResult<()> {
        let gpa = self
            .translate(addr, data.len() as u64, IommuAccess::Write)
            .ok_or(OmniError::AddressNotMapped(addr))?;
        self.mem.write_guest(gpa, data)
    }
}

/// Virtio backend wrapper advertising `VIRTIO_F_ACCESS_PLATFORM`.
///
/// A virtio-iommu only drives DMA translation for functions that negotiate
/// the access-platform feature; this wrapper adds the feature bit and
/// forwards everything else to the inner backend.
pub struct AccessPlatformBackend {
    inner: Box<dyn VirtioBackend>,
}

impl AccessPlatformBackend {
    pub fn new(inner: Box<dyn VirtioBackend>) -> Self {
        Self { inner }
    }
}

impl VirtioBackend for AccessPlatformBackend {
    fn device_type(&self) -> u16 {
        self.inner.device_type()
    }

    fn class_code(&self) -> u32 {
        self.inner.class_code()
    }

    fn features(&self) -> u64 {
        self.inner.features() | VIRTIO_F_ACCESS_PLATFORM
    }

    fn num_queues(&self) -> u16 {
        self.inner.num_queues()
    }

    fn config_read(&self, offset: u64) -> u8 {
        self.inner.config_read(offset)
    }

    fn handle(
        &mut self,
        queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> OmniResult<Option<u32>> {
        self.inner.handle(queue, chain, mem)
    }

    fn reset(&mut self) {
        self.inner.reset();
    }

    fn stats(&self) -> Option<BackendStats> {
        self.inner.stats()
    }
}
