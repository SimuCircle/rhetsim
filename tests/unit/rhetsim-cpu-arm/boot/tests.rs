//! AArch64 BootProtocol tests: image formats, startup state and spin-table.

#[path = "../../../support/mod.rs"]
mod support;

use rhetsim_core::backend::ExecutionBackend;
use rhetsim_core::boot::{AssetKind, BootContext, BootDesc, LoadedBootAsset};
use rhetsim_core::bus::irq_bus::IrqRouter;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::unit::RealizeCtx;
use rhetsim_cpu_arm::isa::arch::ExceptionLevel;
use rhetsim_cpu_arm::ArmCpu;
use rhetsim_kit::boot::BootProtocol;
use rhetsim_kit::unit::Unit;
use std::path::PathBuf;
use support::cpu::arm_cpu_with_ram;

const MEM_BASE: u64 = 0x8000_0000;
const MEM_SIZE: usize = 0x1_0000;

fn asset(kind: &str, addr: u64, data: &[u8]) -> LoadedBootAsset {
    LoadedBootAsset {
        kind: AssetKind::new(kind),
        path: PathBuf::from(format!("<test:{kind}>")),
        addr,
        data: data.to_vec(),
        digest: [0; 32],
    }
}

fn boot_context(assets: Vec<LoadedBootAsset>) -> BootContext {
    BootContext {
        desc: BootDesc::default(),
        assets,
    }
}

fn realize(cpu: &mut ArmCpu, hart: u32) {
    let mut irq = IrqRouter::new();
    let registry = UnitRegistry::new();
    let mut ctx = RealizeCtx {
        mem_bus: None,
        dma_ports: None,
        translation_domains: None,
        irq_domains: None,
        irq_router: &mut irq,
        registry: &registry,
        shared_providers: &[],
        shared_timers: &[],
        hart_id: Some(hart),
        initiator_id: 0,
        world: Default::default(),
    };
    cpu.realize(&mut ctx).expect("realize AArch64 CPU");
}

fn arm64_image(text_offset: u64, body: &[u8], flags: u64) -> Vec<u8> {
    let mut image = vec![0u8; 64 + body.len()];
    let image_size = image.len() as u64;
    image[8..16].copy_from_slice(&text_offset.to_le_bytes());
    image[16..24].copy_from_slice(&image_size.to_le_bytes());
    image[24..32].copy_from_slice(&flags.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    image[64..].copy_from_slice(body);
    image
}

fn encode_elf64(entry: u64, segments: &[(u64, u64, &[u8])]) -> Vec<u8> {
    let phoff = 64usize;
    let phentsize = 56usize;
    let data_off = 0x100usize;
    let total_data: usize = segments.iter().map(|(_, _, data)| data.len()).sum();
    let mut buf = vec![0u8; data_off + total_data];
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // ELFCLASS64
    buf[5] = 1; // ELFDATA2LSB
    buf[6] = 1; // EV_CURRENT
    buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    buf[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    buf[24..32].copy_from_slice(&entry.to_le_bytes());
    buf[32..40].copy_from_slice(&(phoff as u64).to_le_bytes());
    buf[52..54].copy_from_slice(&64u16.to_le_bytes());
    buf[54..56].copy_from_slice(&(phentsize as u16).to_le_bytes());
    buf[56..58].copy_from_slice(&(segments.len() as u16).to_le_bytes());
    let mut data_cursor = data_off;
    for (index, (vaddr, memsz, data)) in segments.iter().enumerate() {
        let ph = phoff + index * phentsize;
        buf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        buf[ph + 4..ph + 8].copy_from_slice(&6u32.to_le_bytes()); // R/W
        buf[ph + 8..ph + 16].copy_from_slice(&(data_cursor as u64).to_le_bytes());
        buf[ph + 16..ph + 24].copy_from_slice(&vaddr.to_le_bytes());
        buf[ph + 24..ph + 32].copy_from_slice(&vaddr.to_le_bytes());
        buf[ph + 32..ph + 40].copy_from_slice(&(data.len() as u64).to_le_bytes());
        buf[ph + 40..ph + 48].copy_from_slice(&memsz.to_le_bytes());
        buf[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes());
        buf[data_cursor..data_cursor + data.len()].copy_from_slice(data);
        data_cursor += data.len();
    }
    buf
}

#[test]
fn flat_kernel_handoff_applies_startup_state_and_x0_dtb() {
    let mut cpu = arm_cpu_with_ram("boot-flat", MEM_SIZE, MEM_BASE);
    let kernel = [0x11, 0x22, 0x33, 0x44];
    let dtb = [0xd0, 0x0d, 0xfe, 0xed];
    let initrd = [0x55, 0x66, 0x77];
    let ctx = boot_context(vec![
        asset(AssetKind::KERNEL, MEM_BASE + 0x2000, &kernel),
        asset(AssetKind::INITRD, MEM_BASE + 0x9000, &initrd),
        asset(AssetKind::DTB, MEM_BASE + 0x8000, &dtb),
    ]);
    cpu.prepare_boot(&ctx).expect("prepare flat boot");
    realize(&mut cpu, 0);

    assert_eq!(cpu.pc(), MEM_BASE + 0x2000);
    assert_eq!(cpu.reg(0), MEM_BASE + 0x8000);
    assert_eq!(cpu.el(), ExceptionLevel::El1);
    assert!(cpu.pstate.sp_sel);
    assert_eq!(cpu.pstate.daif & 0x3C0, 0x3C0);
    assert_eq!(cpu.pstate.nzcv, 0);
    assert_eq!(cpu.sysregs.sctlr_el1 & 1, 0);
    assert!(!cpu.is_halted());
    assert_eq!(cpu.read_memory(MEM_BASE + 0x2000, 4), 0x4433_2211);
    assert_eq!(cpu.read_memory(MEM_BASE + 0x8000, 4), 0xEDFE_0DD0);
    assert_eq!(cpu.read_memory(MEM_BASE + 0x9000, 4), 0x0077_6655);
}

#[test]
fn arm64_image_honours_text_offset_and_validates_header() {
    let mut cpu = arm_cpu_with_ram("boot-image", MEM_SIZE, MEM_BASE);
    let image = arm64_image(0x1000, &[1, 2, 3, 4, 5, 6, 7, 8], 0);
    let entry = cpu
        .load_aux_image(&image, MEM_BASE + 0x2000)
        .expect("load ARM64 Image");
    assert_eq!(entry, MEM_BASE + 0x3000);
    assert_eq!(cpu.read_memory(entry, 4), 0);
    assert_eq!(
        cpu.read_memory(entry + 64, 4),
        u32::from_le_bytes([1, 2, 3, 4]) as u64
    );

    let ctx = boot_context(vec![
        asset(AssetKind::KERNEL, MEM_BASE + 0x2000, &image),
        asset(AssetKind::DTB, MEM_BASE + 0x8000, &[0; 8]),
    ]);
    cpu.prepare_boot(&ctx).expect("prepare ARM64 Image boot");
    realize(&mut cpu, 0);
    assert_eq!(cpu.pc(), MEM_BASE + 0x3000);
    assert_eq!(cpu.reg(0), MEM_BASE + 0x8000);

    let big_endian = arm64_image(0, &[0; 4], 1);
    let error = cpu
        .load_aux_image(&big_endian, MEM_BASE)
        .expect_err("big-endian image rejected");
    assert!(error.to_string().contains("big-endian"), "{error}");

    let bad_size = {
        let mut image = arm64_image(0, &[0; 4], 0);
        image[16..24].copy_from_slice(&32u64.to_le_bytes());
        image
    };
    let error = cpu
        .load_aux_image(&bad_size, MEM_BASE)
        .expect_err("undersized image_size rejected");
    assert!(error.to_string().contains("image_size"), "{error}");

    let mut zero_tail = arm64_image(0, &[1, 2, 3, 4], 0);
    zero_tail[16..24].copy_from_slice(&0x2000u64.to_le_bytes());
    let aux_base = MEM_BASE + 0x6000;
    cpu.mem_write(aux_base + 0x1000, 8, u64::MAX).unwrap();
    let entry = cpu
        .load_aux_image(&zero_tail, aux_base)
        .expect("image_size larger than file zero-fills BSS");
    assert_eq!(entry, aux_base);
    assert_eq!(cpu.read_memory(aux_base + 0x1000, 8), 0);
}

#[test]
fn arm64_image_boot_loads_initrd_and_enters_image() {
    let mut cpu = arm_cpu_with_ram("boot-image-initrd", MEM_SIZE, MEM_BASE);
    let initrd = [0x55, 0x66, 0x77, 0x88];
    let image = arm64_image(0x1000, &[0x11, 0x22, 0x33, 0x44], 0);
    let ctx = boot_context(vec![
        asset(AssetKind::KERNEL, MEM_BASE + 0x2000, &image),
        asset(AssetKind::INITRD, MEM_BASE + 0x9000, &initrd),
        asset(AssetKind::DTB, MEM_BASE + 0x8000, &[0; 8]),
    ]);
    cpu.prepare_boot(&ctx)
        .expect("prepare ARM64 Image + initrd boot");
    realize(&mut cpu, 0);
    assert_eq!(cpu.pc(), MEM_BASE + 0x3000);
    assert_eq!(cpu.reg(0), MEM_BASE + 0x8000);
    assert_eq!(cpu.read_memory(MEM_BASE + 0x9000, 4), 0x8877_6655);
    assert_eq!(cpu.read_memory(MEM_BASE + 0x3000 + 64, 4), 0x4433_2211);
}

#[test]
fn elf_kernel_loads_segments_and_zeroes_bss() {
    let mut cpu = arm_cpu_with_ram("boot-elf", MEM_SIZE, MEM_BASE);
    cpu.mem_write(MEM_BASE + 0x2000, 8, u64::MAX).unwrap();
    cpu.mem_write(MEM_BASE + 0x2010, 8, u64::MAX).unwrap();
    let image = encode_elf64(
        MEM_BASE + 0x2000,
        &[
            (MEM_BASE + 0x2000, 12, &[1, 2, 3, 4]),
            (MEM_BASE + 0x2010, 8, &[]),
        ],
    );
    let ctx = boot_context(vec![
        asset(AssetKind::KERNEL, MEM_BASE, &image),
        asset(AssetKind::DTB, MEM_BASE + 0x8000, &[0; 8]),
    ]);
    cpu.prepare_boot(&ctx).expect("prepare ELF boot");
    realize(&mut cpu, 0);
    assert_eq!(cpu.pc(), MEM_BASE + 0x2000);
    assert_eq!(cpu.read_memory(MEM_BASE + 0x2000, 4), 0x0403_0201);
    assert_eq!(cpu.read_memory(MEM_BASE + 0x2004, 8), 0);
    assert_eq!(cpu.read_memory(MEM_BASE + 0x2010, 8), 0);

    let malformed = {
        let mut image = encode_elf64(MEM_BASE, &[(MEM_BASE, 2, &[1, 2, 3, 4])]);
        let ph = 64usize;
        image[ph + 40..ph + 48].copy_from_slice(&2u64.to_le_bytes());
        image
    };
    let error = cpu
        .load_aux_image(&malformed, 0)
        .expect_err("filesz > memsz rejected");
    assert!(error.to_string().contains("filesz"), "{error}");
}

#[test]
fn boot_rejects_missing_dtb_empty_assets_and_unbacked_ranges() {
    let mut cpu = arm_cpu_with_ram("boot-errors", MEM_SIZE, MEM_BASE);
    let no_dtb = boot_context(vec![asset(AssetKind::KERNEL, MEM_BASE + 0x2000, &[0; 4])]);
    let error = cpu.prepare_boot(&no_dtb).expect_err("missing DTB");
    assert!(error.to_string().contains("dtb"), "{error}");

    let empty = boot_context(vec![
        asset(AssetKind::KERNEL, MEM_BASE + 0x2000, &[]),
        asset(AssetKind::DTB, MEM_BASE + 0x8000, &[0; 8]),
    ]);
    let error = cpu.prepare_boot(&empty).expect_err("empty kernel");
    assert!(error.to_string().contains("empty"), "{error}");

    let below = cpu
        .load_aux_image(&[0; 4], MEM_BASE - 4)
        .expect_err("below mem_base");
    assert!(below.to_string().contains("below mem_base"), "{below}");
    let past_end = cpu
        .load_aux_image(&[0; 64], MEM_BASE + MEM_SIZE as u64 - 32)
        .expect_err("beyond DRAM");
    assert!(
        past_end
            .to_string()
            .contains("not backed by writable memory"),
        "{past_end}"
    );
}

#[test]
fn secondary_hart_waits_on_spin_table_mailbox_until_released() {
    // MOVZ X0, #7; B .  (a small architectural body instead of a halt word)
    let entrance: Vec<u8> = [0xD280_00E0u32, 0x1400_0000]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let dtb = [0xd0, 0x0d, 0xfe, 0xed];
    let ctx = boot_context(vec![
        asset(AssetKind::KERNEL, MEM_BASE + 0x2000, &entrance),
        asset(AssetKind::DTB, MEM_BASE + 0x8000, &dtb),
    ]);

    let mut primary = arm_cpu_with_ram("boot-primary", MEM_SIZE, MEM_BASE);
    primary.prepare_boot(&ctx).expect("primary boot");
    realize(&mut primary, 0);
    assert_eq!(primary.pc(), MEM_BASE + 0x2000);
    assert_eq!(primary.reg(0), MEM_BASE + 0x8000);

    let entry = MEM_BASE + 0x2000;
    let mut secondary = arm_cpu_with_ram("boot-secondary", MEM_SIZE, MEM_BASE);
    secondary.prepare_boot(&ctx).expect("secondary boot");
    realize(&mut secondary, 1);
    let mailbox = secondary.spin_table_release_addr(1);
    assert_eq!(mailbox, MEM_BASE + 0x1008);
    assert_eq!(secondary.reg(0), 0);
    assert_eq!(secondary.exec(100).expect("parked"), 0);
    assert!(!secondary.is_halted());

    secondary.mem_write(mailbox, 8, entry).unwrap();
    secondary.exec(100).expect("released");
    assert!(!secondary.is_halted());
    assert_eq!(secondary.reg(0), 7);
    assert_eq!(secondary.pc(), entry + 4);
}
