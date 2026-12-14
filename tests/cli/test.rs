//! CLI-UX P1.C — `rhetsim-test` binary scoping, exit codes and reports.

#[path = "../support/mod.rs"]
mod support;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
        .expect("run rhetsim-cli")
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
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-cli-test-{label}-{}-{id}",
        std::process::id()
    ));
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
        "Test hooks:",
        "--child-stop-marker <domain>:<marker>",
        "Test frontend:",
        "Exit codes: 0 pass, 1 fail/runtime, 2 usage, 3 skip/partial (reserved).",
        "deterministic reports with an FNV-1a64 digest.",
    ] {
        assert!(text.contains(needle), "test help is missing {needle:?}");
    }
    assert!(!text.contains("Use 'rhetsim-cli"), "{text}");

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
    let mut saw_test_only = false;
    for option in entries {
        let name = option
            .get("name")
            .and_then(toml::Value::as_str)
            .expect("option name");
        let binary = option
            .get("binary")
            .and_then(toml::Value::as_str)
            .expect("option binary metadata");
        match binary {
            "rhetsim-cli" => {
                assert!(cli_help.contains(name), "CLI help missing {name}");
                assert!(!test_help.contains(name), "test help leaked {name}");
            }
            "rhetsim-test" => {
                saw_test_only = true;
                assert!(test_help.contains(name), "test help missing {name}");
                assert!(!cli_help.contains(name), "CLI help leaked {name}");
            }
            "both" => {
                assert!(cli_help.contains(name), "CLI help missing {name}");
                assert!(test_help.contains(name), "test help missing {name}");
            }
            other => panic!("unexpected binary metadata {other:?} for {name}"),
        }
    }
    assert!(
        saw_test_only,
        "options.toml has no rhetsim-test-only options"
    );

    let cli_rejected = run_cli(&["--report-json", "/tmp/x.json", "--batch"]);
    assert_eq!(
        cli_rejected.status.code(),
        Some(2),
        "{}",
        stderr(&cli_rejected)
    );
    assert!(cli_rejected.stdout.is_empty());
    let error = stderr(&cli_rejected);
    assert!(error.starts_with("rhetsim-cli: error:"), "{error}");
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
        text.contains("rhetsim-test: error: Failed to read firmware"),
        "{text}"
    );
    let payload: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&failed_json).expect("read failed JSON report"),
    )
    .expect("parse failed report");
    assert_eq!(payload["manifest"], "test-boot-missing");
    assert_eq!(payload["source"], "manifest");
    assert_eq!(payload["route"], "firmware_boot");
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
fn existing_test_flags_stay_available_to_both_frontends() {
    let dir = temp_dir("compat");
    let scenario = write_scenario(&dir, "");
    let path = scenario.to_str().unwrap();
    for binary in [support::test_bin(), support::cli_bin()] {
        let output = Command::new(&binary)
            .args([
                "run",
                path,
                "--batch",
                "--dry-run",
                "--child-stop-marker",
                "dpu0:OK",
                "--dump-mem",
                "0x80000000:16",
            ])
            .output()
            .expect("run frontend");
        assert_eq!(
            output.status.code(),
            Some(0),
            "{binary:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}
