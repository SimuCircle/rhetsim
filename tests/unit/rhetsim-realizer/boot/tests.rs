use rhetsim_core::boot::AssetKind;
use rhetsim_core::boot::LoadedBootAsset;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::digest::sha256;
use rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_core::security::SecurityWorld;
use rhetsim_manifest::boot_plan::DEFAULT_FIRMWARE_OFFSET;
use rhetsim_manifest::boot_plan::DEFAULT_KERNEL_OFFSET;
use rhetsim_manifest::manifest::BootDesc;
use rhetsim_realizer::boot::*;
use std::path::Path;
use std::sync::{Arc, RwLock};

struct Ram {
    data: RwLock<Vec<u8>>,
}

impl MemTarget for Ram {
    fn target_id(&self) -> u32 {
        1
    }
    fn base(&self) -> u64 {
        0
    }
    fn size(&self) -> u64 {
        self.data.read().expect("ram").len() as u64
    }
    fn read(&self, offset: u64, size: MemAccessSize) -> rhetsim_core::error::RhetResult<u64> {
        let data = self.data.read().expect("ram");
        let start = offset as usize;
        let mut value = 0u64;
        for index in 0..size as usize {
            value |= u64::from(data[start + index]) << (index * 8);
        }
        Ok(value)
    }
    fn write(
        &self,
        offset: u64,
        size: MemAccessSize,
        value: u64,
    ) -> rhetsim_core::error::RhetResult<()> {
        let mut data = self.data.write().expect("ram");
        let start = offset as usize;
        for index in 0..size as usize {
            data[start + index] = (value >> (index * 8)) as u8;
        }
        Ok(())
    }
    fn write_bulk(&self, offset: u64, bytes: &[u8]) -> rhetsim_core::error::RhetResult<()> {
        let mut data = self.data.write().expect("ram");
        let start = offset as usize;
        data[start..start + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
}

fn temp_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rhetsim-boot-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn loads_assets_with_resolved_paths_and_default_addresses() {
    let dir = temp_dir("load");
    let firmware = dir.join("fw.bin");
    let kernel = dir.join("Image");
    std::fs::write(&firmware, vec![0x11; 32]).expect("firmware");
    std::fs::write(&kernel, vec![0x22; 16]).expect("kernel");

    let boot = BootDesc {
        firmware: Some("fw.bin".to_string()),
        kernel: Some("Image".to_string()),
        ..BootDesc::default()
    };
    let ctx = load_boot_context(&boot, &dir, 0x8000_0000).expect("load");

    assert_eq!(ctx.assets.len(), 2);
    let fw = ctx.asset(AssetKind::FIRMWARE).expect("firmware asset");
    assert_eq!(fw.path, firmware);
    assert_eq!(fw.addr, 0x8000_0000 + DEFAULT_FIRMWARE_OFFSET);
    assert_eq!(fw.data, vec![0x11; 32]);
    assert_eq!(fw.digest, sha256(&[0x11; 32]));

    let kernel_asset = ctx.asset(AssetKind::KERNEL).expect("kernel asset");
    assert_eq!(kernel_asset.addr, 0x8000_0000 + DEFAULT_KERNEL_OFFSET);
    assert_eq!(kernel_asset.data, vec![0x22; 16]);
    assert!(ctx.asset(AssetKind::INITRD).is_none());
    assert!(ctx.asset(AssetKind::DTB).is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explicit_addresses_override_the_defaults() {
    let dir = temp_dir("addr");
    std::fs::write(dir.join("dtb.dtb"), vec![0u8; 8]).expect("dtb");
    let boot = BootDesc {
        dtb: Some("dtb.dtb".to_string()),
        dtb_addr: Some(0x9F00_0000),
        ..BootDesc::default()
    };
    let ctx = load_boot_context(&boot, &dir, 0x8000_0000).expect("load");
    let dtb = ctx.asset(AssetKind::DTB).expect("dtb asset");
    assert_eq!(dtb.addr, 0x9F00_0000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_assets_are_hard_errors() {
    let dir = temp_dir("missing");
    let boot = BootDesc {
        kernel: Some("nope.bin".to_string()),
        ..BootDesc::default()
    };
    let error = load_boot_context(&boot, &dir, 0).expect_err("missing file");
    assert!(error.to_string().contains("nope.bin"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn address_without_path_is_rejected_for_required_assets() {
    let boot = BootDesc {
        kernel_addr: Some(0x1000),
        ..BootDesc::default()
    };
    let error = load_boot_context(&boot, Path::new("."), 0).expect_err("addr without path");
    assert!(error.to_string().contains("kernel"), "{error}");
}

#[test]
fn initrd_address_without_path_is_ignored_for_disk_root_boots() {
    let boot = BootDesc {
        initrd_addr: Some(0x1000),
        ..BootDesc::default()
    };
    let ctx = load_boot_context(&boot, Path::new("."), 0).expect("initrd hint without path");
    assert!(ctx.assets.is_empty());
    assert!(ctx.asset(AssetKind::INITRD).is_none());
}

#[test]
fn loads_extra_named_assets_at_zero_default_offset() {
    let dir = temp_dir("extra");
    std::fs::write(dir.join("blob.bin"), vec![0x33; 8]).expect("blob");
    let mut extra = std::collections::BTreeMap::new();
    extra.insert(
        "blob".to_string(),
        rhetsim_core::boot::ExtraAssetDesc {
            path: Some("blob.bin".to_string()),
            addr: None,
        },
    );
    let boot = BootDesc {
        extra_assets: extra,
        ..BootDesc::default()
    };
    let ctx = load_boot_context(&boot, &dir, 0x8000_0000).expect("load");
    let asset = ctx.asset("blob").expect("extra asset");
    assert_eq!(asset.kind.name(), "blob");
    assert_eq!(asset.addr, 0x8000_0000);
    assert_eq!(asset.data, vec![0x33; 8]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn empty_boot_loads_an_empty_context() {
    let ctx = load_boot_context(&BootDesc::default(), Path::new("."), 0).expect("empty");
    assert!(ctx.assets.is_empty());
    assert!(ctx.asset(AssetKind::FIRMWARE).is_none());
}

#[test]
fn materializes_assets_into_a_memory_bus() {
    let mut bus = MemBus::new("sys-bus");
    let ram: Arc<dyn MemTarget> = Arc::new(Ram {
        data: RwLock::new(vec![0u8; 0x4000]),
    });
    bus.map(
        ram,
        0x8000_0000,
        rhetsim_core::mem::MemAttrs::rw(),
        Some(vec![0]),
    )
    .expect("map ram");

    let asset = LoadedBootAsset {
        kind: AssetKind::new(AssetKind::FIRMWARE),
        path: Path::new("fw.bin").to_path_buf(),
        addr: 0x8000_0100,
        digest: sha256(&[0x5A; 4]),
        data: vec![0x5A; 4],
    };
    write_asset_to_bus(&bus, &asset).expect("write asset");
    let read_back = bus
        .read_bytes(0x8000_0100, 4, 0, SecurityWorld::Root)
        .expect("read back");
    assert_eq!(read_back, vec![0x5A; 4]);
}
