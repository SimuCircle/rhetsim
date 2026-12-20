//! Unit catalog, profile and model report tests.

use crate::helpers::*;

#[test]
fn list_units_json_reports_descriptors_and_schema() {
    let output = run(&["--list-units", "--json", "--schema"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let text = String::from_utf8_lossy(&output.stdout);
    let descriptors: serde_json::Value = serde_json::from_str(&text).expect("json descriptors");
    let descriptors = descriptors.as_array().expect("descriptor array");
    let uart = descriptors
        .iter()
        .find(|descriptor| descriptor["kind"] == "rhetsim-io-uart")
        .expect("UART descriptor");
    assert_eq!(uart["source"], "builtin");
    assert_eq!(uart["category"], "io");
    assert!(uart["schema"]["properties"]["reg_shift"].is_object());
    let plic = descriptors
        .iter()
        .find(|descriptor| descriptor["kind"] == "rhetsim-intc-plic")
        .expect("PLIC descriptor");
    assert_eq!(plic["source"], "builtin");
    assert!(plic["registers"]["arrays"].is_array());
    assert!(descriptors.iter().any(|descriptor| {
        descriptor["kind"] == "rhetsim-intc-clint" && descriptor["source"] == "builtin"
    }));
    let kpu = descriptors
        .iter()
        .find(|descriptor| descriptor["kind"] == "rhetsim-accel-kpu")
        .expect("KPU descriptor");
    let models = kpu["models"].as_array().expect("KPU models");
    assert_eq!(models.len(), 4);
    let loose = models
        .iter()
        .find(|model| model["fidelity"] == "loose")
        .expect("loose KPU model");
    assert_eq!(loose["guarantees"]["deferred_completion"], true);
    assert_eq!(loose["evidence"]["kind"], "analytical");
    assert_eq!(loose["evidence"]["confidence"], "low");
    assert!(loose["evidence"]["method"]
        .as_str()
        .expect("KPU evidence method")
        .contains("not calibrated"));
    assert_eq!(
        loose["evidence"]["reference"],
        "components/accel/rhetsim-perf-kpu/src/timing.rs (KpuTiming)"
    );
    assert_eq!(loose["tolerances"][0]["metric"], "last_duration_ns");
    assert_eq!(
        loose["tolerances"][0]["reference"],
        "performance-analytical"
    );
    assert_eq!(loose["tolerances"][0]["relative_pct"], 0);
    assert!(loose["metrics"]
        .as_array()
        .expect("KPU metrics")
        .iter()
        .any(|metric| metric["name"] == "kpu_steps" && metric["invariant"] == true));

    let riscv = descriptors
        .iter()
        .find(|descriptor| descriptor["kind"] == "rhetsim-cpu-riscv")
        .expect("RISC-V CPU descriptor");
    let profiles = riscv["profiles"].as_array().expect("RISC-V profiles");
    assert_eq!(profiles.len(), 6);
    assert_eq!(profiles[0]["name"], "rhetsim-rv64imac");
    assert_eq!(profiles[0]["aliases"], serde_json::json!(["rv64imac"]));
    assert!(profiles.iter().all(|profile| profile["name"] != "rv64ima"));
    let arm = descriptors
        .iter()
        .find(|descriptor| descriptor["kind"] == "rhetsim-cpu-arm")
        .expect("ARM CPU descriptor");
    let arm_profiles = arm["profiles"].as_array().expect("ARM profiles");
    assert_eq!(arm_profiles.len(), 4);
    assert_eq!(arm_profiles[0]["name"], "rhetsim-aarch64");
    assert_eq!(
        arm_profiles[0]["aliases"],
        serde_json::json!(["aarch64", "armv8-a"])
    );
    assert!(arm_profiles
        .iter()
        .any(|profile| profile["name"] == "cortex-a72"));
    assert_eq!(uart["profiles"], serde_json::json!([]));
}

#[test]
fn list_units_human_output_shows_profiles() {
    let output = run(&["--list-units"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let text = String::from_utf8_lossy(&output.stdout);
    let riscv = text
        .lines()
        .find(|line| line.contains("rhetsim-cpu-riscv"))
        .expect("RISC-V line");
    assert!(riscv.contains("profiles=["), "{riscv}");
    assert!(riscv.contains("thead-c908-full"), "{riscv}");
    assert!(riscv.contains("rhetsim-rv64-advanced"), "{riscv}");
    assert!(
        !riscv
            .split("profiles=[")
            .nth(1)
            .expect("profiles list")
            .split(']')
            .next()
            .expect("profiles close")
            .split(',')
            .any(|name| name == "rv64ima"),
        "{riscv}"
    );
    let arm = text
        .lines()
        .find(|line| line.contains("rhetsim-cpu-arm"))
        .expect("ARM line");
    assert!(arm.contains("profiles=["), "{arm}");
    assert!(arm.contains("rhetsim-aarch64"), "{arm}");
    assert!(arm.contains("cortex-a72"), "{arm}");
}

#[test]
fn legacy_kpu_model_key_is_not_normalized() {
    // The deprecated `config.model` selector was removed: manifests must
    // declare fidelity explicitly. The unit keeps its default fidelity and
    // no deprecation warning is produced.
    let path = fixture(
        "legacy-kpu-model",
        r#"
name = "legacy-kpu"
[[units]]
id = "kpu0"
kind = "rhetsim-accel-kpu"
[units.config]
model = "performance"
"#,
    );
    let output = run(&[path.to_str().expect("path"), "--print-expanded"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("fidelity = \"balanced\""),
        "the legacy model key must not derive fidelity:\n{stdout}"
    );
    assert!(
        !stderr.contains("deprecated"),
        "the legacy selector path is removed, got:\n{stderr}"
    );
}

#[test]
fn fidelity_for_overrides_a_unit_kind() {
    let path = fixture(
        "fidelity-for",
        r#"
name = "fidelity-for"
[[units]]
id = "kpu0"
kind = "rhetsim-accel-kpu"
fidelity = "functional"
[[units]]
id = "ai2d0"
kind = "rhetsim-accel-ai2d"
fidelity = "functional"
"#,
    );
    let output = run(&[
        path.to_str().expect("path"),
        "--print-expanded",
        "--fidelity-for",
        "rhetsim-accel-kpu=approximate",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("fidelity = \"approximate\""),
        "KPU should take the per-kind override:\n{stdout}"
    );
    assert!(
        stdout.contains("fidelity = \"functional\""),
        "AI2D should keep its manifest fidelity:\n{stdout}"
    );
}

#[test]
fn print_models_reports_families_guarantees_and_metrics() {
    let output = run(&["--print-models", "--json"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let text = String::from_utf8_lossy(&output.stdout);
    let families: serde_json::Value = serde_json::from_str(&text).expect("json families");
    let families = families.as_array().expect("family array");
    let ai2d = families
        .iter()
        .find(|family| family["kind"] == "rhetsim-accel-ai2d")
        .expect("AI2D family");
    let models = ai2d["models"].as_array().expect("AI2D models");
    assert_eq!(models.len(), 4);
    let functional = models
        .iter()
        .find(|model| model["fidelity"] == "functional")
        .expect("functional AI2D model");
    assert_eq!(functional["guarantees"]["latency_modeled"], false);
    assert_eq!(functional["evidence"]["kind"], "unverified");
    let accurate = models
        .iter()
        .find(|model| model["fidelity"] == "approximate")
        .expect("accurate AI2D model");
    assert_eq!(accurate["guarantees"]["deferred_completion"], true);
    assert_eq!(accurate["evidence"]["kind"], "analytical");
    assert_eq!(accurate["evidence"]["confidence"], "low");
    assert_eq!(
        accurate["evidence"]["reference"],
        "components/accel/rhetsim-perf-ai2d/src/timing.rs (Ai2dTiming)"
    );
    assert_eq!(accurate["tolerances"][0]["metric"], "last_duration_ns");
    assert_eq!(accurate["tolerances"][0]["reference"], "performance");
    assert_eq!(accurate["tolerances"][0]["relative_pct"], 100);
    assert!(accurate["metrics"]
        .as_array()
        .expect("AI2D metrics")
        .iter()
        .any(|metric| metric["name"] == "output_pixels" && metric["invariant"] == true));

    let human = run(&["--print-models"]);
    let stderr = String::from_utf8_lossy(&human.stderr);
    assert!(human.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(
        stdout.contains("evidence=analytical/low"),
        "human model listing should surface evidence:
{stdout}"
    );
}
