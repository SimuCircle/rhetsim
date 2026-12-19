//! `--cross-model` multi-pass CLI runs (A2 runtime wiring).
//!
//! A manifest with a multi-fidelity component (the built-in KPU class gains
//! Analytical/Loose/Approximate models from the perf provider) runs once per
//! declared fidelity level; the merged evidence bundle must contain the
//! `cross_model` summary section with the A2 rule names.

use std::path::PathBuf;
use std::process::{Command, Output};

#[path = "../support/mod.rs"]
mod support;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-cross-model-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_in(dir: &std::path::Path, args: &[&str]) -> Output {
    Command::new(support::cli_bin())
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run rhetsim")
}

fn run_fixture_in(dir: &std::path::Path, args: &[&str]) -> Output {
    Command::new(support::cross_model_fixture_cli_bin())
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run cross-model fixture CLI")
}

fn fixture_manifest(dir: &std::path::Path, label: &str, contents: &str) -> PathBuf {
    let path = dir.join(format!("{label}.toml"));
    std::fs::write(&path, contents).expect("write manifest");
    path
}

fn read_checker(dir: &std::path::Path, name: &str) -> serde_json::Value {
    let path = dir
        .join("rhetsim-runs")
        .join(format!("{name}-cross-model"))
        .join("checker.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).expect("checker json")
}

fn rule_names(document: &serde_json::Value) -> Vec<String> {
    document["cross_model"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rule| rule.as_str().unwrap().to_string())
        .collect()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn scenario_with_kpu(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("kpu.toml");
    std::fs::write(
        &path,
        r#"name = "kpu-cross-model"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576

[[units]]
id = "kpu0"
kind = "rhetsim-accel-kpu"

[units.config]
base = 1073741824
"#,
    )
    .expect("write manifest");
    path
}

#[test]
fn cross_model_runs_all_fidelities_and_writes_merged_evidence() {
    let dir = temp_dir("kpu");
    let manifest = scenario_with_kpu(&dir);
    let output = run_in(
        &dir,
        &[
            "run",
            manifest.to_str().unwrap(),
            "--cross-model",
            "--checker",
            "warn",
            "--time",
            "1000",
        ],
    );
    let stderr = stderr_text(&output);
    assert!(output.status.success(), "{stderr}");
    // One pass per fidelity level declared by the multi-fidelity units
    // (functional + analytical + loose + approximate); dram0 and kpu0 each
    // contribute one observation per pass.
    assert!(stderr.contains("pass 1/4"), "{stderr}");
    assert!(stderr.contains("pass 4/4"), "{stderr}");
    assert!(
        stderr.contains("compared 8 unit observations across 4 passes"),
        "{stderr}"
    );
    assert!(stderr.contains("cross_model"), "{stderr}");

    let checker_path = dir
        .join("rhetsim-runs")
        .join("kpu-cross-model-cross-model")
        .join("checker.json");
    let checker = std::fs::read_to_string(&checker_path).expect("checker.json written");
    let document: serde_json::Value = serde_json::from_str(&checker).expect("valid json");
    assert_eq!(document["checked"], serde_json::json!(true));
    assert_eq!(document["mode"], serde_json::json!("warn"));
    assert_eq!(document["passed"], serde_json::json!(true));
    let cross = &document["cross_model"];
    let models: Vec<&str> = cross["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model.as_str().unwrap())
        .collect();
    assert_eq!(models.len(), 8, "{checker}");
    assert!(models.contains(&"kpu0:functional"), "{models:?}");
    assert!(
        models.contains(&"kpu0:performance-analytical"),
        "{models:?}"
    );
    assert!(models.contains(&"dram0:functional"), "{models:?}");
    let rules: Vec<&str> = cross["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rule| rule.as_str().unwrap())
        .collect();
    assert_eq!(
        rules,
        vec![
            "cross_model_canonical_event",
            "cross_model_invariant_metric",
            "cross_model_tolerance"
        ]
    );
    assert!(document["digest"].is_string());
    assert_eq!(
        document["summary"]["total"],
        serde_json::json!(0),
        "idle workload must not violate cross-model rules: {checker}"
    );
    let metrics = std::fs::read_to_string(
        dir.join("rhetsim-runs")
            .join("kpu-cross-model-cross-model")
            .join("metrics.json"),
    )
    .expect("metrics.json written");
    let metrics: serde_json::Value = serde_json::from_str(&metrics).expect("valid metrics json");
    assert!(metrics["units"].is_array());
    let run_dir = dir.join("rhetsim-runs").join("kpu-cross-model-cross-model");
    for pass in [
        "metrics-pass-1-functional.json",
        "metrics-pass-2-analytical.json",
        "metrics-pass-3-loose.json",
        "metrics-pass-4-approximate.json",
    ] {
        assert!(run_dir.join(pass).is_file(), "missing {pass}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_model_rejects_off_checker_mode() {
    let dir = temp_dir("off");
    let manifest = scenario_with_kpu(&dir);
    let output = run_in(
        &dir,
        &[
            "run",
            manifest.to_str().unwrap(),
            "--cross-model",
            "--time",
            "1000",
        ],
    );
    let stderr = stderr_text(&output);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("--cross-model requires --checker warn or --checker fail"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_model_rejects_monitors_and_documents_without_multi_fidelity_units() {
    let dir = temp_dir("usage");
    let manifest = scenario_with_kpu(&dir);
    let with_monitor = run_in(
        &dir,
        &[
            "run",
            manifest.to_str().unwrap(),
            "--cross-model",
            "--checker",
            "warn",
            "--monitor",
            "stdio",
        ],
    );
    let stderr = stderr_text(&with_monitor);
    assert!(!with_monitor.status.success(), "{stderr}");
    assert!(
        stderr.contains("--cross-model cannot be combined with --monitor"),
        "{stderr}"
    );

    // A manifest without multi-fidelity units must be rejected up front.
    let plain = dir.join("plain.toml");
    std::fs::write(
        &plain,
        r#"name = "plain"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

[units.config]
base = 251658240
"#,
    )
    .expect("write manifest");
    let no_units = run_in(
        &dir,
        &[
            "run",
            plain.to_str().unwrap(),
            "--cross-model",
            "--checker",
            "warn",
            "--time",
            "1000",
        ],
    );
    let stderr = stderr_text(&no_units);
    assert!(!no_units.status.success(), "{stderr}");
    assert!(
        stderr.contains("requires at least one unit whose class declares multiple fidelity levels"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_model_isolates_unit_metrics_and_model_families() {
    let dir = temp_dir("multi-family");
    let manifest = fixture_manifest(
        &dir,
        "multi-family",
        r#"name = "multi-family"

[[units]]
id = "kpu0"
kind = "rhetsim-accel-kpu"

[units.config]
base = 0x80400000

[[units]]
id = "ai2d0"
kind = "rhetsim-accel-ai2d"

[units.config]
base = 0x80400C00

[[units]]
id = "npu0"
kind = "rhetsim-accel-npu"

[units.config]
base = 0x80402000
"#,
    );
    let output = run_in(
        &dir,
        &[
            "run",
            manifest.to_str().unwrap(),
            "--cross-model",
            "--checker",
            "warn",
        ],
    );
    let stderr = stderr_text(&output);
    assert!(output.status.success(), "{stderr}");
    let checker = read_checker(&dir, "multi-family");
    assert_eq!(checker["passed"], serde_json::json!(true), "{checker}");
    assert_eq!(checker["summary"]["total"], serde_json::json!(0));
    let models: Vec<&str> = checker["cross_model"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model.as_str().unwrap())
        .collect();
    assert_eq!(models.len(), 12, "{models:?}");
    assert!(
        models.contains(&"kpu0:performance-analytical"),
        "{models:?}"
    );
    assert!(
        models.contains(&"ai2d0:performance-analytical"),
        "{models:?}"
    );
    assert!(models.contains(&"npu0:analytical"), "{models:?}");
    assert_eq!(
        rule_names(&checker),
        vec![
            "cross_model_canonical_event",
            "cross_model_invariant_metric",
            "cross_model_tolerance"
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_model_supports_multiple_instances_of_one_kind() {
    let dir = temp_dir("multi-instance");
    let manifest = fixture_manifest(
        &dir,
        "multi-instance",
        r#"name = "multi-instance"

[[units]]
id = "kpu0"
kind = "rhetsim-accel-kpu"

[units.config]
base = 0x80400000

[[units]]
id = "kpu1"
kind = "rhetsim-accel-kpu"

[units.config]
base = 0x80401000
"#,
    );
    let output = run_in(
        &dir,
        &[
            "run",
            manifest.to_str().unwrap(),
            "--cross-model",
            "--checker",
            "warn",
        ],
    );
    let stderr = stderr_text(&output);
    assert!(output.status.success(), "{stderr}");
    let checker = read_checker(&dir, "multi-instance");
    assert_eq!(checker["summary"]["total"], serde_json::json!(0));
    let models: Vec<&str> = checker["cross_model"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model.as_str().unwrap())
        .collect();
    assert_eq!(models.len(), 8, "{models:?}");
    assert!(models.contains(&"kpu0:functional"), "{models:?}");
    assert!(models.contains(&"kpu1:functional"), "{models:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_model_expands_composite_child_units() {
    let dir = temp_dir("composite");
    let manifest = fixture_manifest(
        &dir,
        "composite",
        r#"schema_version = 2
name = "composite-npu"

[[domains]]
id = "root"

[[domains.units]]
id = "accel0"
kind = "rhetsim-misc-composite-npu"
"#,
    );
    let output = run_in(
        &dir,
        &[
            "run",
            manifest.to_str().unwrap(),
            "--cross-model",
            "--checker",
            "warn",
        ],
    );
    let stderr = stderr_text(&output);
    assert!(output.status.success(), "{stderr}");
    let checker = read_checker(&dir, "composite-npu");
    assert_eq!(checker["summary"]["total"], serde_json::json!(0));
    let models: Vec<&str> = checker["cross_model"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model.as_str().unwrap())
        .collect();
    assert!(models.contains(&"accel0.npu0:functional"), "{models:?}");
    assert!(models.contains(&"accel0.npu0:analytical"), "{models:?}");
    assert!(models.contains(&"accel0.sram0:functional"), "{models:?}");
    assert!(
        !stderr
            .contains("requires at least one unit whose class declares multiple fidelity levels"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_model_fail_writes_evidence_and_per_pass_metrics() {
    let dir = temp_dir("fixture-fail");
    let manifest = fixture_manifest(
        &dir,
        "fixture-fail",
        r#"name = "fixture-fail"

[[units]]
id = "u0"
kind = "rhetsim-fixture-cross-model"

[units.config]
mode = "event_mismatch"
"#,
    );
    let output = run_fixture_in(
        &dir,
        &[
            "run",
            manifest.to_str().unwrap(),
            "--cross-model",
            "--checker",
            "fail",
        ],
    );
    let stderr = stderr_text(&output);
    assert!(
        !output.status.success(),
        "Fail mode must reject a violation: {stderr}"
    );
    assert!(
        stderr.contains("cross-model checker failed with 1 violation(s) (1 cross-model, 0 memory)"),
        "{stderr}"
    );
    let checker = read_checker(&dir, "fixture-fail");
    assert_eq!(checker["mode"], serde_json::json!("fail"));
    assert_eq!(checker["passed"], serde_json::json!(false));
    assert_eq!(checker["status"], serde_json::json!("failed"));
    assert_eq!(checker["summary"]["total"], serde_json::json!(1));
    assert_eq!(
        checker["summary"]["by_rule"][0]["rule"],
        serde_json::json!("cross_model_canonical_event")
    );
    assert!(checker["violations"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("unit 'u0'"));
    let run_dir = dir.join("rhetsim-runs").join("fixture-fail-cross-model");
    assert!(run_dir.join("checker.json").is_file());
    assert!(run_dir.join("metrics.json").is_file());
    assert!(run_dir.join("metrics-pass-1-functional.json").is_file());
    assert!(run_dir.join("metrics-pass-2-loose.json").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_model_non_deterministic_modes_skip_canonical_events() {
    let dir = temp_dir("non-deterministic");
    let free = fixture_manifest(
        &dir,
        "free-running",
        r#"schema_version = 2
name = "fixture-free"

[[domains]]
id = "root"
execution = { local = "free_running" }

[[domains.units]]
id = "u0"
kind = "rhetsim-fixture-cross-model"

[domains.units.config]
mode = "event_mismatch"
"#,
    );
    let output = run_fixture_in(
        &dir,
        &[
            "run",
            free.to_str().unwrap(),
            "--cross-model",
            "--checker",
            "fail",
        ],
    );
    let stderr = stderr_text(&output);
    assert!(output.status.success(), "{stderr}");
    let checker = read_checker(&dir, "fixture-free");
    assert_eq!(checker["summary"]["total"], serde_json::json!(0));
    assert_eq!(
        rule_names(&checker),
        vec!["cross_model_invariant_metric", "cross_model_tolerance"]
    );

    let mttcg = fixture_manifest(
        &dir,
        "mttcg",
        r#"name = "fixture-mttcg"

[[units]]
id = "u0"
kind = "rhetsim-fixture-cross-model"

[units.config]
mode = "event_mismatch"
"#,
    );
    let output = run_fixture_in(
        &dir,
        &[
            "run",
            mttcg.to_str().unwrap(),
            "--cross-model",
            "--checker",
            "fail",
            "--mttcg",
        ],
    );
    let stderr = stderr_text(&output);
    assert!(output.status.success(), "{stderr}");
    let checker = read_checker(&dir, "fixture-mttcg");
    assert_eq!(checker["summary"]["total"], serde_json::json!(0));
    assert_eq!(
        rule_names(&checker),
        vec!["cross_model_invariant_metric", "cross_model_tolerance"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_model_rejects_inspect_dry_run_and_fidelity_overrides() {
    let dir = temp_dir("option-combinations");
    let manifest = scenario_with_kpu(&dir);
    let path = manifest.to_str().unwrap();
    for args in [
        vec![
            "run",
            path,
            "--cross-model",
            "--checker",
            "warn",
            "--dry-run",
        ],
        vec![
            "run",
            path,
            "--cross-model",
            "--checker",
            "warn",
            "--print-boot-plan",
        ],
    ] {
        let output = run_in(&dir, &args);
        let stderr = stderr_text(&output);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains("--cross-model cannot be combined with --dry-run or inspect options"),
            "{stderr}"
        );
    }
    for (flag, value) in [
        ("--fidelity", "loose"),
        ("--fidelity-for", "rhetsim-accel-kpu=loose"),
        ("--kpu-model", "functional"),
        ("--ai2d-model", "functional"),
    ] {
        let output = run_in(
            &dir,
            &[
                "run",
                path,
                "--cross-model",
                "--checker",
                "warn",
                flag,
                value,
            ],
        );
        let stderr = stderr_text(&output);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains(
                "--cross-model cannot be combined with --fidelity/--fidelity-for/--kpu-model/--ai2d-model"
            ),
            "{stderr}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_model_quick_mode_rejects_unsupported_options() {
    let dir = temp_dir("quick");
    let cross = run_in(
        &dir,
        &["-machine", "virt", "--cross-model", "--checker", "warn"],
    );
    let stderr = stderr_text(&cross);
    assert!(!cross.status.success(), "{stderr}");
    assert!(
        stderr.contains("--cross-model is not supported in quick mode"),
        "{stderr}"
    );
    for (flag, value) in [
        ("--fidelity", "accurate"),
        ("--fidelity-for", "rhetsim-accel-kpu=loose"),
        ("--kpu-model", "functional"),
        ("--ai2d-model", "functional"),
    ] {
        let output = run_in(&dir, &["-machine", "virt", flag, value]);
        let stderr = stderr_text(&output);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains(&format!("{flag} is not supported in quick mode")),
            "{stderr}"
        );
    }
    let bad_checker = run_in(&dir, &["-machine", "virt", "--checker", "bogus"]);
    let stderr = stderr_text(&bad_checker);
    assert!(!bad_checker.status.success(), "{stderr}");
    assert!(stderr.contains("unknown checker mode 'bogus'"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_frontend_rejects_cross_model_with_replay() {
    let dir = temp_dir("replay");
    let manifest = scenario_with_kpu(&dir);
    let output = Command::new(support::test_bin())
        .current_dir(&dir)
        .args([
            "run",
            manifest.to_str().unwrap(),
            "--cross-model",
            "--replay",
            "evidence.json",
        ])
        .output()
        .expect("run rhetsim-test");
    let stderr = stderr_text(&output);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("--cross-model is not available for the test binary"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_model_reports_invariant_and_tolerance_violations_per_unit() {
    let dir = temp_dir("fixture-rules");
    for (mode, expected_rule) in [
        ("invariant_mismatch", "cross_model_invariant_metric"),
        ("tolerance_mismatch", "cross_model_tolerance"),
    ] {
        let contents = format!(
            r#"name = "fixture-{mode}"

[[units]]
id = "u0"
kind = "rhetsim-fixture-cross-model"

[units.config]
mode = "{mode}"
"#
        );
        let manifest = fixture_manifest(&dir, mode, &contents);
        let output = run_fixture_in(
            &dir,
            &[
                "run",
                manifest.to_str().unwrap(),
                "--cross-model",
                "--checker",
                "warn",
            ],
        );
        let stderr = stderr_text(&output);
        assert!(output.status.success(), "{stderr}");
        let checker = read_checker(&dir, &format!("fixture-{mode}"));
        assert_eq!(
            checker["summary"]["total"],
            serde_json::json!(1),
            "{checker}"
        );
        assert_eq!(
            checker["summary"]["by_rule"][0]["rule"],
            serde_json::json!(expected_rule),
            "{checker}"
        );
        assert!(checker["violations"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("unit 'u0'"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
