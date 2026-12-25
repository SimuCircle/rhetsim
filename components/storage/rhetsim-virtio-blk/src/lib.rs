//! virtio-blk device backend.
//!
//! Exposes a [`BlockDevice`] image through the virtio-pci block device. Disk
//! formats (in-memory, raw file, qcow2 + COW overlay) live in
//! `rhetsim-disk-image` so other block transports can share them.

pub mod system_desc;

use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::GuestMem;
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
/// Per-chain transfer budget (guest data descriptors).
const MAX_CHAIN_BYTES: u64 = 16 << 20;
/// Per-notify cumulative transfer budget across queued chains.
const MAX_NOTIFY_BYTES: u64 = 64 << 20;

pub const VIRTQ_DESC_F_WRITE: u16 = 2;
pub const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
pub const VIRTIO_BLK_S_OK: u8 = 0;
pub const VIRTIO_BLK_S_IOERR: u8 = 1;
pub const VIRTIO_BLK_S_UNSUPP: u8 = 2;

pub struct VirtioBlk {
    disk: Box<dyn BlockDevice>,
    notify_bytes_remaining: u64,
}

impl VirtioBlk {
    /// Create a device over an in-memory image (volatile writes).
    pub fn new(disk: Vec<u8>) -> Self {
        Self {
            disk: Box::new(MemoryDisk::new(disk)),
            notify_bytes_remaining: MAX_NOTIFY_BYTES,
        }
    }

    /// Create a device over a raw or qcow2 image file.
    ///
    /// Raw images are written in place. qcow2 images stay read-only; guest
    /// writes go to a `<image>.cow` overlay that persists across runs.
    pub fn from_path(path: &Path) -> RhetResult<Self> {
        Ok(Self {
            disk: open_disk(path)?,
            notify_bytes_remaining: MAX_NOTIFY_BYTES,
        })
    }

    pub fn with_device(disk: Box<dyn BlockDevice>) -> Self {
        Self {
            disk,
            notify_bytes_remaining: MAX_NOTIFY_BYTES,
        }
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
    ) -> RhetResult<Option<u32>> {
        if chain.len() < 2 {
            return Ok(Some(0));
        }
        let header_desc = &chain[0];
        if header_desc.flags & VIRTQ_DESC_F_WRITE != 0 || header_desc.len < 16 {
            return Err(RhetError::InvalidConfig(
                "virtio-blk request header must be device-readable and at least 16 bytes".into(),
            ));
        }
        let Some(status_index) = chain
            .iter()
            .enumerate()
            .skip(1)
            .rev()
            .find_map(|(index, desc)| (desc.flags & VIRTQ_DESC_F_WRITE != 0).then_some(index))
        else {
            return Err(RhetError::InvalidConfig(
                "virtio-blk request has no device-writable status descriptor after the header"
                    .into(),
            ));
        };
        if status_index + 1 != chain.len() {
            return Err(RhetError::InvalidConfig(
                "virtio-blk status descriptor must be the final chain entry".into(),
            ));
        }
        if chain[status_index].len == 0 {
            return Err(RhetError::InvalidConfig(
                "virtio-blk status descriptor must be at least 1 byte".into(),
            ));
        }
        let header = mem.read_guest(header_desc.addr, 16)?;
        let request = u32::from_le_bytes(header[0..4].try_into().unwrap());
        let sector = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let total_bytes = chain
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != 0 && *index != status_index)
            .try_fold(0u64, |total, (_, desc)| {
                total.checked_add(u64::from(desc.len))
            })
            .ok_or_else(|| {
                RhetError::InvalidConfig("virtio-blk chain byte count overflows".into())
            })?;
        if total_bytes > MAX_CHAIN_BYTES || total_bytes > self.notify_bytes_remaining {
            if request == 0 {
                mem.write_guest(chain[status_index].addr, &[VIRTIO_BLK_S_IOERR])?;
                return Ok(Some(1));
            }
            return Err(RhetError::InvalidConfig(format!(
                "virtio-blk transfer of {total_bytes} bytes exceeds chain/notify budget"
            )));
        }
        self.notify_bytes_remaining -= total_bytes;
        let mut status = VIRTIO_BLK_S_OK;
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
                        status = VIRTIO_BLK_S_IOERR;
                        break;
                    }
                    let mut buffer = vec![0u8; desc.len as usize];
                    if self.disk.read_at(position, &mut buffer).is_err() {
                        status = VIRTIO_BLK_S_IOERR;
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
                        return Err(RhetError::InvalidState(
                            "virtio-blk descriptor exceeds the 16MiB transfer cap".to_string(),
                        ));
                    }
                    let data = mem.read_guest(desc.addr, desc.len as usize)?;
                    if self.disk.write_at(position, &data).is_err() {
                        status = VIRTIO_BLK_S_IOERR;
                        break;
                    }
                    position += data.len() as u64;
                }
            }
            4 => {
                if self.disk.flush().is_err() {
                    status = VIRTIO_BLK_S_IOERR;
                }
            }
            _ => status = VIRTIO_BLK_S_UNSUPP,
        }
        mem.write_guest(chain[status_index].addr, &[status])?;
        Ok(Some(if request == 0 { written } else { 1 }))
    }

    fn begin_notify(&mut self) {
        self.notify_bytes_remaining = MAX_NOTIFY_BYTES;
    }

    fn reset(&mut self) {
        self.notify_bytes_remaining = MAX_NOTIFY_BYTES;
        if let Err(error) = self.disk.flush() {
            eprintln!("virtio-blk: flush on reset failed: {error}");
        }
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
            if let Some(size) = config.size {
                rhetsim_kit::behavior::validate_memory_size(size)?;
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
) -> RhetResult<Box<dyn VirtioBackend>> {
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
            rhetsim_kit::behavior::validate_memory_size(size).map_err(RhetError::InvalidConfig)?;
            let size = usize::try_from(size).map_err(|_| {
                RhetError::InvalidConfig(format!(
                    "virtio-blk memory backend size {size} does not fit host usize"
                ))
            })?;
            Box::new(MemoryDisk::new(vec![0u8; size]))
        }
        other => {
            return Err(RhetError::InvalidConfig(format!(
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
        .behavior(
            rhetsim_kit::behavior::ComponentBehavior::new()
                .with_system_description(rhetsim_kit::system_desc::SystemDescriptionBehavior {
                    formats: system_desc::behavior_formats(),
                    interrupt_spec: None,
                })
                .with_attach(rhetsim_kit::behavior::AttachRole::BlockMmio),
        )
        .unit_caps_from(rhetsim_virtio_api::mmio_unit_declared_caps)
        .roles(&[
            ComponentRole::MmioDevice,
            ComponentRole::IrqSource,
            ComponentRole::SystemDescriber,
        ])
        .system_describer(system_desc::describer)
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
    /// Optional IrqDomain boundary id for MSI/MSI-X routing.
    #[serde(default)]
    pub irq_domain: Option<String>,
    /// Stream id used with `irq_domain` routes (defaults to 0).
    #[serde(default)]
    pub stream_id: Option<u32>,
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
    if config.irq_domain.as_deref().is_some_and(str::is_empty) {
        return Err("virtio-blk PCI irq_domain must not be empty".to_string());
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
        .behavior(
            rhetsim_kit::behavior::ComponentBehavior::new()
                .with_attach(rhetsim_kit::behavior::AttachRole::BlockPci),
        )
        .unit_caps_from(rhetsim_virtio_api::pci_unit_declared_caps)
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
                rhetsim_virtio_api::VirtioPciBindings {
                    iommu: config.iommu,
                    irq_domain: config.irq_domain,
                    stream_id: config.stream_id,
                },
            )
        })
        .build()
}

rhetsim_kit::register_component!(virtio_blk_pci_class, VIRTIO_BLK_PCI_CLASS_REGISTRATION);
