//! Manifest-mode x86 KVM machine-core, bus and console tests.

use super::*;
use crate::helpers::*;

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
kind = "rhetsim-dpu-sapphire"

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
