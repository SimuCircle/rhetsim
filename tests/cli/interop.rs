//! A7.3b — CLI validate/inspect for external-domain and CXL/Chiplet manifests.

#[path = "../support/mod.rs"]
mod support;
use serde_json::Value;
use std::path::PathBuf;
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

fn reference(name: &str) -> PathBuf {
    support::repo_root()
        .join("tests/fixtures/manifests")
        .join(name)
        .join("manifest.toml")
}

#[test]
fn references_validate_and_list_interop_boundaries() {
    let dc3 = reference("dc3-cxl");
    let path = dc3.to_str().unwrap();
    let valid = run_cli(&["validate", path]);
    assert_eq!(valid.status.code(), Some(0), "{}", stderr(&valid));
    let text = stdout(&valid);
    assert!(text.contains("valid: dc3-cxl"), "{text}");
    assert!(text.contains("declaration only in A7.3b"), "{text}");

    let listed = run_cli(&["inspect", path, "--list-boundaries"]);
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    let text = stdout(&listed);
    for needle in [
        "kind=cxl",
        "details=cxl(protocols=io+mem+cache,hdm=1)",
        "coherency",
        "kind=external_domain",
        "details=external(adapter=qemu,endpoint=unix,command_args=0,protocol=1,windows=1,irqs=0)",
        "kind=cxl",
    ] {
        assert!(text.contains(needle), "missing {needle:?}:\n{text}");
    }

    let inspected = run_cli(&["inspect", path, "--json"]);
    assert_eq!(inspected.status.code(), Some(0), "{}", stderr(&inspected));
    let payload: Value = serde_json::from_str(&stdout(&inspected)).expect("inspect JSON");
    let kinds: Vec<&str> = payload["boundaries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|boundary| boundary["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["cxl", "cxl", "external_domain"]);
    let ext = payload["boundaries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|boundary| boundary["id"] == "ext0")
        .expect("ext0 boundary");
    assert_eq!(ext["external"]["adapter"], "qemu");
    assert_eq!(ext["external"]["endpoint_scheme"], "unix");
    assert_eq!(ext["external"]["protocol_version"], 1);
    assert_eq!(ext["external"]["timeout_ms"], 5000);
    assert_eq!(ext["external"]["windows"].as_array().unwrap().len(), 1);
    assert_eq!(ext["external"]["irqs"].as_array().unwrap().len(), 0);

    let chiplet = reference("chiplet-d2d");
    let path = chiplet.to_str().unwrap();
    let valid = run_cli(&["validate", path]);
    assert_eq!(valid.status.code(), Some(0), "{}", stderr(&valid));
    assert!(
        stdout(&valid).contains("valid: chiplet-d2d"),
        "{}",
        stdout(&valid)
    );
    let listed = run_cli(&["inspect", path, "--list-boundaries"]);
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    let text = stdout(&listed);
    for needle in [
        "kind=chiplet",
        "details=chiplet(protocol=ucie,links=1)",
        "fabric_window",
        "coherency",
        "qos",
    ] {
        assert!(text.contains(needle), "missing {needle:?}:\n{text}");
    }

    let em2 = reference("em2-mcu-soc");
    let path = em2.to_str().unwrap();
    let valid = run_cli(&["validate", path]);
    assert_eq!(valid.status.code(), Some(0), "{}", stderr(&valid));
    assert!(
        stdout(&valid).contains("valid: em2-mcu-soc"),
        "{}",
        stdout(&valid)
    );
    let listed = run_cli(&["inspect", path, "--list-boundaries"]);
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    let text = stdout(&listed);
    for needle in [
        "kind=channel",
        "kind=fabric_port",
        "kind=translation_domain",
    ] {
        assert!(text.contains(needle), "missing {needle:?}:\n{text}");
    }
}

#[test]
fn invalid_interop_manifest_is_rejected() {
    let dir = std::env::temp_dir().join(format!("rhetsim-interop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let bad = dir.join("bad.toml");
    std::fs::write(
        &bad,
        r#"schema_version = 2
name = "bad-interop"
[[domains]]
id = "root"
[[domains]]
id = "peer"
parent = "root"
execution = "passive"
[[boundaries]]
id = "ext0"
kind = "external_domain"
owner = "platform"
[[boundaries.sides]]
domain = "root"
window_base = 0
window_size = 0
[[boundaries.sides]]
domain = "peer"
window_base = 0
window_size = 0
[boundaries.external]
adapter = "qemu"
"#,
    )
    .expect("write bad manifest");
    let output = run_cli(&["validate", bad.to_str().unwrap()]);
    assert_ne!(output.status.code(), Some(0));
    assert!(
        stderr(&output).contains("requires an endpoint"),
        "{}",
        stderr(&output)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
