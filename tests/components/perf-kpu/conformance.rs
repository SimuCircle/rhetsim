//! CK conformance suite for the K230 KPU model family.

use rhetsim_component_conformance::{Conformance, TestPlatform, DUT_BASE};
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::prelude::MemAccessSize;
use rhetsim_kpu_k230::{
    isa, MMIO_SIZE, REG_CTRL, REG_END_PC, REG_START_PC, REG_STATUS, STATUS_WORK_SHIFT, WORK_ERROR,
    WORK_IDLE,
};

fn kpu_class() -> rhetsim_kit::ComponentClass {
    // Force the independent model-provider crate into the test link set.
    let _ = rhetsim_kpu_k230_perf::kpu_model_provider();
    rhetsim_kit::ComponentCatalog::builtin()
        .expect("built-in catalog")
        .get("rhetsim-kpu-k230")
        .map(|class| (**class).clone())
        .expect("KPU class")
}

const PROGRAM_OFFSET: u64 = 0x100;
const PROGRAM_ADDR: u64 = 0x8000_0000 + PROGRAM_OFFSET;

fn run_program(level: FidelityLevel, platform: &TestPlatform) -> Result<(), String> {
    let mut program =
        isa::encode("ADDI", &[("rd", 1), ("rs", 0), ("imm", 42)]).ok_or("encode ADDI")?;
    program.extend(isa::encode("END", &[("rs", 0)]).ok_or("encode END")?);
    while program.len() % 4 != 0 {
        program.push(0);
    }
    let ram = platform.ram().ok_or("test RAM missing")?;
    for (index, bytes) in program.chunks(4).enumerate() {
        let word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        ram.write_u32(PROGRAM_OFFSET + (index as u64) * 4, word);
    }
    let end = PROGRAM_ADDR + program.len() as u64 - 4;
    platform
        .mmio_write(REG_START_PC, MemAccessSize::U32, PROGRAM_ADDR)
        .map_err(|error| error.to_string())?;
    platform
        .mmio_write(REG_END_PC, MemAccessSize::U32, end)
        .map_err(|error| error.to_string())?;
    platform
        .mmio_write(REG_CTRL, MemAccessSize::U64, 0x0000_0009_0000_0009)
        .map_err(|error| error.to_string())?;

    let model = kpu_class()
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
    let status = platform
        .mmio_read(REG_STATUS, MemAccessSize::U64)
        .map_err(|error| error.to_string())?;
    if (status >> STATUS_WORK_SHIFT) & 3 != WORK_IDLE {
        return Err(format!("KPU still running after the workload: {status:#x}"));
    }
    Ok(())
}

fn run_end_below_start(level: FidelityLevel, platform: &TestPlatform) -> Result<(), String> {
    platform
        .mmio_write(REG_START_PC, MemAccessSize::U32, 0x200)
        .map_err(|error| error.to_string())?;
    platform
        .mmio_write(REG_END_PC, MemAccessSize::U32, 0x100)
        .map_err(|error| error.to_string())?;
    platform
        .mmio_write(REG_CTRL, MemAccessSize::U64, 0x0000_0009_0000_0009)
        .map_err(|error| error.to_string())?;
    let status = platform
        .mmio_read(REG_STATUS, MemAccessSize::U64)
        .map_err(|error| error.to_string())?;
    if (status >> STATUS_WORK_SHIFT) & 3 != WORK_ERROR {
        return Err(format!("end < start must fail the job, status={status:#x}"));
    }
    // Acknowledge the error, disable, then run a valid job so the modeled
    // latency guarantee is exercised in the same pass.
    platform
        .mmio_write(REG_CTRL, MemAccessSize::U64, 0x0000_0004_0000_0004)
        .map_err(|error| error.to_string())?;
    platform
        .mmio_write(REG_CTRL, MemAccessSize::U64, 0x0000_0001_0000_0000)
        .map_err(|error| error.to_string())?;
    run_program(level, platform)
}

#[test]
fn kpu_conformance() {
    Conformance::new(kpu_class())
        .config(serde_json::json!({ "base": DUT_BASE, "initiator_id": 0 }))
        .case("register_roundtrip", |platform| {
            if MMIO_SIZE == 0 {
                return Err("MMIO window is empty".to_string());
            }
            platform
                .mmio_write(REG_START_PC, MemAccessSize::U32, 0x1234)
                .map_err(|error| error.to_string())?;
            let value = platform
                .mmio_read(REG_START_PC, MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if value != 0x1234 {
                return Err(format!("START_PC read back {value:#x}"));
            }
            Ok(())
        })
        .cross_model("run_program_across_models", run_program)
        .cross_model("end_below_start_across_models", run_end_below_start)
        .run_with_evidence()
        .assert_ok();
}

#[test]
fn kpu_perf_models_are_timing_only() {
    let class = kpu_class();
    let perf: Vec<_> = class
        .models
        .iter()
        .filter(|model| model.fidelity != FidelityLevel::Functional)
        .collect();
    assert!(!perf.is_empty(), "KPU must declare performance models");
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
fn kpu_rejects_canonical_event_divergence() {
    let mut class = kpu_class();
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
            run_program(level, platform)?;
            if level == FidelityLevel::Functional {
                platform
                    .mmio_read(REG_START_PC, MemAccessSize::U32)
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
fn kpu_rejects_tolerance_violation() {
    let mut class = kpu_class();
    let model = class
        .models
        .iter_mut()
        .find(|model| model.name == "performance-accurate")
        .expect("approximate KPU model");
    model.tolerances = vec![rhetsim_kit::class::ModelTolerance::new(
        "last_duration_ns",
        "functional",
        0,
        0,
    )];
    let report = Conformance::new(class)
        .config(serde_json::json!({ "base": DUT_BASE, "initiator_id": 0 }))
        .cross_model("bad_tolerance", run_program)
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
