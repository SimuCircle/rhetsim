//! CLI-UX P1.C/P2.A — `rhetsim-test` test-driver scoping, reports and replay.

#[path = "../support/mod.rs"]
mod support;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn run_test(args: &[&str]) -> Output {
    Command::new(support::test_bin())
        .args(args)
        .output()
        .expect("run rhetsim-test")
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(support::cli_bin())
        .args(args)
        .output()
        .expect("run rhetsim")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("rhetsim-test-{label}-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn scenario_text(extra: &str) -> String {
    format!(
        r#"name = "test-demo"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576

{extra}
"#
    )
}

fn write_scenario(dir: &Path, extra: &str) -> PathBuf {
    let path = dir.join("demo.toml");
    std::fs::write(&path, scenario_text(extra)).expect("write scenario");
    path
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[test]
fn test_binary_help_and_version_are_scoped() {
    let help = run_test(&["--help"]);
    assert_eq!(help.status.code(), Some(0), "{}", stderr(&help));
    assert!(help.stderr.is_empty(), "{}", stderr(&help));
    let text = stdout(&help);
    assert!(
        text.starts_with("Usage:\n  rhetsim-test run <scenario|manifest> [options]"),
        "{text}"
    );
    for needle in [
        "--report-json <path>",
        "(alias: --report)",
        "--report-md <path>",
        "--replay <evidence.json>",
        "Test hooks:",
        "--child-stop-marker <domain>:<marker>",
        "Test frontend:",
        "Exit codes: 0 pass, 1 fail/runtime, 2 usage, 3 skip/partial (reserved).",
        "deterministic reports with an FNV-1a64 digest.",
    ] {
        assert!(text.contains(needle), "test help is missing {needle:?}");
    }
    assert!(!text.contains("Use 'rhetsim --help"), "{text}");

    let topic = run_test(&["--help", "test"]);
    assert_eq!(topic.status.code(), Some(0), "{}", stderr(&topic));
    assert!(topic.stderr.is_empty());
    assert!(stdout(&topic).contains("--dump-mem <addr:len>"));

    let version = run_test(&["--version"]);
    assert_eq!(version.status.code(), Some(0), "{}", stderr(&version));
    assert!(version.stderr.is_empty());
    let lines: Vec<String> = stdout(&version).lines().map(str::to_string).collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines[0].starts_with("rhetsim-test "), "{lines:?}");
    assert!(lines[1].starts_with("build commit: "));
    assert!(lines[2].starts_with("simulator pin: "));
}

#[test]
fn option_metadata_filters_by_binary() {
    let options: toml::Value = toml::from_str(include_str!("../../entry/rhetsim-cli/options.toml"))
        .expect("parse options.toml");
    let entries = options
        .get("option")
        .and_then(toml::Value::as_array)
        .expect("option entries");
    let test_help = stdout(&run_test(&["--help"]));
    let cli_help = stdout(&run_cli(&["--help-all"]));
    assert!(!test_help.is_empty());
    assert!(!cli_help.is_empty());
    for option in entries {
        let name = option
            .get("name")
            .and_then(toml::Value::as_str)
            .expect("option name");
        assert!(cli_help.contains(name), "CLI help missing {name}");
        assert!(test_help.contains(name), "test help missing {name}");
    }
    // Test-frontend hooks come from tools/rhetsim-test/src/test_options.rs
    // and must not leak into the user CLI option table.
    for name in [
        "--report-json",
        "--report-md",
        "--dump-mem",
        "--child-stop-marker",
        "--slot-action-at",
        "--k230-kpi-perf-placeholder",
    ] {
        if name == "--k230-kpi-perf-placeholder" {
            continue;
        }
        assert!(test_help.contains(name), "test help missing {name}");
        assert!(!cli_help.contains(name), "CLI help leaked {name}");
    }
    // Replay is a shared CLI capability now, not a test-only hook.
    assert!(test_help.contains("--replay"), "test help missing --replay");
    assert!(cli_help.contains("--replay"), "CLI help missing --replay");

    let cli_rejected = run_cli(&["--report-json", "/tmp/x.json", "--batch"]);
    assert_eq!(
        cli_rejected.status.code(),
        Some(2),
        "{}",
        stderr(&cli_rejected)
    );
    assert!(cli_rejected.stdout.is_empty());
    let error = stderr(&cli_rejected);
    assert!(error.starts_with("rhetsim: error:"), "{error}");
    assert!(error.contains("unknown option '--report-json'"), "{error}");
}

#[test]
fn test_binary_usage_errors_use_its_prefix_and_exit_2() {
    let empty = run_test(&[]);
    assert_eq!(empty.status.code(), Some(2));
    assert!(empty.stdout.is_empty());
    let text = stderr(&empty);
    assert!(text.starts_with("Usage:"), "{text}");
    assert!(
        text.contains("rhetsim-test run <scenario|manifest>"),
        "{text}"
    );

    let unknown = run_test(&["--bogus"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(unknown.stdout.is_empty());
    let text = stderr(&unknown);
    assert!(text.starts_with("rhetsim-test: error:"), "{text}");
    assert!(text.contains("unknown option '--bogus'"), "{text}");

    let missing_run = run_test(&["run"]);
    assert_eq!(missing_run.status.code(), Some(2));
    let text = stderr(&missing_run);
    assert!(text.starts_with("rhetsim-test: error:"), "{text}");
    assert!(text.contains("missing run source"), "{text}");
    assert!(
        text.contains("rhetsim-test run <scenario|manifest>"),
        "{text}"
    );

    let missing_manifest = run_test(&["--batch"]);
    assert_eq!(missing_manifest.status.code(), Some(2));
    let text = stderr(&missing_manifest);
    assert!(
        text.contains("rhetsim-test: error: missing manifest path"),
        "{text}"
    );
    assert!(text.contains("Usage:"), "{text}");
}

#[test]
fn run_writes_deterministic_reports_and_aliases() {
    let dir = temp_dir("report");
    let scenario = write_scenario(
        &dir,
        r#"[scenario]
schema_version = 1
description = "report demo"

[scenario.run]
run_time_ns = 1000
quantum_ns = 100
"#,
    );
    let first_json = dir.join("out/nested/report.json");
    let first_md = dir.join("out/nested/report.md");
    let output = run_test(&[
        "run",
        scenario.to_str().unwrap(),
        "--batch",
        "--report-json",
        first_json.to_str().unwrap(),
        "--report-md",
        first_md.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(stderr(&output).contains("Platform: test-demo"));

    let json_text = std::fs::read_to_string(&first_json).expect("read JSON report");
    let payload: serde_json::Value = serde_json::from_str(&json_text).expect("parse report JSON");
    assert_eq!(payload["report"], "rhetsim-test-run");
    assert_eq!(payload["schema_version"], 1);
    assert_eq!(payload["manifest"], "test-demo");
    assert_eq!(payload["source"], "scenario");
    assert_eq!(payload["route"], "platform");
    assert_eq!(payload["checker"], "off");
    assert_eq!(payload["status"], "passed");
    assert_eq!(payload["exit_code"], 0);
    assert_eq!(payload["executed"], false);
    assert_eq!(payload["run_time_ns"], 1000);
    assert_eq!(payload["quantum_ns"], 100);
    assert_eq!(payload["digest_alg"], "fnv1a64");
    let digest = payload["digest"].as_str().expect("digest");
    let mut unsigned = payload.clone();
    let object = unsigned.as_object_mut().expect("report object");
    object.remove("digest");
    object.remove("digest_alg");
    let canonical = serde_json::to_string(&unsigned).expect("canonical JSON");
    assert_eq!(
        digest,
        format!("fnv1a64:{:016x}", fnv1a64(canonical.as_bytes()))
    );

    let markdown = std::fs::read_to_string(&first_md).expect("read Markdown report");
    assert!(markdown.starts_with("# RhetSim test report"));
    assert!(markdown.contains("- manifest: `test-demo`"));
    assert!(markdown.contains("- status: **passed**"));
    assert!(markdown.contains(digest));

    let second_json = dir.join("second.json");
    let output = run_test(&[
        "run",
        scenario.to_str().unwrap(),
        "--batch",
        "--report",
        second_json.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        std::fs::read_to_string(&second_json).expect("read alias report"),
        json_text,
        "report must be deterministic across runs"
    );

    let override_json = dir.join("override.json");
    let override_output = run_test(&[
        "run",
        scenario.to_str().unwrap(),
        "--batch",
        "--run-time",
        "4321",
        "--quantum",
        "55",
        "--max-reboots",
        "3",
        "--report-json",
        override_json.to_str().unwrap(),
    ]);
    assert_eq!(
        override_output.status.code(),
        Some(0),
        "{}",
        stderr(&override_output)
    );
    let override_payload: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&override_json).expect("read override report"),
    )
    .expect("parse override report JSON");
    assert_eq!(override_payload["run_time_ns"], 4321);
    assert_eq!(override_payload["quantum_ns"], 55);
    let _ = std::fs::remove_dir_all(dir);
}

const BOOT_MISSING_ASSETS: &str = r#"
schema_version = 2
name = "test-boot-missing"

[boot]
firmware = "missing.bin"
kernel = "missing.bin"
dtb = "missing.bin"

[[domains]]
id = "root"

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"
"#;

#[test]
fn runtime_failure_writes_failed_report_usage_does_not_and_report_errors_exit_1() {
    let dir = temp_dir("failure");
    let manifest = dir.join("missing-assets.toml");
    std::fs::write(&manifest, BOOT_MISSING_ASSETS).expect("write manifest");
    let failed_json = dir.join("failed.json");
    let failed_md = dir.join("failed.md");
    let output = run_test(&[
        manifest.to_str().unwrap(),
        "--batch",
        "--report-json",
        failed_json.to_str().unwrap(),
        "--report-md",
        failed_md.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stderr(&output);
    assert!(
        text.contains("rhetsim-test: error: invalid config: read firmware asset"),
        "{text}"
    );
    let payload: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&failed_json).expect("read failed JSON report"),
    )
    .expect("parse failed report");
    assert_eq!(payload["manifest"], "test-boot-missing");
    assert_eq!(payload["source"], "manifest");
    assert_eq!(payload["route"], "platform");
    assert_eq!(payload["status"], "failed");
    assert_eq!(payload["exit_code"], 1);
    assert_eq!(payload["executed"], false);
    let markdown = std::fs::read_to_string(&failed_md).expect("read failed Markdown report");
    assert!(markdown.contains("- status: **failed**"));
    assert!(markdown.contains("- exit_code: 1"));

    let usage_json = dir.join("usage.json");
    let usage = run_test(&[
        manifest.to_str().unwrap(),
        "--batch",
        "--steps",
        "many",
        "--report-json",
        usage_json.to_str().unwrap(),
    ]);
    assert_eq!(usage.status.code(), Some(2), "{}", stderr(&usage));
    assert!(stderr(&usage).contains("invalid number 'many' for --steps"));
    assert!(
        !usage_json.exists(),
        "usage errors must not write a test report"
    );

    let scenario = write_scenario(&dir, "");
    let dry_json = dir.join("dry.json");
    let dry_report = run_test(&[
        "run",
        scenario.to_str().unwrap(),
        "--batch",
        "--dry-run",
        "--report-json",
        dry_json.to_str().unwrap(),
    ]);
    assert_eq!(dry_report.status.code(), Some(2), "{}", stderr(&dry_report));
    assert!(
        stderr(&dry_report).contains("--report-json/--report-md require a run"),
        "{}",
        stderr(&dry_report)
    );
    assert!(!dry_json.exists(), "--dry-run must not write a test report");

    let report_error = run_test(&[
        "run",
        scenario.to_str().unwrap(),
        "--batch",
        "--report-json",
        dir.to_str().unwrap(),
    ]);
    assert_eq!(
        report_error.status.code(),
        Some(1),
        "{}",
        stderr(&report_error)
    );
    let text = stderr(&report_error);
    assert!(text.contains("rhetsim-test: error:"), "{text}");
    assert!(text.contains("write test report"), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_binary_quick_mode_and_discovery_are_shared() {
    let manifest = run_test(&["-machine", "virt", "-nographic", "--print-manifest"]);
    assert_eq!(manifest.status.code(), Some(0), "{}", stderr(&manifest));
    assert!(stderr(&manifest).contains("boot.dtb is materialized"));
    assert!(stdout(&manifest).contains("name = \"riscv-virt\""));

    let machines = run_test(&["--list-machines", "--json"]);
    assert_eq!(machines.status.code(), Some(0), "{}", stderr(&machines));
    let entries: serde_json::Value =
        serde_json::from_str(&stdout(&machines)).expect("machines JSON");
    assert!(entries.as_array().is_some_and(|items| !items.is_empty()));
}

#[test]
fn test_driver_accepts_moved_test_flags_and_cli_rejects_them() {
    let dir = temp_dir("driver-flags");
    let scenario = write_scenario(&dir, "");
    let path = scenario.to_str().unwrap();
    let perf_dir = dir.join("perf");
    let args = [
        "run",
        path,
        "--batch",
        "--dry-run",
        "--child-stop-marker",
        "dpu0:OK",
        "--dump-mem",
        "0x80000000:16",
        "--media-frames",
        "1",
        "--kpu-perf-report",
        perf_dir.to_str().unwrap(),
    ];
    let driver = run_test(&args);
    assert_eq!(driver.status.code(), Some(0), "{}", stderr(&driver));

    let cli = run_cli(&args);
    assert_eq!(cli.status.code(), Some(2), "{}", stderr(&cli));
    assert!(cli.stdout.is_empty());
    let error = stderr(&cli);
    assert!(
        error.contains("unknown option '--child-stop-marker'"),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

const REPLAY_SCENARIO: &str = r#"name = "replay-demo"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576

[[units]]
id = "npu0"
kind = "rhetsim-npu-selfdef"

[units.config]
base = 268435456
"#;

fn create_replay_baseline(dir: &Path, flags: &[&str]) -> (PathBuf, PathBuf) {
    let scenario = dir.join("replay.toml");
    std::fs::write(&scenario, REPLAY_SCENARIO).expect("write replay scenario");
    let run_dir = dir.join("baseline-run");
    let mut child = Command::new(support::rhetsim_bin())
        .arg("run")
        .arg(&scenario)
        .arg("--monitor")
        .arg("stdio")
        .arg("--monitor-json")
        .arg("--run-dir")
        .arg(&run_dir)
        .args(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn baseline rhetsim");
    child
        .stdin
        .as_mut()
        .expect("piped stdin")
        .write_all(b"shutdown\n")
        .expect("write baseline monitor command");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait for baseline rhetsim");
    assert!(
        output.status.success(),
        "baseline failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (scenario, run_dir)
}

fn write_minimal_evidence(path: &Path, complete: bool, replayable: bool) {
    let mut document = serde_json::json!({
        "schema_version": 1,
        "complete": complete,
        "replayable": replayable,
        "manifest": {
            "name": "replay-demo",
            "digest": null,
            "source": "scenario",
        },
        "replay": {
            "backend": "platform",
            "seed": 0,
            "checker_mode": "off",
            "run_time_ns": null,
            "quantum_ns": null,
            "component_pins": {},
            "env": {},
        },
        "session": {
            "state": "destroyed",
            "steps": 0,
            "simulated_ns": null,
            "command_count": 0,
            "event_count": 0,
            "exit_code": 0,
            "exit_status": "ok",
        },
        "commands": [],
        "artifacts": [],
    });
    let digest = rhetsim_control::canonical_sha256(&document);
    let object = document.as_object_mut().unwrap();
    object.insert("digest_alg".to_string(), serde_json::json!("sha256"));
    object.insert("digest".to_string(), serde_json::json!(digest));
    object.insert("observed".to_string(), serde_json::json!({}));
    std::fs::write(
        path,
        serde_json::to_string_pretty(&document).expect("serialize evidence"),
    )
    .expect("write evidence");
}

#[test]
fn test_replay_matches_baseline_and_reports_mismatch() {
    let dir = temp_dir("replay");
    let (scenario, run_dir) = create_replay_baseline(
        &dir,
        &["--seed", "7", "--checker", "warn", "--quantum", "100"],
    );
    let evidence = run_dir.join("evidence.json");
    let report_json = dir.join("replay-report.json");
    let report_md = dir.join("replay-report.md");
    let output = run_test(&[
        "run",
        scenario.to_str().unwrap(),
        "--replay",
        evidence.to_str().unwrap(),
        "--report-json",
        report_json.to_str().unwrap(),
        "--report-md",
        report_md.to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "replay failed: {}",
        stderr(&output)
    );
    assert!(
        stdout(&output).contains("replay: matched"),
        "{}",
        stdout(&output)
    );
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report_json).expect("read replay report"))
            .expect("parse replay report");
    assert_eq!(report["report"], "rhetsim-test-run");
    assert_eq!(report["status"], "passed");
    assert_eq!(report["exit_code"], 0);
    assert_eq!(report["checker"], "warn");
    assert_eq!(report["run_time_ns"], 10000);
    assert_eq!(report["quantum_ns"], 100);
    assert_eq!(report["replay"]["status"], "matched");
    assert_eq!(report["replay"]["matched"], true);
    assert_eq!(report["replay"]["digest_match"], true);
    assert_eq!(report["replay"]["timeline_match"], true);
    assert_eq!(
        report["replay"]["first_divergence"],
        serde_json::Value::Null
    );
    assert!(report["replay"]["expected_digest"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert_eq!(
        report["replay"]["events"]["expected"],
        report["replay"]["events"]["actual"]
    );
    let markdown = std::fs::read_to_string(&report_md).expect("read replay markdown");
    assert!(markdown.contains("# RhetSim test report"), "{markdown}");
    assert!(markdown.contains("## Replay"), "{markdown}");
    assert!(markdown.contains("status: **passed**"), "{markdown}");

    // A self-consistent evidence bundle whose recorded canonical timeline
    // differs from the rerun must report the first event diff in field form.
    let split = dir.join("split");
    std::fs::create_dir_all(&split).unwrap();
    let mut expected = rhetsim_control::ReplayEvidence::load(&evidence).expect("load baseline");
    let destroyed = expected
        .timeline_events
        .iter_mut()
        .find(|event| event.kind == "session.state" && event.detail.contains("state=destroyed"))
        .expect("destroyed event");
    let original_detail = destroyed.detail.clone();
    destroyed.detail = format!("{original_detail} tampered");
    let timeline_digest =
        rhetsim_control::replay::timeline_sha256(expected.seed, &expected.timeline_events);
    let mut timeline_text = format!(
        "{{\"timeline\":1,\"schema_version\":1,\"seed\":{},\"digest_alg\":\"sha256\",\"canonical_digest\":\"{}\"}}\n",
        expected.seed, timeline_digest
    );
    for event in &expected.timeline_events {
        timeline_text.push_str(&serde_json::to_string(&event.to_value()).unwrap());
        timeline_text.push('\n');
    }
    std::fs::write(split.join("timeline.jsonl"), &timeline_text).unwrap();
    let mut evidence_value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&evidence).expect("read baseline evidence"))
            .expect("parse baseline evidence");
    evidence_value["timeline"]["digest"] = serde_json::json!(timeline_digest);
    evidence_value["artifacts"] = serde_json::json!([{
        "path": "timeline.jsonl",
        "bytes": timeline_text.len(),
        "sha256": rhetsim_core::digest::sha256_prefixed(timeline_text.as_bytes()),
    }]);
    evidence_value["observed"] = serde_json::json!({
        "host": {"os": "test", "arch": "test"},
    });
    {
        let mut body = evidence_value.clone();
        let object = body.as_object_mut().unwrap();
        object.remove("digest");
        object.remove("digest_alg");
        object.remove("observed");
        let digest = rhetsim_control::canonical_sha256(&body);
        evidence_value
            .as_object_mut()
            .unwrap()
            .insert("digest".to_string(), serde_json::json!(digest));
    }
    let split_evidence = split.join("evidence.json");
    std::fs::write(
        &split_evidence,
        serde_json::to_string_pretty(&evidence_value).unwrap(),
    )
    .unwrap();
    let diff_json = dir.join("diff.json");
    let diff = run_test(&[
        "run",
        scenario.to_str().unwrap(),
        "--replay",
        split_evidence.to_str().unwrap(),
        "--report-json",
        diff_json.to_str().unwrap(),
    ]);
    assert_eq!(diff.status.code(), Some(1), "{}", stderr(&diff));
    let error = stderr(&diff);
    assert!(
        error.contains("first divergence at canonical event"),
        "{error}"
    );
    assert!(error.contains("tampered"), "{error}");
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&diff_json).expect("read diff report"))
            .expect("parse diff report");
    assert_eq!(
        report["replay"]["first_divergence"]["kind"],
        "timeline_event"
    );
    assert_eq!(report["replay"]["first_divergence"]["field"], "detail");
    assert_eq!(
        report["replay"]["first_divergence"]["actual"],
        original_detail
    );
    assert_eq!(
        report["replay"]["first_divergence"]["expected"],
        format!("{original_detail} tampered")
    );
    let changed_scenario = dir.join("changed.toml");
    std::fs::write(
        &changed_scenario,
        REPLAY_SCENARIO.replace("name = \"replay-demo\"", "name = \"replay-other\""),
    )
    .expect("write changed scenario");
    let mismatch_json = dir.join("mismatch.json");
    let mismatch = run_test(&[
        "run",
        changed_scenario.to_str().unwrap(),
        "--replay",
        evidence.to_str().unwrap(),
        "--report-json",
        mismatch_json.to_str().unwrap(),
    ]);
    assert_eq!(mismatch.status.code(), Some(1), "{}", stderr(&mismatch));
    let error = stderr(&mismatch);
    assert!(error.contains("replay mismatch"), "{error}");
    assert!(error.contains("manifest_digest"), "{error}");
    assert!(stdout(&mismatch).contains("replay: mismatch"));
    let report: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&mismatch_json).expect("read mismatch report"),
    )
    .expect("parse mismatch report");
    assert_eq!(report["status"], "failed");
    assert_eq!(report["exit_code"], 1);
    assert_eq!(report["replay"]["status"], "mismatch");
    assert_eq!(report["replay"]["matched"], false);
    assert_eq!(report["replay"]["first_divergence"]["kind"], "replay_input");
    assert_eq!(
        report["replay"]["first_divergence"]["field"],
        "manifest_digest"
    );

    let cli_replayed = run_cli(&[
        "run",
        scenario.to_str().unwrap(),
        "--replay",
        evidence.to_str().unwrap(),
    ]);
    assert_eq!(
        cli_replayed.status.code(),
        Some(0),
        "{}",
        stderr(&cli_replayed)
    );
    assert!(
        stdout(&cli_replayed).contains("replay: matched"),
        "{}",
        stdout(&cli_replayed)
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_replay_skips_partial_and_non_replayable_evidence() {
    let dir = temp_dir("replay-skip");
    let scenario = write_scenario(&dir, "");
    let partial = dir.join("partial.json");
    write_minimal_evidence(&partial, false, true);
    let partial_report = dir.join("partial-report.json");
    let output = run_test(&[
        "run",
        scenario.to_str().unwrap(),
        "--replay",
        partial.to_str().unwrap(),
        "--report-json",
        partial_report.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    let error = stderr(&output);
    assert!(error.contains("skipped"), "{error}");
    assert!(error.contains("complete=false"), "{error}");
    let report: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&partial_report).expect("read partial report"),
    )
    .expect("parse partial report");
    assert_eq!(report["status"], "skipped");
    assert_eq!(report["exit_code"], 3);
    assert_eq!(report["replay"]["status"], "skipped");

    let kvm = dir.join("kvm.json");
    write_minimal_evidence(&kvm, true, false);
    let output = run_test(&[
        "run",
        scenario.to_str().unwrap(),
        "--replay",
        kvm.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    let error = stderr(&output);
    assert!(error.contains("skipped"), "{error}");
    assert!(error.contains("replayable=false"), "{error}");

    let tampered = dir.join("tampered.json");
    let mut document: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&partial).expect("read partial evidence"))
            .expect("parse partial evidence");
    document["manifest"]["name"] = serde_json::json!("tampered");
    std::fs::write(&tampered, serde_json::to_string_pretty(&document).unwrap()).unwrap();
    let output = run_test(&[
        "run",
        scenario.to_str().unwrap(),
        "--replay",
        tampered.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("evidence canonical digest mismatch"),
        "{}",
        stderr(&output)
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn replay_guard_uses_effective_manifest_and_override_digests() {
    use rhetsim_cli::boot::platform::{BootPreparationOptions, RunPreparation};
    use rhetsim_cli::cli::args::ParsedArgs;
    use rhetsim_cli::cli::logging::Options as DiagOptions;

    let dir = temp_dir("override-replay");
    let manifest = r#"schema_version = 2
name = "override-digest"

[boot]
firmware = "missing.bin"

[[domains]]
id = "root"

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[domains.units.config]
base = 2147483648
size = 1048576

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"
"#;
    let manifest_path = dir.join("boot.toml");
    std::fs::write(&manifest_path, manifest).expect("write manifest");
    let document = rhetsim_manifest::load_document_from_str(manifest)
        .expect("parse manifest")
        .document;
    let parsed = ParsedArgs::parse(&[
        "rhetsim".to_string(),
        manifest_path.to_string_lossy().into_owned(),
        "--batch".to_string(),
        "-m".to_string(),
        "128M".to_string(),
    ])
    .expect("parse args");
    let diag = DiagOptions {
        level: rhetsim_core::diag::LogLevel::Error,
        log_file: None,
        trace: Vec::new(),
        trace_file: None,
    };
    let preparation = RunPreparation::new(
        &document,
        &dir,
        &parsed,
        &diag,
        BootPreparationOptions::default(),
        None,
    )
    .expect("prepare manifest");
    let manifest_digest = preparation
        .manifest_digest
        .clone()
        .expect("effective digest");
    let overrides_digest = preparation
        .overrides_digest
        .clone()
        .expect("override digest");

    let timeline = rhetsim_core::time::Timeline::new(7);
    let timeline_text = timeline.to_jsonl();
    std::fs::write(dir.join("timeline.jsonl"), &timeline_text).expect("write timeline");
    let timeline_sha = rhetsim_core::digest::sha256_prefixed(timeline_text.as_bytes());
    let mut evidence = serde_json::json!({
        "schema_version": 1,
        "complete": true,
        "replayable": true,
        "manifest": {
            "name": "override-digest",
            "digest": manifest_digest,
            "source": "manifest",
        },
        "replay": {
            "backend": "platform",
            "seed": 7,
            "checker_mode": "off",
            "run_time_ns": 1000,
            "quantum_ns": 100,
            "max_reboots": 0,
            "overrides_digest": overrides_digest,
            "component_pins": {},
            "env": {},
        },
        "session": {
            "state": "destroyed",
            "steps": 0,
            "simulated_ns": 0,
            "command_count": 0,
            "event_count": 0,
            "exit_code": 0,
            "exit_status": "ok",
        },
        "commands": [],
        "artifacts": [{
            "path": "timeline.jsonl",
            "bytes": timeline_text.len(),
            "sha256": timeline_sha,
        }],
        "timeline": {
            "path": "timeline.jsonl",
            "digest": timeline.canonical_sha256(),
            "events": 0,
            "canonical": 0,
            "observed": 0,
        },
    });
    let sign = |document: &mut serde_json::Value| {
        let mut body = document.clone();
        let object = body.as_object_mut().expect("object");
        object.remove("digest");
        object.remove("digest_alg");
        object.remove("observed");
        let digest = rhetsim_control::canonical_sha256(&body);
        let object = document.as_object_mut().expect("object");
        object.insert("digest_alg".to_string(), serde_json::json!("sha256"));
        object.insert("digest".to_string(), serde_json::json!(digest));
        object.insert("observed".to_string(), serde_json::json!({}));
    };
    sign(&mut evidence);
    let evidence_path = dir.join("evidence.json");
    std::fs::write(
        &evidence_path,
        serde_json::to_string_pretty(&evidence).expect("serialize evidence"),
    )
    .expect("write evidence");

    // Different memory override: effective manifest digest mismatch stops
    // replay before platform realization.
    let mismatch = Command::new(support::cli_bin())
        .arg("run")
        .arg(&manifest_path)
        .arg("--replay")
        .arg(&evidence_path)
        .arg("-m")
        .arg("64M")
        .output()
        .expect("run replay mismatch");
    assert_eq!(mismatch.status.code(), Some(1), "{}", stderr(&mismatch));
    let text = stderr(&mismatch);
    assert!(text.contains("manifest_digest"), "{text}");

    // Same override reaches the bundle digest checks; only the missing
    // firmware asset fails afterwards.
    let matched = Command::new(support::cli_bin())
        .arg("run")
        .arg(&manifest_path)
        .arg("--replay")
        .arg(&evidence_path)
        .arg("-m")
        .arg("128M")
        .output()
        .expect("run replay same override");
    let text = stderr(&matched);
    assert!(
        !text.contains("replay input") && !text.contains("overrides_digest"),
        "{text}"
    );

    // Tampering the recorded override digest is rejected explicitly even
    // when the effective manifest digest matches.
    evidence["replay"]["overrides_digest"] = serde_json::json!("sha256:other");
    sign(&mut evidence);
    std::fs::write(
        &evidence_path,
        serde_json::to_string_pretty(&evidence).expect("serialize evidence"),
    )
    .expect("rewrite evidence");
    let tampered = Command::new(support::cli_bin())
        .arg("run")
        .arg(&manifest_path)
        .arg("--replay")
        .arg(&evidence_path)
        .arg("-m")
        .arg("128M")
        .output()
        .expect("run replay override mismatch");
    assert_eq!(tampered.status.code(), Some(1), "{}", stderr(&tampered));
    let text = stderr(&tampered);
    assert!(text.contains("overrides_digest"), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}
