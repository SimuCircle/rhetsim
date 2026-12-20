//! Quick-mode x86 KVM payload, bzImage and ACPI reset/poweroff tests.

use super::*;
use crate::helpers::*;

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
