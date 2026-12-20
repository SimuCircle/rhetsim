//! Manifest-mode x86 KVM virtio and IRQ routing tests.

use super::*;
use crate::helpers::*;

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
