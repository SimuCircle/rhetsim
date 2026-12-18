//! virtio-blk device backend.
//!
//! Exposes a [`BlockDevice`] image through the virtio-pci block device. Disk
//! formats (in-memory, raw file, qcow2 + COW overlay) live in
//! `rhetsim-disk-image` so other block transports can share them.

use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::unit::UnitCaps;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use rhetsim_virtio_api::{VirtioBackend, VirtioDesc, VIRTIO_F_VERSION_1, VIRTIO_MMIO_SIZE};
use std::path::{Path, PathBuf};

pub use rhetsim_disk_image::{
    cow_overlay_path, open_disk, BlockDevice, CowDisk, MemoryDisk, Qcow2Disk, RawFileDisk,
    SECTOR_SIZE,
};

/// Guest-controllable per-descriptor cap (C4 hardening): reject before
/// allocating anything the request above this.
const MAX_DESC_LEN: usize = 16 << 20;

const VIRTQ_DESC_F_WRITE: u16 = 2;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;

pub struct VirtioBlk {
    disk: Box<dyn BlockDevice>,
}

impl VirtioBlk {
    /// Create a device over an in-memory image (volatile writes).
    pub fn new(disk: Vec<u8>) -> Self {
        Self {
            disk: Box::new(MemoryDisk::new(disk)),
        }
    }

    /// Create a device over a raw or qcow2 image file.
    ///
    /// Raw images are written in place. qcow2 images stay read-only; guest
    /// writes go to a `<image>.cow` overlay that persists across runs.
    pub fn from_path(path: &Path) -> OmniResult<Self> {
        Ok(Self {
            disk: open_disk(path)?,
        })
    }

    pub fn with_device(disk: Box<dyn BlockDevice>) -> Self {
        Self { disk }
    }

    fn sectors(&self) -> u64 {
        self.disk.sector_count()
    }
}

impl VirtioBackend for VirtioBlk {
    fn device_type(&self) -> u16 {
        2
    }

    fn class_code(&self) -> u32 {
        0x0001_0000
    }

    fn features(&self) -> u64 {
        VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_FLUSH
    }

    fn num_queues(&self) -> u16 {
        1
    }

    fn config_read(&self, offset: u64) -> u8 {
        let sectors = self.sectors();
        match offset {
            0..=7 => (sectors >> (offset * 8)) as u8,
            _ => 0,
        }
    }

    fn handle(
        &mut self,
        _queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> OmniResult<Option<u32>> {
        if chain.len() < 2 {
            return Ok(Some(0));
        }
        let header = mem.read_guest(chain[0].addr, 16)?;
        let request = u32::from_le_bytes(header[0..4].try_into().unwrap());
        let sector = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let Some(status_index) = chain
            .iter()
            .rposition(|desc| desc.flags & VIRTQ_DESC_F_WRITE != 0)
        else {
            return Ok(Some(0));
        };
        let mut status = 0u8;
        let mut written = 1u32;
        let offset = sector.saturating_mul(SECTOR_SIZE as u64);
        match request {
            0 => {
                let mut position = offset;
                for (index, desc) in chain.iter().enumerate() {
                    if index == 0 || index == status_index || desc.flags & VIRTQ_DESC_F_WRITE == 0 {
                        continue;
                    }
                    if desc.len as usize > MAX_DESC_LEN {
                        status = 1;
                        break;
                    }
                    let mut buffer = vec![0u8; desc.len as usize];
                    if self.disk.read_at(position, &mut buffer).is_err() {
                        status = 1;
                        break;
                    }
                    mem.write_guest(desc.addr, &buffer)?;
                    position += buffer.len() as u64;
                    written += buffer.len() as u32;
                }
            }
            1 => {
                let mut position = offset;
                for (index, desc) in chain.iter().enumerate() {
                    if index == 0 || index == status_index {
                        continue;
                    }
                    if desc.flags & VIRTQ_DESC_F_WRITE != 0 {
                        continue;
                    }
                    if desc.len as usize > MAX_DESC_LEN {
                        return Err(OmniError::InvalidState(
                            "virtio-blk descriptor exceeds the 16MiB transfer cap".to_string(),
                        ));
                    }
                    let data = mem.read_guest(desc.addr, desc.len as usize)?;
                    if self.disk.write_at(position, &data).is_err() {
                        status = 1;
                        break;
                    }
                    position += data.len() as u64;
                }
            }
            4 => {
                if self.disk.flush().is_err() {
                    status = 1;
                }
            }
            _ => status = 1,
        }
        mem.write_guest(chain[status_index].addr, &[status])?;
        Ok(Some(if request == 0 { written } else { 1 }))
    }

    fn reset(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_kit::error::OmniError;
    use std::sync::Mutex;

    struct TestMem {
        data: Mutex<Vec<u8>>,
    }

    impl TestMem {
        fn new(size: usize) -> Self {
            Self {
                data: Mutex::new(vec![0; size]),
            }
        }
    }

    impl GuestMem for TestMem {
        fn read_guest(&self, addr: u64, len: usize) -> OmniResult<Vec<u8>> {
            let data = self.data.lock().unwrap();
            let start = addr as usize;
            let end = start
                .checked_add(len)
                .ok_or_else(|| OmniError::InvalidConfig("guest read overflow".into()))?;
            data.get(start..end)
                .map(|slice| slice.to_vec())
                .ok_or(OmniError::AddressNotMapped(addr))
        }

        fn write_guest(&self, addr: u64, bytes: &[u8]) -> OmniResult<()> {
            let mut data = self.data.lock().unwrap();
            let start = addr as usize;
            let end = start
                .checked_add(bytes.len())
                .ok_or_else(|| OmniError::InvalidConfig("guest write overflow".into()))?;
            let slice = data
                .get_mut(start..end)
                .ok_or(OmniError::AddressNotMapped(addr))?;
            slice.copy_from_slice(bytes);
            Ok(())
        }
    }

    fn descriptor(addr: u64, len: u32, writable: bool) -> VirtioDesc {
        VirtioDesc {
            addr,
            len,
            flags: if writable { VIRTQ_DESC_F_WRITE } else { 0 },
        }
    }

    #[test]
    fn oversized_descriptor_is_rejected_without_allocating() {
        let mem = TestMem::new(0x4000);
        let mut blk = VirtioBlk::new(vec![0u8; 1024]);
        let header = [0u8; 16];
        mem.write_guest(0x1000, &header).unwrap();
        // Read path: a >16MiB buffer descriptor fails the request (status=1)
        // instead of attempting the allocation.
        let chain = [
            descriptor(0x1000, 16, false),
            descriptor(0x2000, u32::MAX, true),
            descriptor(0x2200, 1, true),
        ];
        let result = blk.handle(0, &chain, &mem).unwrap();
        let Some(written) = result else {
            panic!("request should complete with a status byte");
        };
        assert_eq!(written, 1, "only the status byte is written");
        assert_eq!(mem.read_guest(0x2200, 1).unwrap(), vec![1], "status=1");
        // Write path: oversized source descriptor is an error, no allocation.
        let mut header = [0u8; 16];
        header[0..4].copy_from_slice(&1u32.to_le_bytes());
        mem.write_guest(0x1000, &header).unwrap();
        let chain = [
            descriptor(0x1000, 16, false),
            descriptor(0x3000, u32::MAX, false),
            descriptor(0x2200, 1, true),
        ];
        assert!(blk.handle(0, &chain, &mem).is_err());
    }

    #[test]
    fn capacity_and_features() {
        let blk = VirtioBlk::new(vec![0; 4096]);
        assert_eq!(blk.device_type(), 2);
        assert_eq!(blk.features(), VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_FLUSH);
        assert_eq!(blk.config_read(0), 8);
        assert_eq!(blk.config_read(8), 0);
    }

    #[test]
    fn block_requests_read_and_write() {
        let mem = TestMem::new(0x4000);
        let mut blk = VirtioBlk::new(vec![0xabu8; 1024]);

        // IN request from sector 0.
        let header = [0u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        mem.write_guest(0x1000, &header).unwrap();
        let chain = [
            descriptor(0x1000, 16, false),
            descriptor(0x2000, 512, true),
            descriptor(0x2200, 1, true),
        ];
        assert_eq!(blk.handle(0, &chain, &mem).unwrap(), Some(513));
        assert_eq!(mem.read_guest(0x2000, 512).unwrap(), vec![0xab; 512]);
        assert_eq!(mem.read_guest(0x2200, 1).unwrap(), vec![0]);

        // OUT request overwrites sector 0 and is visible to a later IN.
        let mut header = [0u8; 16];
        header[0..4].copy_from_slice(&1u32.to_le_bytes());
        mem.write_guest(0x1000, &header).unwrap();
        mem.write_guest(0x3000, &[0xcdu8; 512]).unwrap();
        let chain = [
            descriptor(0x1000, 16, false),
            descriptor(0x3000, 512, false),
            descriptor(0x2200, 1, true),
        ];
        assert_eq!(blk.handle(0, &chain, &mem).unwrap(), Some(1));
        assert_eq!(mem.read_guest(0x2200, 1).unwrap(), vec![0]);

        let header = [0u8; 16];
        mem.write_guest(0x1000, &header).unwrap();
        let chain = [
            descriptor(0x1000, 16, false),
            descriptor(0x2000, 512, true),
            descriptor(0x2200, 1, true),
        ];
        assert_eq!(blk.handle(0, &chain, &mem).unwrap(), Some(513));
        assert_eq!(mem.read_guest(0x2000, 512).unwrap(), vec![0xcd; 512]);
    }

    #[test]
    fn class_metadata_and_config_validation() {
        let class = virtio_blk_class().expect("virtio-blk class");
        assert_eq!(class.kind, "rhetsim-io-virtio-blk");
        assert_eq!(class.category, ComponentCategory::Storage);
        assert!(class
            .caps
            .contains(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE));
        assert!(class
            .validate_config_value(&serde_json::json!({"backend": "memory", "size": 4096}))
            .is_ok());
        // Legacy `disk` key remains accepted as an alias for `path`.
        assert!(class
            .validate_config_value(&serde_json::json!({"disk": "disk.img"}))
            .is_ok());
        assert!(class
            .validate_config_value(&serde_json::json!({"backend": "file"}))
            .is_err());
        assert!(class
            .validate_config_value(&serde_json::json!({"backend": "bogus", "path": "x"}))
            .is_err());
    }

    #[test]
    fn pci_class_metadata() {
        let class = virtio_blk_pci_class().expect("virtio-blk PCI class");
        assert_eq!(class.kind, "rhetsim-io-virtio-blk-pci");
        assert_eq!(class.category, ComponentCategory::Storage);
    }
}

/// Typed manifest configuration for the virtio-blk over MMIO component.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_virtio_blk_config")]
pub struct VirtioBlkConfig {
    /// Backend kind: `file`/`auto` (raw or qcow2 by content), `raw`, `qcow2`
    /// or `memory`.
    #[serde(default = "default_virtio_blk_backend")]
    pub backend: String,
    /// Disk image path for file-backed backends, relative to the manifest.
    /// `disk` is accepted as a legacy alias.
    #[serde(default, alias = "disk")]
    pub path: Option<String>,
    /// Image size in bytes for the `memory` backend.
    #[serde(default)]
    pub size: Option<u64>,
}

fn default_virtio_blk_backend() -> String {
    "file".to_string()
}

fn validate_virtio_blk_config(config: &VirtioBlkConfig) -> Result<(), String> {
    match config.backend.as_str() {
        "file" | "auto" | "raw" | "qcow2" => {
            if config.path.as_deref().is_none_or(str::is_empty) {
                return Err(format!(
                    "virtio-blk backend '{}' requires a non-empty path",
                    config.backend
                ));
            }
        }
        "memory" => {
            if config.size == Some(0) {
                return Err("virtio-blk memory backend size must be positive".to_string());
            }
        }
        other => {
            return Err(format!(
                "unknown virtio-blk backend '{other}' (expected file, auto, raw, qcow2 or memory)"
            ));
        }
    }
    Ok(())
}

fn resolve_disk_path(path: &str, manifest_dir: &Path) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        manifest_dir.join(path)
    }
}

fn build_virtio_blk_backend(
    config: &VirtioBlkConfig,
    manifest_dir: &Path,
) -> OmniResult<Box<dyn VirtioBackend>> {
    let disk: Box<dyn BlockDevice> = match config.backend.as_str() {
        "file" | "auto" => {
            let path = resolve_disk_path(
                config.path.as_deref().expect("validated path"),
                manifest_dir,
            );
            open_disk(&path)?
        }
        "raw" => {
            let path = resolve_disk_path(
                config.path.as_deref().expect("validated path"),
                manifest_dir,
            );
            Box::new(RawFileDisk::open(&path)?)
        }
        "qcow2" => {
            let path = resolve_disk_path(
                config.path.as_deref().expect("validated path"),
                manifest_dir,
            );
            let base: Box<dyn BlockDevice> = Box::new(Qcow2Disk::open(&path)?);
            Box::new(CowDisk::open(base, &cow_overlay_path(&path))?)
        }
        "memory" => {
            let size = config.size.unwrap_or(64 * 1024);
            Box::new(MemoryDisk::new(vec![0u8; size as usize]))
        }
        other => {
            return Err(OmniError::InvalidConfig(format!(
                "unknown virtio-blk backend '{other}'"
            )))
        }
    };
    Ok(Box::new(VirtioBlk::with_device(disk)))
}

/// Component class metadata and factory for virtio-blk over virtio-mmio.
pub fn virtio_blk_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-virtio-blk", ComponentCategory::Storage)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
        .roles(&[ComponentRole::MmioDevice, ComponentRole::IrqSource])
        .config::<VirtioBlkConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<VirtioBlkConfig>()?;
            let backend = build_virtio_blk_backend(&config, ctx.manifest_dir)?;
            rhetsim_virtio_api::mmio_unit(
                ctx.id.as_str(),
                "rhetsim-io-virtio-blk",
                0,
                VIRTIO_MMIO_SIZE,
                backend,
            )
        })
        .build()
}

rhetsim_kit::register_component!(virtio_blk_class, VIRTIO_BLK_CLASS_REGISTRATION);

/// Typed manifest configuration for a virtio-blk PCI function.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_virtio_blk_pci_config")]
pub struct VirtioBlkPciConfig {
    /// PCI host bridge unit id.
    #[serde(default = "default_pci_bridge_host")]
    pub host: String,
    /// Backend kind (file/auto/raw/qcow2/memory).
    #[serde(default = "default_virtio_blk_backend")]
    pub backend: String,
    /// Disk image path for file-backed backends. `disk` is accepted as a
    /// legacy alias.
    #[serde(default, alias = "disk")]
    pub path: Option<String>,
    /// Image size for the memory backend.
    #[serde(default)]
    pub size: Option<u64>,
    /// Optional virtio-iommu unit id for DMA translation.
    #[serde(default)]
    pub iommu: Option<String>,
}

fn default_pci_bridge_host() -> String {
    "pci0".to_string()
}

fn validate_virtio_blk_pci_config(config: &VirtioBlkPciConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("virtio-blk PCI requires a non-empty host".to_string());
    }
    if config.iommu.as_deref().is_some_and(str::is_empty) {
        return Err("virtio-blk PCI iommu must not be empty".to_string());
    }
    validate_virtio_blk_config(&VirtioBlkConfig {
        backend: config.backend.clone(),
        path: config.path.clone(),
        size: config.size,
    })
}

/// Component class metadata and factory for a virtio-blk PCI function.
pub fn virtio_blk_pci_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-virtio-blk-pci", ComponentCategory::Storage)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
        .roles(&[ComponentRole::MmioDevice])
        .config::<VirtioBlkPciConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<VirtioBlkPciConfig>()?;
            let backend = build_virtio_blk_backend(
                &VirtioBlkConfig {
                    backend: config.backend.clone(),
                    path: config.path.clone(),
                    size: config.size,
                },
                ctx.manifest_dir,
            )?;
            rhetsim_virtio_api::pci_unit(
                ctx.id.as_str(),
                "rhetsim-io-virtio-blk-pci",
                config.host,
                backend,
                config.iommu,
            )
        })
        .build()
}

rhetsim_kit::register_component!(virtio_blk_pci_class, VIRTIO_BLK_PCI_CLASS_REGISTRATION);
