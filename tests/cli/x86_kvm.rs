//! CLI-level x86 KVM tests.

#![cfg(target_arch = "x86_64")]

#[path = "../support/mod.rs"]
mod support;
use std::process::Command;

/// 16-bit real-mode code: `mov dx, 0x3f8; mov al, <byte>; out dx, al` per byte,
/// then `hlt`.
fn com1_payload(message: &[u8]) -> Vec<u8> {
    let mut code = Vec::new();
    for &byte in message {
        code.extend_from_slice(&[0xba, 0xf8, 0x03]); // mov dx, 0x03f8
        code.extend_from_slice(&[0xb0, byte]); // mov al, imm8
        code.push(0xee); // out dx, al
    }
    code.push(0xf4); // hlt
    code
}

/// 32-bit protected-mode variant: `mov edx, 0x3f8; mov al, <byte>; out dx, al`.
fn com1_payload32(message: &[u8]) -> Vec<u8> {
    let mut code = Vec::new();
    for &byte in message {
        code.extend_from_slice(&[0xba, 0xf8, 0x03, 0x00, 0x00]); // mov edx, 0x3f8
        code.extend_from_slice(&[0xb0, byte]); // mov al, imm8
        code.push(0xee); // out dx, al
    }
    code.push(0xf4); // hlt
    code
}

#[test]
fn quick_mode_runs_real_mode_payload() {
    if !support::require_kvm("x86 KVM CLI test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let payload_path = dir.join("hello.bin");
    let marker = b"RHETSIM_X86_KVM_OK\n";
    std::fs::write(&payload_path, com1_payload(marker)).expect("write payload");

    let output = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-kernel")
        .arg(&payload_path)
        .arg("-nographic")
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), marker.as_slice());
}

#[test]
fn quick_mode_runs_protected32_payload() {
    if !support::require_kvm("x86 KVM CLI test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-p32-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let payload_path = dir.join("hello.bin");
    let marker = b"RHETSIM_X86_PROTECTED_OK\n";
    std::fs::write(&payload_path, com1_payload32(marker)).expect("write payload");

    let output = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-kernel")
        .arg(&payload_path)
        .args(["--mode", "protected32", "-nographic"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), marker.as_slice());
}

#[test]
fn quick_mode_runs_long64_payload() {
    if !support::require_kvm("x86 KVM CLI test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-lm64-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let payload_path = dir.join("hello.bin");
    let marker = b"RHETSIM_X86_LONG64_OK\n";
    std::fs::write(&payload_path, com1_payload32(marker)).expect("write payload");

    let output = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-kernel")
        .arg(&payload_path)
        .args(["--mode", "long64", "-nographic"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), marker.as_slice());
}

#[test]
fn manifest_mode_runs_kvm_unit() {
    if !support::require_kvm("x86 KVM manifest test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-manifest-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let marker = b"RHETSIM_X86_MANIFEST_OK\n";
    std::fs::write(dir.join("hello.bin"), com1_payload(marker)).expect("write payload");
    std::fs::write(
        dir.join("platform.toml"),
        r#"name = "x86-kvm-manifest"

[boot]
route = "platform"
memory = { size = 16777216 }
kernel = "hello.bin"
console = true

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 1
"#,
    )
    .expect("write manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "10000000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), marker.as_slice());
}

#[test]
fn manifest_mode_routes_mmio_through_bus() {
    if !support::require_kvm("x86 KVM manifest MMIO test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-mmio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    // mov byte ptr [0x20000000], 0x5a; mov al, byte ptr [0x20000000];
    // mov edx, 0x3f8; out dx, al; hlt
    let mut payload = Vec::new();
    payload.extend_from_slice(&[0xc6, 0x05]);
    payload.extend_from_slice(&0x2000_0000u32.to_le_bytes());
    payload.push(0x5a);
    payload.push(0xa0);
    payload.extend_from_slice(&0x2000_0000u32.to_le_bytes());
    payload.extend_from_slice(&[0xba, 0xf8, 0x03, 0x00, 0x00]);
    payload.extend_from_slice(&[0xee, 0xf4]);
    std::fs::write(dir.join("mmio.bin"), payload).expect("write payload");
    std::fs::write(
        dir.join("platform.toml"),
        r#"name = "x86-kvm-mmio"

[boot]
route = "platform"
kernel = "mmio.bin"
mode = "protected32"
memory = { size = 16777216 }
console = true

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 1

[[units]]
id = "sram0"
kind = "rhetsim-mem-sram"

[units.config]
size = 4096
base = 0x20000000

[[buses]]
kind = "mem"
id = "sys"
initiators = ["cpu0"]
targets = [{ unit = "sram0", base = 0x20000000 }]
"#,
    )
    .expect("write manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "10000000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, vec![0x5a]);
}

#[test]
fn manifest_mode_runs_long64_unit() {
    if !support::require_kvm("x86 KVM manifest test") {
        return;
    }

    let dir =
        std::env::temp_dir().join(format!("rhetsim-x86-manifest-lm64-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let marker = b"RHETSIM_X86_MANIFEST_LONG64_OK\n";
    std::fs::write(dir.join("hello.bin"), com1_payload32(marker)).expect("write payload");
    std::fs::write(
        dir.join("platform.toml"),
        r#"name = "x86-kvm-long64"

[boot]
route = "platform"
memory = { size = 16777216 }
kernel = "hello.bin"
mode = "long64"
console = true

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 1
"#,
    )
    .expect("write manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "10000000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), marker.as_slice());
}

/// 32-bit protected-mode code that writes `message` to COM1 and then exits
/// through the debug port (the bzImage CLI path uses an in-kernel irqchip, so
/// HLT would park in the kernel).
fn com1_payload32_debug_exit(message: &[u8]) -> Vec<u8> {
    let mut code = com1_payload32(message);
    code.pop(); // drop hlt
    code.extend_from_slice(&[0xb0, 0x00, 0xe6, 0xf4]); // mov al, 0; out 0xf4, al
    code
}

fn put_u16(image: &mut [u8], offset: usize, value: u16) {
    image[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(image: &mut [u8], offset: usize, value: u32) {
    image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn synthetic_bzimage(protected: &[u8], init_size: u32) -> Vec<u8> {
    let setup_sects = 1usize;
    let setup_size = (setup_sects + 1) * 512;
    let mut image = vec![0u8; setup_size + protected.len()];
    image[0x1fe..0x200].copy_from_slice(&[0x55, 0xaa]);
    image[0x1f1] = setup_sects as u8;
    image[0x202..0x206].copy_from_slice(b"HdrS");
    put_u16(&mut image, 0x206, 0x020f);
    image[0x211] = 0x01;
    put_u32(&mut image, 0x214, 0x0010_0000);
    put_u32(&mut image, 0x22c, 0x37ff_ffff);
    put_u32(&mut image, 0x238, 2048);
    put_u32(&mut image, 0x260, init_size);
    image[setup_size..].copy_from_slice(protected);
    image
}

#[test]
fn quick_mode_boots_bzimage() {
    if !support::require_kvm("x86 KVM CLI test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-bzimage-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let marker = b"RHETSIM_CLI_BZIMAGE_OK\n";
    let image = synthetic_bzimage(&com1_payload32_debug_exit(marker), 0x20_0000);
    let kernel_path = dir.join("fake.bzImage");
    std::fs::write(&kernel_path, image).expect("write bzImage");

    let output = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-kernel")
        .arg(&kernel_path)
        .args(["-m", "16M", "-append", "console=ttyS0", "-nographic"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), marker.as_slice());
}

#[test]
fn quick_mode_boots_smp_bzimage() {
    if !support::require_kvm("x86 KVM CLI test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-smp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let marker = b"RHETSIM_CLI_SMP_BZIMAGE_OK\n";
    let image = synthetic_bzimage(&com1_payload32_debug_exit(marker), 0x20_0000);
    let kernel_path = dir.join("fake.bzImage");
    std::fs::write(&kernel_path, image).expect("write bzImage");

    let output = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-kernel")
        .arg(&kernel_path)
        .args([
            "-m",
            "16M",
            "-smp",
            "2",
            "--boot-timeout",
            "10",
            "-append",
            "console=ttyS0",
            "-nographic",
        ])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), marker.as_slice());
}

#[test]
fn manifest_mode_boots_smp_bzimage() {
    if !support::require_kvm("x86 KVM manifest bzImage test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-mp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let marker = b"RHETSIM_MANIFEST_SMP_BZIMAGE_OK\n";
    let image = synthetic_bzimage(&com1_payload32_debug_exit(marker), 0x20_0000);
    std::fs::write(dir.join("fake.bzImage"), image).expect("write bzImage");
    std::fs::write(
        dir.join("platform.toml"),
        r#"name = "x86-kvm-smp-bzimage"

[boot]
route = "platform"
memory = { size = 33554432 }
kernel = "fake.bzImage"
append = "console=ttyS0"

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 2
"#,
    )
    .expect("write manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "200000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), marker.as_slice());
}

/// 32-bit protected-mode code that reads the vendor/device ID of 0000:01:00.0
/// through the legacy CF8/CFC config ports and prints `P` on a match, `F`
/// otherwise, then exits through the debug port.
fn pci_enum_payload(expected: u32) -> Vec<u8> {
    let mut code = Vec::new();
    code.push(0xb8); // mov eax, 0x80010000 (bus 1, dev 0, fn 0, reg 0)
    code.extend_from_slice(&0x8001_0000u32.to_le_bytes());
    code.extend_from_slice(&[0xba, 0xf8, 0x0c, 0x00, 0x00, 0xef]); // mov edx,0xcf8; out dx,eax
    code.extend_from_slice(&[0xba, 0xfc, 0x0c, 0x00, 0x00, 0xed]); // mov edx,0xcfc; in eax,dx
    code.push(0x3d); // cmp eax, expected vendor/device
    code.extend_from_slice(&expected.to_le_bytes());
    code.extend_from_slice(&[0xb0, b'F']); // mov al,'F'
    code.extend_from_slice(&[0x75, 0x02]); // jne +2 (skip mov al,'P')
    code.extend_from_slice(&[0xb0, b'P']); // mov al,'P'
    code.extend_from_slice(&[0xba, 0xf8, 0x03, 0x00, 0x00, 0xee]); // out COM1
    code.extend_from_slice(&[0xb0, 0x00, 0xe6, 0xf4]); // out 0xf4
    code
}

#[test]
fn manifest_mode_enumerates_virtio_net() {
    if !support::require_kvm("x86 KVM manifest virtio-net test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-virtio-net-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let image = synthetic_bzimage(&pci_enum_payload(0x1041_1af4), 0x20_0000);
    std::fs::write(dir.join("fake.bzImage"), image).expect("write bzImage");
    std::fs::write(
        dir.join("platform.toml"),
        r#"name = "x86-kvm-virtio-net"

[boot]
route = "platform"
memory = { size = 33554432 }
kernel = "fake.bzImage"
append = "console=ttyS0"

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 1

[[units]]
id = "virtio-net0"
kind = "rhetsim-io-virtio-net-pci"

[units.config]
host = "cpu0"
backend = "null"

[[buses]]
kind = "irq"
id = "pci-irq"
[[buses.connections]]
from = "virtio-net0"
to = "cpu0"
port = "irq"
irq = 16
"#,
    )
    .expect("write manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "200000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), b"P");
}

#[test]
fn manifest_mode_enumerates_virtio_blk() {
    if !support::require_kvm("x86 KVM manifest virtio-blk test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-virtio-blk-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let image = synthetic_bzimage(&pci_enum_payload(0x1042_1af4), 0x20_0000);
    std::fs::write(dir.join("fake.bzImage"), image).expect("write bzImage");
    std::fs::write(dir.join("disk.img"), vec![0u8; 4096]).expect("write disk");
    std::fs::write(
        dir.join("platform.toml"),
        r#"name = "x86-kvm-virtio-blk"

[boot]
route = "platform"
memory = { size = 33554432 }
kernel = "fake.bzImage"
append = "console=ttyS0"

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 1

[[units]]
id = "virtio-blk0"
kind = "rhetsim-io-virtio-blk-pci"

[units.config]
host = "cpu0"
backend = "file"
path = "disk.img"

[[buses]]
kind = "irq"
id = "pci-irq"
[[buses.connections]]
from = "virtio-blk0"
to = "cpu0"
port = "irq"
irq = 16
"#,
    )
    .expect("write manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "200000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), b"P");
}

#[test]
fn manifest_mode_attaches_virtio_iommu_units() {
    if !support::require_kvm("x86 KVM manifest virtio-iommu test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-iommu-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let marker = b"RHETSIM_CLI_IOMMU_OK\n";
    let image = synthetic_bzimage(&com1_payload32_debug_exit(marker), 0x20_0000);
    std::fs::write(dir.join("fake.bzImage"), image).expect("write bzImage");
    std::fs::write(dir.join("disk.img"), vec![0u8; 4096]).expect("write disk");
    std::fs::write(
        dir.join("platform.toml"),
        r#"name = "x86-kvm-virtio-iommu"

[boot]
route = "platform"
memory = { size = 33554432 }
kernel = "fake.bzImage"
append = "console=ttyS0"

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 1

[[units]]
id = "virtio-blk0"
kind = "rhetsim-io-virtio-blk-pci"

[units.config]
host = "cpu0"
backend = "file"
path = "disk.img"

[[units]]
id = "virtio-iommu0"
kind = "rhetsim-io-virtio-iommu-pci"

[units.config]
host = "cpu0"

[[units]]
id = "virtio-rng0"
kind = "rhetsim-io-virtio-rng-pci"

[units.config]
host = "cpu0"
iommu = "virtio-iommu0"

[[units]]
id = "virtio-net0"
kind = "rhetsim-io-virtio-net-pci"

[units.config]
host = "cpu0"
backend = "null"
iommu = "virtio-iommu0"

[[buses]]
kind = "irq"
id = "pci-irq"
[[buses.connections]]
from = "virtio-blk0"
to = "cpu0"
port = "irq"
irq = 16
[[buses.connections]]
from = "virtio-iommu0"
to = "cpu0"
port = "irq"
irq = 17
[[buses.connections]]
from = "virtio-rng0"
to = "cpu0"
port = "irq"
irq = 18
[[buses.connections]]
from = "virtio-net0"
to = "cpu0"
port = "irq"
irq = 19
"#,
    )
    .expect("write manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "200000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), marker.as_slice());
}

#[test]
fn manifest_mode_rejects_mismatched_virtio_irq_gsi() {
    if !support::require_kvm("x86 KVM IRQ route test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-irq-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    std::fs::write(dir.join("hello.bin"), com1_payload(b"ok")).expect("write payload");
    std::fs::write(
        dir.join("platform.toml"),
        r#"name = "x86-kvm-irq-mismatch"

[boot]
route = "platform"
memory = { size = 16777216 }
kernel = "hello.bin"
console = true

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 1

[[units]]
id = "virtio-net0"
kind = "rhetsim-io-virtio-net-pci"

[units.config]
host = "cpu0"
backend = "null"

[[buses]]
kind = "irq"
id = "pci-irq"
[[buses.connections]]
from = "virtio-net0"
to = "cpu0"
port = "irq"
irq = 17
"#,
    )
    .expect("write manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "10000000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        !output.status.success(),
        "mismatched GSI must fail realization"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("IRQ route GSI 17") && stderr.contains("root port GSI 16"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn manifest_mode_requires_explicit_virtio_irq_route() {
    if !support::require_kvm("x86 KVM IRQ route test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-irq-missing-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    std::fs::write(dir.join("hello.bin"), com1_payload(b"ok")).expect("write payload");
    std::fs::write(
        dir.join("platform.toml"),
        r#"name = "x86-kvm-irq-missing"

[boot]
route = "platform"
memory = { size = 16777216 }
kernel = "hello.bin"
console = true

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 1

[[units]]
id = "virtio-net0"
kind = "rhetsim-io-virtio-net-pci"

[units.config]
host = "cpu0"
backend = "null"
"#,
    )
    .expect("write manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "10000000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        !output.status.success(),
        "missing IRQ route must fail realization"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("virtio-net0.irq"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn manifest_mode_enumerates_riscv_soc() {
    if !support::require_kvm("x86 KVM manifest RISC-V SoC test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-riscv-soc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let image = synthetic_bzimage(&pci_enum_payload(0x5256_1af4), 0x20_0000);
    std::fs::write(dir.join("fake.bzImage"), image).expect("write bzImage");
    std::fs::write(
        dir.join("platform.toml"),
        r#"name = "x86-kvm-riscv-soc"

[boot]
route = "platform"
memory = { size = 33554432 }
kernel = "fake.bzImage"
append = "console=ttyS0"

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 1

[[units]]
id = "dpu"
kind = "rhetsim-accel-dpu"

[units.config]
host = "cpu0"
"#,
    )
    .expect("write manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "200000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.as_slice(), b"P");
}

#[test]
fn quick_mode_requires_kernel() {
    let output = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-nographic")
        .output()
        .expect("run rhetsim");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("requires -kernel"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn expanded_manifest_without_com1_unit_has_no_builtin_console() {
    if !support::require_kvm("x86 KVM expanded manifest test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-no-com1-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let marker = b"SHOULD_NOT_PRINT\n";
    std::fs::write(dir.join("hello.bin"), com1_payload(marker)).expect("write payload");
    let author = rhetsim_manifest::load_from_str(
        r#"name = "x86-kvm-no-com1"

[boot]
route = "platform"
memory = { size = 16777216 }
kernel = "hello.bin"
console = true

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 1
"#,
    )
    .expect("parse author manifest");
    let catalog = rhetsim_cli::catalog().expect("catalog");
    let mut expanded = rhetsim_manifest::Expander::new()
        .expand_with_catalog(&author, &catalog)
        .expect("expand author manifest");
    // Author expansion adds the x86 companion device set through the
    // catalog; expanded manifests are authoritative, so remove COM1 here to
    // verify the machine core does not install a builtin console.
    expanded.domains[0]
        .units
        .retain(|unit| unit.kind != "rhetsim-x86-com1");
    std::fs::write(
        dir.join("platform.toml"),
        expanded.to_toml().expect("serialize expanded manifest"),
    )
    .expect("write expanded manifest");

    let output = Command::new(support::cli_bin())
        .arg(dir.join("platform.toml"))
        .args(["--time", "10000000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "CPU must not install a builtin COM1 when the expanded manifest omits the unit: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn com1_payload_with_port_out(marker: &[u8], port: u16, value: u16, byte_access: bool) -> Vec<u8> {
    let mut code = Vec::new();
    for &byte in marker {
        code.extend_from_slice(&[0xba, 0xf8, 0x03]); // mov dx, 0x03f8
        code.extend_from_slice(&[0xb0, byte]); // mov al, imm8
        code.push(0xee); // out dx, al
    }
    code.extend_from_slice(&[0xba]); // mov dx, port
    code.extend_from_slice(&port.to_le_bytes());
    if byte_access {
        code.extend_from_slice(&[0xb0, value as u8]); // mov al, imm8
        code.push(0xee); // out dx, al
    } else {
        code.extend_from_slice(&[0xb8]); // mov ax, imm16
        code.extend_from_slice(&value.to_le_bytes());
        code.push(0xef); // out dx, ax
    }
    code.push(0xf4); // hlt
    code
}

#[test]
fn quick_mode_acpi_reset_reboots_and_poweroff_consumes_exit_sink() {
    if !support::require_kvm("x86 KVM CLI exit sink test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-x86-exit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let reset_payload = dir.join("reset.bin");
    let reset_marker = b"RESET_BOOT\n";
    std::fs::write(
        &reset_payload,
        com1_payload_with_port_out(reset_marker, 0xcf9, 0x06, true),
    )
    .expect("write reset payload");
    let output = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-kernel")
        .arg(&reset_payload)
        .args(["--max-reboots", "1", "-nographic"])
        .output()
        .expect("run reset payload");
    assert!(
        output.status.success(),
        "reset run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected_reset = [reset_marker.as_slice(), reset_marker.as_slice()].concat();
    assert_eq!(output.stdout, expected_reset);

    let poweroff_payload = dir.join("poweroff.bin");
    let poweroff_marker = b"POWEROFF_BOOT\n";
    std::fs::write(
        &poweroff_payload,
        com1_payload_with_port_out(poweroff_marker, 0x604, 0x2000, false),
    )
    .expect("write poweroff payload");
    let output = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-kernel")
        .arg(&poweroff_payload)
        .arg("-nographic")
        .output()
        .expect("run poweroff payload");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "poweroff run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, poweroff_marker);
}
