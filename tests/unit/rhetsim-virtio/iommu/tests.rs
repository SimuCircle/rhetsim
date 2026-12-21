use rhetsim_kit::error::RhetError;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::iommu::DomainId;
use rhetsim_kit::iommu::IommuPerms;
use rhetsim_kit::iommu::IommuProgram;
use rhetsim_kit::iommu::{IommuAccess, TranslationState};
use rhetsim_kit::mem::GuestMem;
use rhetsim_virtio::iommu::*;
use rhetsim_virtio::VirtioBackend;
use rhetsim_virtio::VirtioDesc;
use rhetsim_virtio_api::iommu::viot_endpoint;
use std::sync::Arc;
use std::sync::Mutex;

struct RwMem(Mutex<Vec<u8>>);

impl GuestMem for RwMem {
    fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        let bytes = self.0.lock().unwrap();
        let start = usize::try_from(addr).map_err(|_| RhetError::AddressNotMapped(addr))?;
        bytes
            .get(start..start + len)
            .map(|slice| slice.to_vec())
            .ok_or(RhetError::AddressNotMapped(addr))
    }

    fn write_guest(&self, addr: u64, data: &[u8]) -> RhetResult<()> {
        let mut bytes = self.0.lock().unwrap();
        let start = usize::try_from(addr).map_err(|_| RhetError::AddressNotMapped(addr))?;
        let end = start
            .checked_add(data.len())
            .ok_or(RhetError::AddressNotMapped(addr))?;
        if end > bytes.len() {
            return Err(RhetError::AddressNotMapped(addr));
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
    let state = Arc::new(TranslationState::new());
    let mut device = VirtioIommu::new(Arc::clone(&state) as Arc<dyn IommuProgram>);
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
    assert_eq!(
        state
            .translate_domain(DomainId(1), 0x1fff, 1, IommuAccess::Read)
            .unwrap(),
        0x8000_0fff
    );
}

#[test]
fn translation_state_map_and_unmap() {
    let state = TranslationState::new();
    state
        .map_in_domain(DomainId(1), 0x1000, 0x3000, 0x8000_0000, IommuPerms::rw())
        .unwrap();
    assert_eq!(
        state
            .translate_domain(DomainId(1), 0x1000, 0x10, IommuAccess::Read)
            .unwrap(),
        0x8000_0000
    );
    assert_eq!(
        state
            .translate_domain(DomainId(1), 0x2ff0, 0x10, IommuAccess::Read)
            .unwrap(),
        0x8000_1ff0
    );
    assert!(state
        .translate_domain(DomainId(1), 0x3000, 1, IommuAccess::Read)
        .is_err());
    state.unmap_in_domain(DomainId(1), 0x1000, 0x2000);
    assert!(state
        .translate_domain(DomainId(1), 0x1800, 1, IommuAccess::Read)
        .is_err());
    // The tail keeps its physical offset after a partial UNMAP.
    assert_eq!(
        state
            .translate_domain(DomainId(1), 0x2000, 1, IommuAccess::Read)
            .unwrap(),
        0x8000_1000
    );
    assert_eq!(
        state
            .translate_domain(DomainId(1), 0x2fff, 1, IommuAccess::Read)
            .unwrap(),
        0x8000_1fff
    );
    assert!(state
        .translate_domain(DomainId(1), 0x3000, 1, IommuAccess::Read)
        .is_err());
}

#[test]
fn endpoint_attach_limits_translation_to_its_domain() {
    let state = TranslationState::new();
    state.attach(0, DomainId(7)).unwrap();
    state.attach(1, DomainId(9)).unwrap();
    state
        .map_in_domain(DomainId(7), 0x1000, 0x2000, 0x7000, IommuPerms::rw())
        .unwrap();
    state
        .map_in_domain(DomainId(9), 0x1000, 0x2000, 0x9000, IommuPerms::rw())
        .unwrap();
    assert_eq!(
        state.translate(0, 0x1000, 1, IommuAccess::Read).unwrap(),
        0x7000
    );
    assert_eq!(
        state.translate(1, 0x1000, 1, IommuAccess::Read).unwrap(),
        0x9000
    );
    assert!(state.translate(2, 0x1000, 1, IommuAccess::Read).is_err());
    state.detach(0).unwrap();
    assert!(state.translate(0, 0x1000, 1, IommuAccess::Read).is_err());
}

#[test]
fn attach_request_records_endpoint_domain() {
    let mut bytes = vec![0u8; 0x200];
    bytes[0x100] = 0x01;
    bytes[0x104..0x108].copy_from_slice(&7u32.to_le_bytes());
    bytes[0x108..0x10c].copy_from_slice(&0u32.to_le_bytes());
    let mem = RwMem(Mutex::new(bytes));
    let state = Arc::new(TranslationState::new());
    let mut device = VirtioIommu::new(Arc::clone(&state) as Arc<dyn IommuProgram>);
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
    state
        .map_in_domain(DomainId(7), 0x1000, 0x2000, 0x7000, IommuPerms::rw())
        .unwrap();
    assert_eq!(
        state.translate(0, 0x1000, 1, IommuAccess::Read).unwrap(),
        0x7000
    );
}

#[test]
fn viot_endpoint_ids_follow_bus_and_devfn() {
    assert_eq!(viot_endpoint((3, 0, 0), 3), 0);
    assert_eq!(viot_endpoint((4, 0, 0), 3), 256);
    assert_eq!(viot_endpoint((3, 1, 2), 3), 10);
}

#[test]
fn rejects_oversized_request_descriptors_and_total_length() {
    let mem = RwMem(Mutex::new(vec![0u8; 0x200]));
    let state = Arc::new(TranslationState::new());
    let mut device = VirtioIommu::new(Arc::clone(&state) as Arc<dyn IommuProgram>);
    let oversized = VirtioDesc {
        addr: 0x100,
        len: (1 << 20) + 1,
        flags: 0,
    };
    assert!(device.handle(0, &[oversized], &mem).is_err());
    let split = [
        VirtioDesc {
            addr: 0,
            len: 600_000,
            flags: VIRTQ_DESC_F_WRITE,
        },
        VirtioDesc {
            addr: 0,
            len: 600_000,
            flags: VIRTQ_DESC_F_WRITE,
        },
    ];
    assert!(device.handle(0, &split, &mem).is_err());
    let huge_status = [
        VirtioDesc {
            addr: 0x100,
            len: 4,
            flags: 0,
        },
        VirtioDesc {
            addr: 0x110,
            len: (1 << 20) + 1,
            flags: VIRTQ_DESC_F_WRITE,
        },
    ];
    assert!(device.handle(0, &huge_status, &mem).is_err());
}
