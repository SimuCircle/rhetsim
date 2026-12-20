//! Standalone inner OS boot asset placement tests.

use super::*;
use crate::helpers::*;

fn inner_os_asset(kind: &str, addr: u64, data: Vec<u8>) -> LoadedBootAsset {
    LoadedBootAsset {
        kind: AssetKind::new(kind),
        path: PathBuf::from(format!("<test:{kind}>")),
        addr,
        data,
        digest: [0u8; 32],
    }
}

fn inner_os_asset_mut<'a>(ctx: &'a mut BootContext, kind: &str) -> &'a mut LoadedBootAsset {
    ctx.assets
        .iter_mut()
        .find(|asset| asset.kind.name() == kind)
        .expect("inner OS asset")
}

fn tiny_inner_os_boot_context() -> BootContext {
    BootContext {
        desc: BootDesc::default(),
        assets: vec![
            inner_os_asset(AssetKind::FIRMWARE, INNER_OS_FW_ADDR, vec![0u8; 4]),
            inner_os_asset(AssetKind::KERNEL, INNER_OS_KERNEL_ADDR, vec![0u8; 4]),
            inner_os_asset(AssetKind::DTB, INNER_OS_DTB_ADDR, vec![0u8; 4]),
            inner_os_asset(AssetKind::INITRD, INNER_OS_INITRD_ADDR, vec![0u8; 4]),
        ],
    }
}

#[test]
fn inner_os_uses_64m_and_limits_dma_to_the_shared_window() {
    let recorder = Arc::new(Recorder::default());
    let mut device = RiscvSocDevice::new_with_options(
        (1, 0, 7),
        recorder,
        RiscvSocOptions {
            inner_os: Some(Arc::new(tiny_inner_os_boot_context())),
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .unwrap();

    assert_eq!(
        device.inner_mem.size(),
        INNER_OS_DRAM_SIZE as u64,
        "inner OS mode must use 64 MiB of DRAM"
    );
    assert_eq!(
        read_u32(&mut device, DMA_INNER_SIZE_OFFSET),
        INNER_OS_DMA_INNER_SIZE
    );
    assert_eq!(
        read_u64(&mut device, DMA_CAPS_OFFSET) >> 32,
        u64::from(INNER_OS_DMA_INNER_SIZE)
    );
    assert_eq!(read_u64(&mut device, DMA_INNER_BASE_OFFSET), DMA_INNER_BASE);
}

#[test]
fn inner_os_places_preloaded_assets_at_their_boot_context_addresses() {
    let recorder = Arc::new(Recorder::default());
    let mut ctx = tiny_inner_os_boot_context();
    let shifted_kernel = INNER_OS_KERNEL_ADDR + 0x1000;
    inner_os_asset_mut(&mut ctx, AssetKind::FIRMWARE).data = b"fw".to_vec();
    let kernel = inner_os_asset_mut(&mut ctx, AssetKind::KERNEL);
    kernel.addr = shifted_kernel;
    kernel.data = b"kernel".to_vec();
    inner_os_asset_mut(&mut ctx, AssetKind::DTB).data = b"dtb".to_vec();
    inner_os_asset_mut(&mut ctx, AssetKind::INITRD).data = b"initrd".to_vec();
    let device = RiscvSocDevice::new_with_options(
        (1, 0, 10),
        recorder,
        RiscvSocOptions {
            inner_os: Some(Arc::new(ctx)),
            ..RiscvSocOptions::default()
        },
    )
    .unwrap();

    let cases: [(u64, &[u8]); 4] = [
        (INNER_OS_FW_ADDR, b"fw"),
        (shifted_kernel, b"kernel"),
        (INNER_OS_DTB_ADDR, b"dtb"),
        (INNER_OS_INITRD_ADDR, b"initrd"),
    ];
    for (addr, expected) in cases {
        let mut actual = vec![0u8; expected.len()];
        device
            .inner_mem
            .read_bytes(addr - INNER_DRAM_BASE, &mut actual)
            .unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn inner_os_rejects_images_that_overlap_or_do_not_fit() {
    let recorder: Arc<dyn MsiSender> = Arc::new(Recorder::default());
    let mut overlapping = tiny_inner_os_boot_context();
    inner_os_asset_mut(&mut overlapping, AssetKind::FIRMWARE).data =
        vec![0u8; (INNER_OS_KERNEL_ADDR - INNER_OS_FW_ADDR + 4) as usize];
    let error = RiscvSocDevice::new_with_options(
        (1, 0, 8),
        Arc::clone(&recorder),
        RiscvSocOptions {
            inner_os: Some(Arc::new(overlapping)),
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .err()
    .expect("overlapping images must be rejected");
    assert!(format!("{error}").contains("overlap"));

    let mut empty = tiny_inner_os_boot_context();
    inner_os_asset_mut(&mut empty, AssetKind::KERNEL)
        .data
        .clear();
    let error = RiscvSocDevice::new_with_options(
        (1, 0, 9),
        recorder,
        RiscvSocOptions {
            inner_os: Some(Arc::new(empty)),
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .err()
    .expect("empty images must be rejected");
    assert!(format!("{error}").contains("empty"));
}

#[test]
fn inner_os_requires_all_preloaded_boot_assets() {
    let recorder: Arc<dyn MsiSender> = Arc::new(Recorder::default());
    let mut missing = tiny_inner_os_boot_context();
    missing
        .assets
        .retain(|asset| asset.kind.name() != AssetKind::KERNEL);
    let error = RiscvSocDevice::new_with_options(
        (1, 0, 11),
        recorder,
        RiscvSocOptions {
            inner_os: Some(Arc::new(missing)),
            ..RiscvSocOptions::default()
        },
    )
    .err()
    .expect("missing boot assets must be rejected");
    assert!(format!("{error}").contains("kernel"));
}
