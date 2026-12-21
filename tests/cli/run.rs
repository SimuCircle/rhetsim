//! CLI-UX P1.A — `rhetsim run <scenario|manifest>` and scenario sources.

#[path = "../support/mod.rs"]
mod support;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("rhetsim-run-{label}-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_in(dir: Option<&Path>, args: &[&str]) -> Output {
    let mut command = Command::new(support::rhetsim_bin());
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    command.args(args).output().expect("run rhetsim")
}

fn scenario_text(extra: &str) -> String {
    format!(
        r#"name = "run-demo"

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

#[test]
fn run_dry_run_validates_and_prints_boot_plan() {
    let dir = temp_dir("dry");
    let scenario = write_scenario(
        &dir,
        r#"[scenario]
schema_version = 1
description = "dry-run demo"
markers = ["RHETSIM_INIT_OK"]

[scenario.run]
run_time_ns = 1000
quantum_ns = 100
"#,
    );
    let output = run_in(None, &["run", scenario.to_str().unwrap(), "--dry-run"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stdout.contains("Boot asset plan for 'run-demo':"),
        "{stdout}"
    );
    assert!(stderr.contains("Scenario: dry-run demo"), "{stderr}");
    assert!(!stderr.contains("Platform: run-demo"), "{stderr}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn run_executes_a_non_tty_source_in_batch_mode() {
    let dir = temp_dir("batch");
    let scenario = write_scenario(&dir, "[scenario]\ndescription = \"batch demo\"\n");
    for args in [
        vec!["run", scenario.to_str().unwrap()],
        vec!["run", scenario.to_str().unwrap(), "--batch"],
        vec!["run", scenario.to_str().unwrap(), "--time", "1000"],
    ] {
        let output = run_in(None, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {stderr}");
        assert!(stderr.contains("Platform: run-demo"), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn run_resolves_scenario_names_from_scenarios_dir_and_env() {
    let dir = temp_dir("named");
    let scenarios = dir.join("scenarios");
    std::fs::create_dir_all(&scenarios).unwrap();
    std::fs::write(scenarios.join("demo.toml"), scenario_text("")).unwrap();
    let output = run_in(Some(&dir), &["run", "demo", "--dry-run"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Boot asset plan for 'run-demo':"));

    let env_dir = temp_dir("env-scenarios");
    std::fs::write(env_dir.join("other.toml"), scenario_text("")).unwrap();
    let output = Command::new(support::rhetsim_bin())
        .current_dir(&dir)
        .env("RHETSIM_SCENARIOS", &env_dir)
        .args(["run", "other", "--dry-run"])
        .output()
        .expect("run rhetsim");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Boot asset plan for 'run-demo':"));
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(env_dir);
}

#[test]
fn run_rejects_invalid_invocations_and_metadata() {
    let dir = temp_dir("errors");
    let scenario = write_scenario(&dir, "[scenario]\nschema_version = 2\n");

    let missing = run_in(None, &["run"]);
    assert_eq!(missing.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("missing run source"), "{stderr}");

    let extra = run_in(None, &["run", scenario.to_str().unwrap(), "extra"]);
    assert_eq!(extra.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&extra.stderr);
    assert!(stderr.contains("unexpected argument 'extra'"), "{stderr}");

    let conflict = run_in(
        None,
        &[
            "run",
            scenario.to_str().unwrap(),
            "--dry-run",
            "--print-expanded",
        ],
    );
    assert_eq!(conflict.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&conflict.stderr);
    assert!(stderr.contains("--dry-run cannot be combined"), "{stderr}");

    let missing_file = run_in(None, &["run", "/nonexistent/rhetsim-scenario.toml"]);
    assert_eq!(missing_file.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&missing_file.stderr);
    assert!(stderr.contains("scenario file not found"), "{stderr}");

    let bad_schema = run_in(None, &["run", scenario.to_str().unwrap(), "--dry-run"]);
    assert_eq!(bad_schema.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&bad_schema.stderr);
    assert!(
        stderr.contains("unsupported scenario schema_version 2"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn run_rejects_invalid_time_budgets_as_usage() {
    let dir = temp_dir("time-errors");
    let scenario = write_scenario(&dir, "");
    for (extra, needle) in [
        (
            &["--run-time", "later"][..],
            "invalid number 'later' for --run-time",
        ),
        (&["--seed", "abc"][..], "invalid number 'abc' for --seed"),
        (
            &["--quantum", "later"][..],
            "invalid number 'later' for --quantum",
        ),
        (&["--quantum", "0"][..], "--quantum must be greater than 0"),
        (
            &["--run-time", "5", "--boot-timeout", "1"][..],
            "--run-time and --boot-timeout cannot be combined",
        ),
        (
            &["--boot-timeout", "1"][..],
            "--boot-timeout applies only to KVM platform runs",
        ),
    ] {
        let mut args = vec!["run", scenario.to_str().unwrap(), "--batch"];
        args.extend_from_slice(extra);
        let output = run_in(None, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        assert!(
            stderr.contains(&format!("rhetsim: error: {needle}")),
            "{args:?}: {stderr}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn batch_run_writes_evidence_bundle_and_accepts_run_dir() {
    let dir = temp_dir("batch-evidence");
    let scenario = write_scenario(&dir, "");
    let run_dir = dir.join("run-out");
    let output = run_in(
        Some(&dir),
        &[
            "run",
            scenario.to_str().unwrap(),
            "--batch",
            "--time",
            "1000",
            "--run-dir",
            run_dir.to_str().unwrap(),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let evidence: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("evidence.json"),
    )
    .expect("parse evidence");
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["replayable"], true);
    assert_eq!(evidence["session"]["state"], "destroyed");
    assert_eq!(evidence["session"]["exit_status"], "ok");
    assert_eq!(evidence["replay"]["run_time_ns"], 1000);
    assert_eq!(evidence["replay"]["seed"], 0);
    for name in [
        "timeline.jsonl",
        "metrics.json",
        "checker.json",
        "report.md",
    ] {
        assert!(run_dir.join(name).is_file(), "missing {name}");
    }
    let paths: Vec<&str> = evidence["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|artifact| artifact["path"].as_str())
        .collect();
    assert!(paths.contains(&"report.md"));
    assert!(paths.contains(&"timeline.jsonl"));
    let show = run_in(
        Some(&dir),
        &[
            "--error-json",
            "evidence",
            "show",
            run_dir.to_str().unwrap(),
        ],
    );
    assert!(
        show.status.success(),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    let replay = run_in(
        Some(&dir),
        &[
            "run",
            scenario.to_str().unwrap(),
            "--replay",
            run_dir.join("evidence.json").to_str().unwrap(),
        ],
    );
    assert!(
        replay.status.success(),
        "batch replay failed: {}",
        String::from_utf8_lossy(&replay.stderr)
    );
    assert!(
        String::from_utf8_lossy(&replay.stdout).contains("replay: matched"),
        "{}",
        String::from_utf8_lossy(&replay.stdout)
    );

    // Default batch run directory is ./rhetsim-runs/<name>-<pid>.
    let default_cwd = dir.join("default-cwd");
    std::fs::create_dir_all(&default_cwd).unwrap();
    let output = run_in(
        Some(&default_cwd),
        &[
            "run",
            scenario.to_str().unwrap(),
            "--batch",
            "--time",
            "1000",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let runs = default_cwd.join("rhetsim-runs");
    let mut entries: Vec<_> = std::fs::read_dir(&runs)
        .expect("default rhetsim-runs")
        .filter_map(Result::ok)
        .collect();
    assert_eq!(entries.len(), 1);
    let default_run = entries.pop().unwrap().path();
    assert!(default_run.join("evidence.json").is_file());
    let evidence: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(default_run.join("evidence.json")).unwrap())
            .unwrap();
    assert_eq!(evidence["complete"], true);
    let _ = std::fs::remove_dir_all(dir);
}
