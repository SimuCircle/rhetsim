//! virtio-iommu device model and IOVA translation.

use crate::host::{find_virtio_pci_host, VirtioPciAttach};
use crate::{VirtioBackend, VirtioDesc, VIRTIO_F_VERSION_1};
use rhetsim_component::class::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use rhetsim_component::rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_component::rhetsim_core::mem::GuestMem;
use rhetsim_component::rhetsim_core::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_virtio_api::iommu::IovaMap;
use std::sync::Arc;

const VIRTIO_IOMMU_F_INPUT_RANGE: u64 = 1 << 0;
const VIRTIO_IOMMU_F_MAP_UNMAP: u64 = 1 << 2;
const VIRTIO_IOMMU_S_OK: u8 = 0x00;
const VIRTIO_IOMMU_S_UNSUPP: u8 = 0x02;
const VIRTIO_IOMMU_S_INVAL: u8 = 0x04;
const VIRTQ_DESC_F_WRITE: u16 = 2;

fn iommu_debug() -> bool {
    std::env::var_os("RHETSIM_IOMMU_DEBUG").is_some()
}

pub struct VirtioIommu {
    map: Arc<IovaMap>,
}

impl VirtioIommu {
    pub fn new(map: Arc<IovaMap>) -> Self {
        Self { map }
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
                if iommu_debug() {
                    eprintln!("iommu: attach endpoint {endpoint} domain {domain}");
                }
                self.map.attach(endpoint, domain);
            }
            0x02 => {
                // DETACH: same layout as ATTACH.
                if total_len < 24 || request.len() < 12 {
                    return VIRTIO_IOMMU_S_INVAL;
                }
                let endpoint = u32::from_le_bytes(request[8..12].try_into().unwrap());
                if iommu_debug() {
                    eprintln!("iommu: detach endpoint {endpoint}");
                }
                self.map.detach(endpoint);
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
                let virt_end = virt_end_inclusive.saturating_add(1);
                if iommu_debug() {
                    eprintln!(
                        "iommu: map domain {domain} virt {virt_start:#x}..{virt_end:#x} phys {phys_start:#x}"
                    );
                }
                self.map.add(domain, virt_start, virt_end, phys_start);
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
                let virt_end = virt_end_inclusive.saturating_add(1);
                self.map.remove(domain, virt_start, virt_end);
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
    ) -> OmniResult<Option<u32>> {
        if queue != 0 {
            return Ok(None);
        }
        // The driver splits each request into a device-readable descriptor
        // (fields) and a device-writable tail descriptor holding the status.
        let mut total_len = 0usize;
        let mut request = Vec::new();
        let mut write: Option<(u64, u32)> = None;
        for desc in chain {
            total_len = total_len.saturating_add(desc.len as usize);
            if desc.flags & VIRTQ_DESC_F_WRITE != 0 {
                write = Some((desc.addr, desc.len));
            } else {
                request.extend_from_slice(&mem.read_guest(desc.addr, desc.len as usize)?);
            }
        }
        let Some((write_addr, write_len)) = write else {
            return Ok(None);
        };
        let status = self.handle_request(&request, total_len);
        mem.write_guest(write_addr + u64::from(write_len) - 4, &[status])?;
        Ok(Some(write_len))
    }

    fn reset(&mut self) {
        self.map.clear();
    }
}

/// Typed manifest configuration for a host-attached virtio-iommu function.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_component::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_virtio_iommu_config")]
pub struct VirtioIommuConfig {
    /// Machine-core host unit id.
    pub host: String,
}

fn validate_virtio_iommu_config(config: &VirtioIommuConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("virtio-iommu requires a non-empty host".to_string());
    }
    Ok(())
}

/// Catalog-built virtio-iommu PCI function attached to `host`.
pub struct VirtioIommuUnit {
    id: UnitId,
    host_id: String,
}

impl VirtioIommuUnit {
    pub fn new(id: &str, host_id: impl Into<String>) -> Self {
        Self {
            id: UnitId::new(id),
            host_id: host_id.into(),
        }
    }
}

impl Unit for VirtioIommuUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        crate::VIRTIO_IOMMU_PCI_KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> OmniResult<()> {
        let host = find_virtio_pci_host(ctx.registry, &self.host_id).ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "virtio-iommu '{}': host unit '{}' does not expose a virtio-pci host interface",
                self.id, self.host_id
            ))
        })?;
        host.prepare_host_io();
        let line = ctx.irq_router.get_line(&self.id, "irq")?;
        host.attach_virtio_iommu(
            self.id.as_str(),
            &VirtioPciAttach {
                gsi: Some(line.irq_num),
                iommu: None,
            },
        )?;
        Ok(())
    }
}

/// Component class metadata and factory for a host-attached virtio-iommu.
pub fn virtio_iommu_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(crate::VIRTIO_IOMMU_PCI_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
        .roles(&[ComponentRole::MmioDevice])
        .singleton(true)
        .config::<VirtioIommuConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<VirtioIommuConfig>()?;
            Ok(Box::new(VirtioIommuUnit::new(ctx.id.as_str(), config.host)))
        })
        .build()
}

rhetsim_component::register_component!(virtio_iommu_class, VIRTIO_IOMMU_CLASS_REGISTRATION);

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_virtio_api::iommu::{viot_endpoint, IovaGuestMem, IovaMap};
    use std::sync::Mutex;

    struct TestMem(Vec<u8>);

    impl GuestMem for TestMem {
        fn read_guest(&self, addr: u64, len: usize) -> OmniResult<Vec<u8>> {
            let start = usize::try_from(addr).map_err(|_| OmniError::AddressNotMapped(addr))?;
            self.0
                .get(start..start + len)
                .map(|bytes| bytes.to_vec())
                .ok_or(OmniError::AddressNotMapped(addr))
        }

        fn write_guest(&self, addr: u64, data: &[u8]) -> OmniResult<()> {
            // Interior mutability would obscure the test; writes are not needed here.
            let _ = (addr, data);
            Ok(())
        }
    }

    struct RwMem(Mutex<Vec<u8>>);

    impl GuestMem for RwMem {
        fn read_guest(&self, addr: u64, len: usize) -> OmniResult<Vec<u8>> {
            let bytes = self.0.lock().unwrap();
            let start = usize::try_from(addr).map_err(|_| OmniError::AddressNotMapped(addr))?;
            bytes
                .get(start..start + len)
                .map(|slice| slice.to_vec())
                .ok_or(OmniError::AddressNotMapped(addr))
        }

        fn write_guest(&self, addr: u64, data: &[u8]) -> OmniResult<()> {
            let mut bytes = self.0.lock().unwrap();
            let start = usize::try_from(addr).map_err(|_| OmniError::AddressNotMapped(addr))?;
            let end = start
                .checked_add(data.len())
                .ok_or(OmniError::AddressNotMapped(addr))?;
            if end > bytes.len() {
                return Err(OmniError::AddressNotMapped(addr));
            }
            bytes[start..end].copy_from_slice(data);
            Ok(())
        }
    }

    #[test]
    fn virtio_iommu_map_request_split_chain() {
        let mut bytes = vec![0u8; 0x200];
        // MAP at 0x100: head(4) domain(4) virt range(16) phys(8) flags(4).
        bytes[0x100] = 0x03;
        bytes[0x104..0x108].copy_from_slice(&1u32.to_le_bytes());
        bytes[0x108..0x110].copy_from_slice(&0x1000u64.to_le_bytes());
        bytes[0x110..0x118].copy_from_slice(&0x1fffu64.to_le_bytes());
        bytes[0x118..0x120].copy_from_slice(&0x8000_0000u64.to_le_bytes());
        let mem = RwMem(Mutex::new(bytes));
        let mut device = VirtioIommu::new(Arc::new(IovaMap::new()));
        // The driver posts the fields as out and the 4-byte tail as in.
        let chain = [
            VirtioDesc {
                addr: 0x100,
                len: 36,
                flags: 1,
            },
            VirtioDesc {
                addr: 0x124,
                len: 4,
                flags: VIRTQ_DESC_F_WRITE,
            },
        ];
        assert_eq!(device.handle(0, &chain, &mem).unwrap(), Some(4));
        assert_eq!(mem.0.lock().unwrap()[0x124], VIRTIO_IOMMU_S_OK);
        assert_eq!(device.map.translate(0x1fff, 1), Some(0x8000_0fff));
    }

    #[test]
    fn iova_map_translate_and_unmap() {
        let map = IovaMap::new();
        map.add(1, 0x1000, 0x3000, 0x8000_0000);
        assert_eq!(map.translate(0x1000, 0x10), Some(0x8000_0000));
        assert_eq!(map.translate(0x2ff0, 0x10), Some(0x8000_1ff0));
        assert_eq!(map.translate(0x3000, 1), None);
        map.remove(1, 0x1000, 0x2000);
        assert_eq!(map.translate(0x1800, 1), None);
        // The tail keeps its physical offset after a partial UNMAP.
        assert_eq!(map.translate(0x2000, 1), Some(0x8000_1000));
        assert_eq!(map.translate(0x2fff, 1), Some(0x8000_1fff));
        assert_eq!(map.translate(0x3000, 1), None);
    }

    #[test]
    fn endpoint_attach_limits_translation_to_its_domain() {
        let map = IovaMap::new();
        map.attach(0, 7);
        map.attach(1, 9);
        map.add(7, 0x1000, 0x2000, 0x7000);
        map.add(9, 0x1000, 0x2000, 0x9000);
        assert_eq!(map.translate_endpoint(0, 0x1000, 1), Some(0x7000));
        assert_eq!(map.translate_endpoint(1, 0x1000, 1), Some(0x9000));
        assert_eq!(map.translate_endpoint(2, 0x1000, 1), None);
        map.detach(0);
        assert_eq!(map.translate_endpoint(0, 0x1000, 1), None);
    }

    #[test]
    fn attach_request_records_endpoint_domain() {
        let mut bytes = vec![0u8; 0x200];
        bytes[0x100] = 0x01;
        bytes[0x104..0x108].copy_from_slice(&7u32.to_le_bytes());
        bytes[0x108..0x10c].copy_from_slice(&0u32.to_le_bytes());
        let mem = RwMem(Mutex::new(bytes));
        let map = Arc::new(IovaMap::new());
        let mut device = VirtioIommu::new(Arc::clone(&map));
        let chain = [
            VirtioDesc {
                addr: 0x100,
                len: 20,
                flags: 1,
            },
            VirtioDesc {
                addr: 0x114,
                len: 4,
                flags: VIRTQ_DESC_F_WRITE,
            },
        ];
        assert_eq!(device.handle(0, &chain, &mem).unwrap(), Some(4));
        assert_eq!(mem.0.lock().unwrap()[0x114], VIRTIO_IOMMU_S_OK);
        map.add(7, 0x1000, 0x2000, 0x7000);
        assert_eq!(map.translate_endpoint(0, 0x1000, 1), Some(0x7000));
    }

    #[test]
    fn iova_guest_mem_translates_and_rejects_unmapped() {
        let mut bytes = vec![0u8; 0x8000];
        bytes[0x7000] = 0x42;
        bytes[0x7800] = 0x43;
        // Map IOVA 0x1000..0x2000 to GPA 0x7000..0x8000.
        let map = Arc::new(IovaMap::new());
        map.add(1, 0x1000, 0x2000, 0x7000);
        let mem = IovaGuestMem::new(Arc::new(TestMem(bytes)), Arc::clone(&map));
        assert_eq!(mem.read_guest(0x1000, 1).unwrap(), vec![0x42]);
        assert_eq!(mem.read_guest(0x1800, 1).unwrap(), vec![0x43]);
        assert!(mem.read_guest(0x2000, 1).is_err());
        assert!(mem.read_guest(0x1fff, 2).is_err());
    }

    #[test]
    fn viot_endpoint_ids_follow_bus_and_devfn() {
        assert_eq!(viot_endpoint((3, 0, 0), 3), 0);
        assert_eq!(viot_endpoint((4, 0, 0), 3), 256);
        assert_eq!(viot_endpoint((3, 1, 2), 3), 10);
    }
}
