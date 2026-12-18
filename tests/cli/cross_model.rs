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
        "rhetsim-cli-cross-model-{label}-{}",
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
        .expect("run rhetsim-cli")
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
    // One pass per fidelity level declared by the KPU class plus the perf
    // provider models (functional + analytical + loose + approximate).
    assert!(stderr.contains("pass 1/4"), "{stderr}");
    assert!(stderr.contains("pass 4/4"), "{stderr}");
    assert!(stderr.contains("compared 4 model passes"), "{stderr}");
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
    assert_eq!(cross["models"].as_array().unwrap().len(), 4, "{checker}");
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
