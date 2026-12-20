//! Boot plan, preflight, asset loading, boundary/power wiring and poweroff tests.

use crate::fixtures::*;
use crate::helpers::*;

#[test]
fn print_boot_plan_reports_root_and_active_child() {
    let path = fixture("active-child-boot", ACTIVE_CHILD_BOOT);
    let output = run(&[path.to_str().expect("path"), "--print-boot-plan"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("Boot asset plan for 'active-child-boot'"),
        "{stdout}"
    );
    assert!(stdout.contains("root  role=root"), "{stdout}");
    assert!(
        stdout.contains(
            "dpu0  role=active  execution=local(deterministic)  boot=domain  runnable=yes"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("manifest=\"child.bin\""), "{stdout}");
    assert!(stdout.contains("addr=0x90000000"), "{stdout}");
}

#[test]
fn print_boot_plan_reports_two_hart_active_child() {
    let manifest = two_hart_child_manifest();
    let path = fixture("active-child-boot-smp", &manifest);
    let output = run(&[path.to_str().expect("path"), "--print-boot-plan"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(
            "dpu0  role=active  execution=local(deterministic)  boot=domain  runnable=yes"
        ),
        "{stdout}"
    );
}

#[test]
fn print_boot_plan_marks_undersized_clint_not_runnable() {
    let manifest = two_hart_child_manifest().replace("num_harts = 2", "num_harts = 1");
    let path = fixture("active-child-boot-smp-clint", &manifest);
    let output = run(&[path.to_str().expect("path"), "--print-boot-plan"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("runnable=no"), "{stdout}");
    assert!(
        stdout.contains("CLINT num_harts 1 is smaller than the 2 CPU units"),
        "{stdout}"
    );
}

#[test]
fn print_boot_plan_rejects_conflicting_flags() {
    let path = fixture("active-child-boot", ACTIVE_CHILD_BOOT);
    let output = run(&[
        path.to_str().expect("path"),
        "--print-boot-plan",
        "--list-domains",
    ]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot be combined"), "{stderr}");
}

#[test]
fn active_child_boot_reaches_asset_loading() {
    let path = fixture("active-child-boot", ACTIVE_CHILD_BOOT);
    let output = run(&[path.to_str().expect("path"), "--batch"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(!stderr.contains("not implemented until F1.9.2"), "{stderr}");
    assert!(stderr.contains("read firmware asset"), "{stderr}");
}

#[test]
fn active_child_without_boot_reports_policy_before_assets() {
    let path = fixture("multi-boot", MULTI_BOOT);
    let output = run(&[path.to_str().expect("path"), "--batch"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("child domain 'dpu0'")
            && stderr.contains("requires a local execution scope"),
        "{stderr}"
    );
    assert!(!stderr.contains("read firmware asset"), "{stderr}");
}

#[test]
fn passive_child_boot_reaches_asset_loading() {
    let path = fixture("passive-child-boot", PASSIVE_CHILD_BOOT);
    let output = run(&[path.to_str().expect("path"), "--batch"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(!stderr.contains("not Passive"), "{stderr}");
    assert!(
        !stderr.contains("Passive but contains executable unit"),
        "{stderr}"
    );
    assert!(stderr.contains("read firmware asset"), "{stderr}");
}

#[test]
fn passive_child_with_executable_unit_fails_before_assets() {
    let path = fixture("passive-exec-child-boot", PASSIVE_EXEC_CHILD_BOOT);
    let output = run(&[path.to_str().expect("path"), "--batch"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("is Passive but contains executable unit"),
        "{stderr}"
    );
    assert!(!stderr.contains("read firmware asset"), "{stderr}");
}

#[test]
fn single_domain_boot_preflights_required_units_before_assets() {
    let path = fixture("boot-no-units", BOOT_NO_UNITS);
    let output = run(&[path.to_str().expect("path"), "--batch"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("boot requires at least one bootable executable unit"),
        "{stderr}"
    );
    assert!(!stderr.contains("read firmware asset"), "{stderr}");
}

#[test]
fn single_domain_boot_reaches_asset_loading_after_preflight() {
    let path = fixture("boot-missing-assets", BOOT_MISSING_ASSETS);
    let output = run(&[path.to_str().expect("path"), "--batch"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(!stderr.contains("boot requires a"), "{stderr}");
    assert!(stderr.contains("read firmware asset"), "{stderr}");
    assert!(
        stderr.contains("rhetsim: error: invalid config: read firmware asset"),
        "{stderr}"
    );
}

#[test]
fn boot_path_usage_errors_exit_2_through_the_cli_entry() {
    let path = fixture("boot-missing-assets", BOOT_MISSING_ASSETS);
    for (flag, value, needle) in [
        ("--run-time", "slow", "invalid number 'slow' for --run-time"),
        ("--steps", "many", "invalid number 'many' for --steps"),
    ] {
        let output = run(&[path.to_str().expect("path"), "--batch", flag, value]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(output.stdout.is_empty(), "{stderr}");
        assert!(
            stderr.contains(&format!("rhetsim: error: {needle}")),
            "{stderr}"
        );
    }
}

#[test]
fn boot_wires_boundaries_before_assets() {
    let path = fixture("boundary-boot", BOUNDARY_BOOT);
    let output = run(&[path.to_str().expect("path")]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("boundaries: 1 (1 root side views)"),
        "{stderr}"
    );
    assert!(stderr.contains("Power: 1 grants, 1 always_on"), "{stderr}");
    assert!(stderr.contains("read firmware asset"), "{stderr}");
    assert!(
        !stderr.contains("boundaries require the generic platform path"),
        "{stderr}"
    );
}

#[test]
fn boot_platform_consumes_generic_poweroff_and_reset_endpoints() {
    let dir = temp_dir().join("boot-endpoints-poweroff");
    let marker = b"POWEROFF_OK\n";
    write_endpoint_manifest(&dir, &endpoint_firmware(marker, 0x5555));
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
    assert!(stderr.contains("guest poweroff requested"), "{stderr}");
    assert!(
        stderr.contains("Boot SUCCESS: guest powered off"),
        "{stderr}"
    );

    let dir = temp_dir().join("boot-endpoints-reset");
    let marker = b"RESET_OK\n";
    write_endpoint_manifest(&dir, &endpoint_firmware(marker, 0x7777));
    let manifest = dir.join("manifest.toml");
    let output = run(&[
        manifest.to_str().expect("manifest path"),
        "--batch",
        "--steps",
        "1000000",
        "--max-reboots",
        "1",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let mut expected = Vec::new();
    expected.extend_from_slice(marker);
    expected.extend_from_slice(marker);
    assert_eq!(output.stdout, expected);
    assert!(stderr.contains("guest reset: rebooting"), "{stderr}");
}
