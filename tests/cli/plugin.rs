//! A7.1 — CLI `--plugin` startup loading and manifest integration.

#[path = "../support/mod.rs"]
mod support;
use serde_json::Value;
use std::process::{Command, Output};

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

fn plugin_library() -> std::path::PathBuf {
    support::build_workspace_cdylib(
        "rhetsim-plugin-timer-fixture",
        "rhetsim_plugin_timer_fixture",
    )
}

const VALID_MANIFEST: &str = r#"name = "plugin-cli"

[[units]]
id = "timer0"
kind = "fixture-plugin-timer"

[units.config]
period_ns = 1000

[[units]]
id = "dma0"
kind = "fixture-plugin-dma"

[[units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["dma0"]
targets = [
  { unit = "timer0", base = 0x1000, size = 0x100 },
  { unit = "plic0", base = 0x0c000000, size = 0x400000 },
]

[[buses]]
kind = "irq"
id = "irq-bus"
connections = [{ from = "timer0", to = "plic0", irq = 1 }]
"#;

#[test]
fn cli_lists_loads_and_validates_plugin_classes() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let library = plugin_library();
    let lib = library.to_str().unwrap();

    let listed = run_cli(&["--plugin", lib, "--list-units", "--json"]);
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    let units: Vec<Value> = serde_json::from_str(&stdout(&listed)).expect("list-units JSON");
    let timer = units
        .iter()
        .find(|unit| unit["kind"] == "fixture-plugin-timer")
        .unwrap_or_else(|| panic!("timer plugin class missing: {listed:?}"));
    assert_eq!(timer["source"], "external");
    assert_eq!(timer["category"], "io");
    assert_eq!(timer["fidelities"], serde_json::json!(["functional"]));
    assert_eq!(timer["caps"], 0x6); // ADDRESSABLE | IRQ_SOURCE
    assert_eq!(timer["profiles"][0]["name"], "timer-v1");
    assert!(timer["behavior"]["boot"].is_null());
    let dma = units
        .iter()
        .find(|unit| unit["kind"] == "fixture-plugin-dma")
        .expect("DMA plugin class");
    assert_eq!(dma["source"], "external");
    assert!(dma["roles"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("dma_initiator")));

    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, VALID_MANIFEST).expect("write manifest");
    let path = manifest.to_str().unwrap();

    let valid = run_cli(&["--plugin", lib, "validate", path]);
    assert_eq!(valid.status.code(), Some(0), "{}", stderr(&valid));
    assert!(
        stdout(&valid).contains("valid: plugin-cli"),
        "{}",
        stdout(&valid)
    );

    let bad = dir.join("bad.toml");
    std::fs::write(
        &bad,
        VALID_MANIFEST.replace("period_ns = 1000", "period_ns = 1000\nunknown_field = 1"),
    )
    .expect("write bad manifest");
    let rejected = run_cli(&[
        "--error-json",
        "--plugin",
        lib,
        "validate",
        bad.to_str().unwrap(),
    ]);
    assert_eq!(rejected.status.code(), Some(1), "{}", stderr(&rejected));
    let payload: Value = serde_json::from_str(&stderr(&rejected)).expect("error JSON");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("unknown field")));

    let inspected = run_cli(&["inspect", path, "--plugin", lib, "--print-expanded"]);
    assert_eq!(inspected.status.code(), Some(0), "{}", stderr(&inspected));
    assert!(stdout(&inspected).contains("fixture-plugin-timer"));
    assert!(stdout(&inspected).contains("fixture-plugin-dma"));

    let run = run_cli(&["--plugin", lib, "run", path, "--batch"]);
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    assert!(
        stderr(&run).contains("Platform: plugin-cli"),
        "{}",
        stderr(&run)
    );

    let missing = run_cli(&[
        "--error-json",
        "--plugin",
        dir.join("missing.so").to_str().unwrap(),
        "validate",
        path,
    ]);
    assert_eq!(missing.status.code(), Some(1));
    let payload: Value = serde_json::from_str(&stderr(&missing)).expect("error JSON");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("open plugin")));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cli_rejects_plugin_without_model_evidence() {
    let library = support::build_workspace_cdylib(
        "rhetsim-plugin-high-fidelity-fixture",
        "rhetsim_plugin_high_fidelity_fixture",
    );
    let output = run_cli(&["--plugin", library.to_str().unwrap(), "--list-units"]);
    assert_ne!(
        output.status.code(),
        Some(0),
        "analytical plugin without models must be rejected"
    );
    assert!(
        stderr(&output).contains(
            "ABI v1 supports only functional fidelity (declared 'analytical'); non-functional models require ABI v2"
        ),
        "{}",
        stderr(&output)
    );
}

#[test]
fn cli_rejects_unconnected_plugin_irq_source_at_realize() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-irq-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let library = plugin_library();
    let lib = library.to_str().unwrap();
    let manifest = dir.join("unconnected.toml");
    std::fs::write(
        &manifest,
        r#"name = "plugin-irq"

[[units]]
id = "timer0"
kind = "fixture-plugin-timer"

[units.config]
period_ns = 1000

[[units]]
id = "dma0"
kind = "fixture-plugin-dma"

[[units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["dma0"]
targets = [
  { unit = "timer0", base = 0x1000, size = 0x100 },
  { unit = "plic0", base = 0x0c000000, size = 0x400000 },
]
"#,
    )
    .expect("write manifest");
    let output = run_cli(&[
        "--plugin",
        lib,
        "run",
        manifest.to_str().unwrap(),
        "--batch",
    ]);
    assert_ne!(output.status.code(), Some(0), "{}", stdout(&output));
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("IRQ port 'irq'") || text.contains("not connected"),
        "unexpected failure: {text}"
    );
    let _ = std::fs::remove_dir_all(dir);
}
