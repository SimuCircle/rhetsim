//! CK conformance suite for the K230 AI2D model family.

use rhetsim_component_conformance::{Conformance, TestPlatform, DUT_BASE};
use rhetsim_k230_ai2d::REG_CALC_ENABLE_WORD;
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::prelude::MemAccessSize;

fn ai2d_class() -> rhetsim_kit::ComponentClass {
    // Force the independent model-provider crate into the test link set.
    let _ = rhetsim_ai2d_k230_perf::ai2d_model_provider();
    rhetsim_kit::ComponentCatalog::builtin()
        .expect("built-in catalog")
        .get("rhetsim-k230-ai2d")
        .map(|class| (**class).clone())
        .expect("AI2D class")
}

fn valid_words() -> [u32; 36] {
    let mut w = [0u32; 36];
    w[0] = 0x1000;
    w[1] = 0x1010;
    w[2] = 0x1020;
    w[3] = 0x1030;
    w[4] = 0x2000;
    w[5] = 0x2004;
    w[6] = 0x2008;
    w[7] = 0x200c;
    w[8] = 4 | (4 << 16);
    w[10] = 2 | (2 << 16);
    w[12] = 2048.0f32.to_bits();
    w[15] = 2048.0f32.to_bits();
    w[18] = 2 | (2 << 3) | (1 << 8) | (3 << 24) | (3 << 28);
    w[31] = 2 | (2 << 16);
    w[34] = 0;
    w[35] = 0x8000_0000;
    w
}

fn write_words(platform: &TestPlatform, words: &[u32; 36]) -> Result<(), String> {
    for (index, word) in words.iter().enumerate() {
        platform
            .mmio_write(index as u64 * 4, MemAccessSize::U32, u64::from(*word))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn settle(level: FidelityLevel, platform: &TestPlatform) -> Result<(), String> {
    let model = ai2d_class()
        .model_for(level)
        .cloned()
        .ok_or_else(|| format!("no model for {}", level.name()))?;
    if model.guarantees.deferred_completion {
        while platform
            .advance_to_next_event()
            .map_err(|error| error.to_string())?
            .is_some()
        {}
    }
    Ok(())
}

fn check_intr(platform: &TestPlatform, expected: u64) -> Result<(), String> {
    let intr = platform
        .mmio_read(0x90, MemAccessSize::U16)
        .map_err(|error| error.to_string())?;
    if intr != expected {
        return Err(format!(
            "AI2D reported interrupt status {intr}, expected {expected}"
        ));
    }
    Ok(())
}

fn run_tile(level: FidelityLevel, platform: &TestPlatform) -> Result<(), String> {
    write_words(platform, &valid_words())?;
    settle(level, platform)?;
    check_intr(platform, 0)
}

fn run_masked_batch(level: FidelityLevel, platform: &TestPlatform) -> Result<(), String> {
    let mut masked = valid_words();
    masked[31] |= 1 << 30;
    write_words(platform, &masked)?;
    settle(level, platform)?;
    check_intr(platform, 0)?;
    write_words(platform, &valid_words())?;
    settle(level, platform)?;
    check_intr(platform, 0)
}

fn run_invalid_window(level: FidelityLevel, platform: &TestPlatform) -> Result<(), String> {
    platform
        .mmio_write(0x8c, MemAccessSize::U32, 0x8000_0000)
        .map_err(|error| error.to_string())?;
    settle(level, platform)?;
    check_intr(platform, 2)?;
    platform
        .mmio_write(0xa0, MemAccessSize::U32, 1)
        .map_err(|error| error.to_string())?;
    write_words(platform, &valid_words())?;
    settle(level, platform)?;
    check_intr(platform, 0)
}

#[test]
fn ai2d_conformance() {
    Conformance::new(ai2d_class())
        .config(serde_json::json!({ "base": DUT_BASE, "initiator_id": 0 }))
        .case("register_window", |platform| {
            platform
                .mmio_write(0x00, MemAccessSize::U32, 0x1234_5678)
                .map_err(|error| error.to_string())?;
            let value = platform
                .mmio_read(0x00, MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if value != 0x1234_5678 {
                return Err(format!("window read back {value:#x}"));
            }
            if REG_CALC_ENABLE_WORD != 0x8C {
                return Err("unexpected trigger offset".to_string());
            }
            Ok(())
        })
        .cross_model("run_tile_across_models", run_tile)
        .cross_model("masked_batch_across_models", run_masked_batch)
        .cross_model("invalid_window_across_models", run_invalid_window)
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn ai2d_perf_models_are_timing_only() {
    let class = ai2d_class();
    let perf: Vec<_> = class
        .models
        .iter()
        .filter(|model| model.fidelity != FidelityLevel::Functional)
        .collect();
    assert!(!perf.is_empty(), "AI2D must declare performance models");
    for model in perf {
        assert!(
            !model.guarantees.io_contract,
            "{} must not claim the data-plane IO contract",
            model.name
        );
        assert!(model.guarantees.latency_modeled, "{}", model.name);
        assert!(model.guarantees.deferred_completion, "{}", model.name);
    }
}

#[test]
fn ai2d_rejects_canonical_event_divergence() {
    let mut class = ai2d_class();
    class
        .models
        .iter_mut()
        .find(|model| model.name == "performance")
        .expect("performance model")
        .guarantees
        .io_contract = true;
    let report = Conformance::new(class)
        .config(serde_json::json!({ "base": DUT_BASE, "initiator_id": 0 }))
        .cross_model("bad_events", |level, platform| {
            run_tile(level, platform)?;
            if level == FidelityLevel::Functional {
                platform
                    .mmio_read(0x00, MemAccessSize::U32)
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        })
        .run_with_evidence();
    let case = report
        .cases
        .iter()
        .find(|case| case.name == "bad_events")
        .expect("cross-model case");
    assert!(!case.ok);
    assert!(
        case.detail.contains("cross_model_canonical_event"),
        "{}",
        case.detail
    );
}

#[test]
fn ai2d_rejects_tolerance_violation() {
    let mut class = ai2d_class();
    let model = class
        .models
        .iter_mut()
        .find(|model| model.name == "performance-accurate")
        .expect("approximate AI2D model");
    model.tolerances = vec![rhetsim_kit::class::ModelTolerance::new(
        "last_duration_ns",
        "functional",
        0,
        0,
    )];
    let report = Conformance::new(class)
        .config(serde_json::json!({ "base": DUT_BASE, "initiator_id": 0 }))
        .cross_model("bad_tolerance", run_tile)
        .run_with_evidence();
    let case = report
        .cases
        .iter()
        .find(|case| case.name == "bad_tolerance")
        .expect("cross-model case");
    assert!(!case.ok);
    assert!(
        case.detail.contains("cross_model_tolerance"),
        "{}",
        case.detail
    );
}
