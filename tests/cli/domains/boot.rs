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

#[test]
fn session_boot_services_surface_guest_poweroff_and_record_boot_exit() {
    let dir = temp_dir().join("session-boot-poweroff");
    let marker = b"SESSION_POWEROFF\n";
    write_endpoint_manifest(&dir, &endpoint_firmware(marker, 0x5555));
    let manifest = dir.join("manifest.toml");
    let run_dir = dir.join("run");
    let socket = dir.join("dev.sock");
    let output = run(&[
        manifest.to_str().expect("manifest path"),
        "--dev-monitor",
        &format!("unix:{}", socket.display()),
        "--run-dir",
        run_dir.to_str().expect("run dir"),
        "--steps",
        "1000000",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("guest poweroff requested"), "{stderr}");
    let evidence: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["session"]["state"], "destroyed");
    assert_eq!(evidence["session"]["exit_status"], "ok");
    let timeline = std::fs::read_to_string(run_dir.join("timeline.jsonl")).expect("read timeline");
    let events: Vec<serde_json::Value> = timeline
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("parse timeline event"))
        .collect();
    assert!(events
        .iter()
        .any(|event| event["kind"] == "session.guest_exit"
            && event["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("kind=poweroff"))));
    assert!(events.iter().any(|event| event["kind"] == "boot.exit"
        && event["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("poweroff=true"))));
}

#[test]
fn session_boot_services_surface_guest_failure_with_failed_evidence() {
    let dir = temp_dir().join("session-boot-failure");
    let marker = b"SESSION_FAILURE\n";
    write_endpoint_manifest(&dir, &endpoint_firmware(marker, 0x3333));
    let manifest = dir.join("manifest.toml");
    let run_dir = dir.join("run");
    let socket = dir.join("dev.sock");
    let output = run(&[
        manifest.to_str().expect("manifest path"),
        "--dev-monitor",
        &format!("unix:{}", socket.display()),
        "--run-dir",
        run_dir.to_str().expect("run dir"),
        "--steps",
        "1000000",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("guest reported failure"), "{stderr}");
    let evidence: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["session"]["state"], "destroyed");
    assert_eq!(evidence["session"]["exit_code"], 1);
    assert_eq!(evidence["session"]["exit_status"], "failed");
    let timeline = std::fs::read_to_string(run_dir.join("timeline.jsonl")).expect("read timeline");
    let events: Vec<serde_json::Value> = timeline
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("parse timeline event"))
        .collect();
    assert!(events
        .iter()
        .any(|event| event["kind"] == "session.guest_exit"
            && event["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("kind=failure"))));
    assert!(events.iter().any(|event| event["kind"] == "boot.exit"
        && event["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("failure=true"))));
}

#[test]
fn batch_boot_poweroff_evidence_replays_via_cli() {
    let dir = temp_dir().join("batch-replay-poweroff");
    let marker = b"REPLAY_POWEROFF\n";
    write_endpoint_manifest(&dir, &endpoint_firmware(marker, 0x5555));
    let manifest = dir.join("manifest.toml");
    let run_dir = dir.join("run");
    let output = run(&[
        manifest.to_str().expect("manifest path"),
        "--batch",
        "--run-dir",
        run_dir.to_str().expect("run dir"),
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let evidence: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    assert_eq!(evidence["complete"], true);
    assert_eq!(
        evidence["replayable"], false,
        "free-running batch evidence must not claim replayability"
    );
    let replay = run(&[
        "run",
        manifest.to_str().expect("manifest path"),
        "--replay",
        run_dir
            .join("evidence.json")
            .to_str()
            .expect("evidence path"),
    ]);
    let stderr = String::from_utf8_lossy(&replay.stderr);
    assert_eq!(replay.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("replayable=false"), "{stderr}");
}

#[test]
fn batch_free_running_boot_honours_explicit_run_time() {
    let dir = temp_dir().join("batch-free-running-run-time");
    let marker = b"as init process\n";
    write_endpoint_manifest(&dir, &endpoint_firmware(marker, 0));
    let manifest = dir.join("manifest.toml");
    let run_dir = dir.join("run");
    // The endpoint firmware retires 38 instructions before its finisher store;
    // at the 10 MHz CLINT timebase 5000 ns is 50 instructions on the unified
    // guest-timer clock.
    let output = run(&[
        manifest.to_str().expect("manifest path"),
        "--batch",
        "--run-time",
        "5000",
        "--steps",
        "1000000",
        "--run-dir",
        run_dir.to_str().expect("run dir"),
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("Total ns elapsed: 5000"), "{stderr}");
    let evidence: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["replay"]["run_time_ns"], 5000);
    assert_eq!(evidence["session"]["simulated_ns"], 5000);
    let steps = evidence["session"]["steps"].as_u64().expect("steps");
    assert!(steps > 0, "{evidence}");
    assert!(
        steps < 1_000_000,
        "run-time must stop before --steps: {steps}"
    );
}

#[test]
fn session_shutdown_uses_graceful_host_poweroff() {
    let dir = temp_dir().join("session-host-poweroff");
    write_endpoint_manifest(&dir, &endpoint_firmware(b"SHUTDOWN_LOOP\n", 0));
    let manifest = dir.join("manifest.toml");
    let run_dir = dir.join("run");
    let mut child = std::process::Command::new(crate::support::cli_bin())
        .arg("run")
        .arg(&manifest)
        .arg("--monitor")
        .arg("stdio")
        .arg("--monitor-json")
        .arg("--run-dir")
        .arg(&run_dir)
        .arg("--steps")
        .arg("1000000")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn rhetsim monitor");
    {
        use std::io::Write as _;
        child
            .stdin
            .as_mut()
            .expect("piped stdin")
            .write_all(b"shutdown\n")
            .expect("write shutdown");
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait for rhetsim");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "rhetsim failed: {stderr}");
    let evidence: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["session"]["state"], "destroyed");
    assert_eq!(evidence["session"]["exit_status"], "ok");
    let timeline = std::fs::read_to_string(run_dir.join("timeline.jsonl")).expect("read timeline");
    let events: Vec<serde_json::Value> = timeline
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("parse timeline event"))
        .collect();
    let shutdown = events
        .iter()
        .find(|event| event["kind"] == "session.shutdown")
        .expect("session.shutdown event");
    let detail = shutdown["detail"].as_str().unwrap_or("");
    assert!(detail.contains("request=poweroff"), "{shutdown}");
    assert!(!detail.contains("unsupported"), "{shutdown}");
    assert!(!detail.contains("mode=force"), "{shutdown}");
    assert!(events
        .iter()
        .any(|event| event["kind"] == "session.guest_exit"
            && event["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("kind=poweroff"))));
    assert!(events.iter().any(|event| event["kind"] == "boot.poweroff"));
}

#[test]
fn batch_slot_actions_record_history_and_steps_in_evidence() {
    let dir = temp_dir().join("batch-slot-history");
    let marker = b"as init process\n";
    write_endpoint_manifest(&dir, &endpoint_firmware(marker, 0));
    let manifest = dir.join("manifest.toml");
    let text = std::fs::read_to_string(&manifest).expect("read manifest");
    std::fs::write(
        &manifest,
        format!(
            "{text}\n[[templates]]\nid = \"endpoint\"\nkind = \"rhetsim-misc-hotplug-endpoint\"\n\n\
             [[slots]]\nid = \"slot0\"\ntemplate = \"endpoint\"\nintx = 7\n\n\
             [slots.bdf]\nbus = 1\ndevice = 0\nfunction = 0\n\n\
             [slots.window]\nbase = 0x10000000\nsize = 0x1000\n"
        ),
    )
    .expect("write manifest with slot");
    let run_dir = dir.join("run");
    let output = std::process::Command::new(crate::support::test_bin())
        .arg("run")
        .arg(&manifest)
        .arg("--batch")
        .arg("--run-time")
        .arg("5000")
        .arg("--steps")
        .arg("1000000")
        .arg("--slot-action-at")
        .arg("0:slot0:plug")
        .arg("--run-dir")
        .arg(&run_dir)
        .output()
        .expect("run rhetsim-test");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let evidence: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["slots"]["initial"].as_array().unwrap().len(), 1);
    assert_eq!(evidence["slots"]["initial"][0]["presence"], "absent");
    assert_eq!(evidence["slots"]["current"][0]["presence"], "present");
    let history = evidence["slots"]["history"].as_array().unwrap();
    assert!(
        history.iter().any(|entry| entry["slot"] == "slot0"
            && entry["action"] == "plug"
            && entry["outcome"] == "completed"),
        "{evidence}"
    );
    assert!(evidence["session"]["steps"].as_u64().unwrap() > 0);
}
