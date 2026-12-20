//! Generic-platform bare-metal AArch64 boot tests.
//!
//! The manifests contain only catalog kinds and behavior metadata; no
//! platform code has ARM-specific branches.

#[path = "../support/mod.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn temp_dir(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-arm-boot-{name}-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run(args: &[&str]) -> Output {
    Command::new(support::cli_bin())
        .args(args)
        .output()
        .expect("run rhetsim")
}

fn movz_x(rd: u32, imm16: u32, hw: u32) -> u32 {
    0xD280_0000 | (hw << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

fn movk_x(rd: u32, imm16: u32, hw: u32) -> u32 {
    0xF280_0000 | (hw << 21) | ((imm16 & 0xFFFF) << 5) | rd
}

fn movz_w(rd: u32, imm16: u32) -> u32 {
    0x5280_0000 | ((imm16 & 0xFFFF) << 5) | rd
}

fn add_x(rd: u32, rn: u32, imm12: u32) -> u32 {
    assert!(imm12 <= 0xFFF, "ADD immediate must fit 12 bits");
    0x9100_0000 | (imm12 << 10) | (rn << 5) | rd
}

fn strb_wt(wn: u32, rn: u32) -> u32 {
    0x3900_0000 | (rn << 5) | wn
}

fn ldrb_wt(wn: u32, rn: u32, imm12: u32) -> u32 {
    0x3940_0000 | ((imm12 & 0xFFF) << 10) | (rn << 5) | wn
}

fn wrap_arm64_image(code: &[u32]) -> Vec<u8> {
    let mut image = vec![0u8; 64];
    image[0..4].copy_from_slice(&b(16).to_le_bytes());
    let image_size = (64 + code.len() * 4) as u64;
    image[8..16].copy_from_slice(&0x1000u64.to_le_bytes());
    image[16..24].copy_from_slice(&image_size.to_le_bytes());
    image[24..32].copy_from_slice(&0u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    image.extend_from_slice(&bytes(code));
    image
}

fn str_wt(wn: u32, rn: u32) -> u32 {
    0xB900_0000 | (rn << 5) | wn
}

fn str_xt(xt: u32, rn: u32) -> u32 {
    0xF900_0000 | (rn << 5) | xt
}

fn ldr_xt(xt: u32, rn: u32) -> u32 {
    0xF940_0000 | (rn << 5) | xt
}

fn cbz_xt(xt: u32, offset: i32) -> u32 {
    0xB400_0000 | (((offset as u32) & 0x7FFFF) << 5) | xt
}

fn b(offset: i32) -> u32 {
    0x1400_0000 | ((offset as u32) & 0x03FF_FFFF)
}

fn write_uart_bytes(insns: &mut Vec<u32>, bytes: &[u8]) {
    // x2 holds the UART base.
    for &byte in bytes {
        insns.push(movz_w(1, u32::from(byte)));
        insns.push(strb_wt(1, 2));
    }
}

fn finish_to_sifive_test(insns: &mut Vec<u32>, finisher: u32) {
    insns.push(movz_x(3, 0x10, 1)); // 0x0010_0000
    insns.push(movz_w(4, finisher));
    insns.push(str_wt(4, 3));
}

fn bytes(insns: &[u32]) -> Vec<u8> {
    insns.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn bare_metal_program(marker: &[u8]) -> Vec<u8> {
    let mut insns = vec![movz_x(2, 0x1000, 1)]; // UART @ 0x1000_0000
    write_uart_bytes(&mut insns, marker);
    finish_to_sifive_test(&mut insns, 0x5555);
    insns.push(b(0));
    bytes(&insns)
}

fn arm64_image_program(marker: &[u8]) -> Vec<u8> {
    let mut code = vec![
        movz_x(2, 0x1000, 1),
        movz_x(5, 0x8000, 1),
        movk_x(5, 0x1008, 0), // touch the spin-table page (0x8000_1008)
        str_xt(5, 5),
    ];
    write_uart_bytes(&mut code, marker);
    finish_to_sifive_test(&mut code, 0x5555);
    code.push(b(0));
    let mut image = vec![0u8; 64];
    // Branch from the header to the payload at offset 64.
    image[0..4].copy_from_slice(&b(16).to_le_bytes());
    let image_size = (64 + code.len() * 4) as u64;
    image[8..16].copy_from_slice(&0x1000u64.to_le_bytes()); // text_offset
    image[16..24].copy_from_slice(&image_size.to_le_bytes());
    image[24..32].copy_from_slice(&0u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    image.extend_from_slice(&bytes(&code));
    image
}

fn smp_program() -> Vec<u8> {
    const KERNEL: u64 = 0x8020_0000;
    let mut primary = vec![movz_x(2, 0x1000, 1)];
    write_uart_bytes(&mut primary, b"P\n");
    // x5 = spin-table release mailbox for hart 1 (base 0x8000_1000 + 8).
    primary.push(movz_x(5, 0x8000, 1));
    primary.push(movk_x(5, 0x1008, 0));
    let secondary_movz = primary.len();
    primary.push(0); // MOVZ X6, KERNEL>>16 placeholder
    primary.push(0); // ADD X6, X6, secondary_offset placeholder
    primary.push(str_xt(6, 5));
    primary.push(movz_x(7, 0x8000, 1)); // shared flag at 0x8000_0000
    primary.push(ldr_xt(8, 7));
    primary.push(cbz_xt(8, -1));
    finish_to_sifive_test(&mut primary, 0x5555);
    primary.push(b(0));

    let secondary_offset = primary.len() * 4;
    primary[secondary_movz] = movz_x(6, (KERNEL >> 16) as u32, 1);
    primary[secondary_movz + 1] = add_x(6, 6, secondary_offset as u32);

    let mut secondary = vec![movz_x(2, 0x1000, 1)];
    write_uart_bytes(&mut secondary, b"S\n");
    secondary.push(movz_x(7, 0x8000, 1));
    secondary.push(movz_w(8, 1));
    secondary.push(str_wt(8, 7));
    secondary.push(b(0));

    let mut all = primary;
    all.extend_from_slice(&secondary);
    bytes(&all)
}

fn write_manifest(dir: &Path, cpus: u32, kernel_name: &str, extra_boot: &str) {
    let cpu_units = (0..cpus)
        .map(|index| {
            format!(
                r#"
[[units]]
id = "cpu{index}"
kind = "rhetsim-cpu-arm"
[units.config]
mem_base = 0x80000000
"#
            )
        })
        .collect::<String>();
    let initiators = (0..cpus)
        .map(|index| format!("\"cpu{index}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let gic_irqs = cpus as u64 * 0x20000 + 0x10000;
    let manifest = format!(
        r#"name = "arm-baremetal-platform"

[boot]
kernel = "{kernel_name}"
{extra_boot}

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 0x80000000
size_mb = 16

[[units]]
id = "gic0"
kind = "rhetsim-intc-gicv3"
[units.config]
base = 0x08000000
num_cpus = {cpus}

{cpu_units}

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
[units.config]
base = 0x10000000

[[units]]
id = "test0"
kind = "rhetsim-misc-sifive-test"
[units.config]
base = 0x00100000

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = [{initiators}]
targets = [
  {{ unit = "dram0", base = 0x80000000, size = 16777216 }},
  {{ unit = "gic0", base = 0x08000000, size = {gic_irqs} }},
  {{ unit = "uart0", base = 0x10000000, size = 4096 }},
  {{ unit = "test0", base = 0x00100000, size = 4096 }},
]
"#
    );
    std::fs::write(dir.join("manifest.toml"), manifest).expect("write manifest");
}

#[test]
fn arm_bare_metal_boots_through_generic_platform() {
    let dir = temp_dir("flat");
    let marker = b"ARM_BARE_METAL_OK\n";
    std::fs::write(dir.join("kernel.bin"), bare_metal_program(marker)).expect("write kernel");
    write_manifest(&dir, 1, "kernel.bin", "");
    let manifest = dir.join("manifest.toml");
    let output = run(&[
        manifest.to_str().expect("manifest path"),
        "--batch",
        "--steps",
        "1000000",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(output.stdout, marker);
    assert!(
        stderr.contains("Boot SUCCESS: guest powered off"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn arm_manifest_only_soc_validates_dry_runs_and_boots() {
    let dir = temp_dir("manifest-only");
    let marker = b"MANIFEST_ONLY_OK\n";
    std::fs::write(dir.join("kernel.bin"), bare_metal_program(marker)).expect("write kernel");
    write_manifest(&dir, 1, "kernel.bin", "");
    let manifest = dir.join("manifest.toml");
    let path = manifest.to_str().expect("manifest path");

    let validated = run(&["validate", path]);
    let stderr = String::from_utf8_lossy(&validated.stderr);
    assert!(validated.status.success(), "{stderr}");
    assert!(
        String::from_utf8_lossy(&validated.stdout).contains("valid: arm-baremetal-platform"),
        "{}",
        String::from_utf8_lossy(&validated.stdout)
    );

    let dry = run(&["run", path, "--dry-run"]);
    let stderr = String::from_utf8_lossy(&dry.stderr);
    assert!(dry.status.success(), "{stderr}");
    assert!(
        String::from_utf8_lossy(&dry.stdout)
            .contains("Boot asset plan for 'arm-baremetal-platform':"),
        "{}",
        String::from_utf8_lossy(&dry.stdout)
    );

    let booted = run(&[path, "--batch", "--steps", "1000000"]);
    let stderr = String::from_utf8_lossy(&booted.stderr);
    assert!(booted.status.success(), "{stderr}");
    assert_eq!(booted.stdout, marker);
    assert!(
        stderr.contains("Boot SUCCESS: guest powered off"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn arm64_image_with_initrd_boots_through_generic_platform() {
    let dir = temp_dir("image");
    let marker = b"ARM64_IMAGE_OK\n";
    std::fs::write(dir.join("Image"), arm64_image_program(marker)).expect("write Image");
    std::fs::write(dir.join("initrd.cpio"), b"070701INITRD").expect("write initrd");
    write_manifest(
        &dir,
        1,
        "Image",
        "initrd = \"initrd.cpio\"\ninitrd_addr = 0x80C00000\nappend = \"console=ttyAMA0\"",
    );
    let manifest = dir.join("manifest.toml");
    let output = run(&[
        manifest.to_str().expect("manifest path"),
        "--batch",
        "--steps",
        "1000000",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(output.stdout, marker);
    assert!(
        stderr.contains("DTB     @ 0x80FFF000") || stderr.contains("generated"),
        "{stderr}"
    );
    assert!(
        stderr.contains("Boot SUCCESS: guest powered off"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn arm_smp_two_harts_release_through_spin_table() {
    let dir = temp_dir("smp");
    std::fs::write(dir.join("kernel.bin"), smp_program()).expect("write kernel");
    write_manifest(&dir, 2, "kernel.bin", "");
    let manifest = dir.join("manifest.toml");
    let output = run(&[
        manifest.to_str().expect("manifest path"),
        "--batch",
        "--steps",
        "1000000",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains('P'), "primary output missing: {stdout:?}");
    assert!(stdout.contains('S'), "secondary output missing: {stdout:?}");
    assert!(
        stderr.contains("Boot SUCCESS: guest powered off"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn arm_initramfs_boot_runs_init_equivalent_milestone() {
    let dir = temp_dir("initramfs");
    let marker = b"Run /init as init process\n";
    // Code copies the initrd payload from 0x80C00000 to the UART, proving the
    // platform materialized /chosen initrd before jumping to the kernel.
    let mut code = vec![
        movz_x(2, 0x1000, 1), // UART @ 0x1000_0000
        movz_x(4, 0x80C0, 1), // initrd @ 0x80C0_0000
    ];
    for offset in 0..marker.len() as u32 {
        code.push(ldrb_wt(1, 4, offset));
        code.push(strb_wt(1, 2));
    }
    finish_to_sifive_test(&mut code, 0x5555);
    code.push(b(0));
    std::fs::write(dir.join("Image"), wrap_arm64_image(&code)).expect("write Image");
    std::fs::write(dir.join("initramfs.cpio"), marker).expect("write initrd");
    write_manifest(
        &dir,
        1,
        "Image",
        "initrd = \"initramfs.cpio\"\ninitrd_addr = 0x80C00000\nappend = \"console=ttyAMA0\"",
    );
    let manifest = dir.join("manifest.toml");
    let output = run(&[
        manifest.to_str().expect("manifest path"),
        "--batch",
        "--steps",
        "1000000",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(output.stdout, marker);
    assert!(
        stderr.contains("Boot SUCCESS: guest powered off"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn arm_platform_executes_fp_neon_lse_and_cache_ops() {
    let dir = temp_dir("fp-lse-platform");
    let marker = b"FP_LSE_OK\n";
    let mut code = vec![
        movz_x(2, 0x1000, 1), // UART
        movz_x(5, 0x8000, 1), // DRAM scratch @ 0x8000_0000
        movk_x(5, 0x2000, 0), // -> 0x8000_2000
        movz_w(6, 10),
        str_xt(6, 5),
        movz_w(0, 7),
        0xF820_00A1, // ldadd x0, x1, [x5]
        // Scalar FP: d0=2.0, d1=d0+d0=4.0, x8=bits(4.0)
        movz_x(7, 0x4000, 3),
        0x9E67_00E0, // fmov d0, x7
        0x1E60_2801, // fadd d1, d0, d0
        0x9E66_0028, // fmov x8, d1
        // NEON: v0=1 lanes, v1=v0+v0, store at [x5,#16]
        0x4F00_0420, // movi v0.4s, #1
        0x4EA0_8401, // add v1.4s, v0.4s, v0.4s
        0x3D80_04A1, // str q1, [x5, #16]
        // DC ZVA zeros 64 bytes at 0x8000_3000
        movz_x(9, 0x8000, 1),
        movk_x(9, 0x3000, 0),
        0xD50B_7520, // dc zva, x9 (using x0 field? use x9 encoding below)
    ];
    // Correct dc zva operand: D50B7420 | Rt=9
    code.pop();
    code.push(0xD50B_7429);
    write_uart_bytes(&mut code, marker);
    finish_to_sifive_test(&mut code, 0x5555);
    code.push(b(0));
    std::fs::write(dir.join("kernel.bin"), bytes(&code)).expect("write kernel");
    write_manifest(&dir, 1, "kernel.bin", "");
    let manifest = dir.join("manifest.toml");
    let output = run(&[
        manifest.to_str().expect("manifest path"),
        "--batch",
        "--steps",
        "1000000",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(output.stdout, marker);
    assert!(
        stderr.contains("Boot SUCCESS: guest powered off"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
