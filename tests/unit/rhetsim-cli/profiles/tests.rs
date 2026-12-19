use rhetsim_cli::cli::args::ParsedArgs;
use rhetsim_cli::profiles::*;
use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::{FidelityLevel, TimingKind};
use rhetsim_core::unit::Unit;
use rhetsim_core::unit::UnitId;
use rhetsim_kit::{Clock, ComponentBuildCtx, ComponentFactory, DomainPath};
use rhetsim_manifest::ProfileDesc;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

fn build_unit(kind: &str, fidelity: FidelityLevel) -> Arc<Mutex<Box<dyn Unit>>> {
    let catalog = rhetsim_cli::composition::catalog::catalog().expect("catalog");
    let class = catalog.get(kind).expect("component class");
    let ComponentFactory::Unit(factory) = class.factory_for(fidelity) else {
        panic!("{kind} is not a unit component");
    };
    let unit_id = UnitId::new("unit0");
    let domain = DomainPath::root();
    let config = json!({});
    let ctx = ComponentBuildCtx {
        id: &unit_id,
        domain: &domain,
        kind,
        config: &config,
        backend: BackendKind::Functional,
        timing: TimingKind::Untimed,
        fidelity,
        manifest_dir: Path::new("."),
        boot: None,
        mem_bus: None,
        world: Default::default(),
        function_reset: None,
        clock: Some(Clock::manual()),
        timeline: None,
        trace_sink: None,
        services: Default::default(),
    };
    let unit = factory(&ctx).expect("build component");
    Arc::new(Mutex::new(unit))
}

#[test]
fn profile_hooks_summarize_and_write_component_reports() {
    let kpu = ProfileDevice::from_unit(
        build_unit("rhetsim-accel-kpu", FidelityLevel::Functional),
        &json!({}),
    )
    .expect("functional KPU hook");
    assert_eq!(kpu.key(), "kpu");
    assert_eq!(kpu.label(), "KPU");
    assert_eq!(kpu.model(), "functional");
    assert_eq!(
        kpu.summary(),
        "model=functional jobs=0 failed_jobs=0 kpu_steps=0 last_duration_ns=0"
    );
    assert!(!kpu.supports_report());

    let ai2d = ProfileDevice::from_unit(
        build_unit("rhetsim-accel-ai2d", FidelityLevel::Functional),
        &json!({}),
    )
    .expect("functional AI2D hook");
    assert_eq!(ai2d.key(), "ai2d");
    assert_eq!(ai2d.label(), "AI2D");
    assert_eq!(
        ai2d.summary(),
        "model=functional jobs=0 failed_jobs=0 output_pixels=0 pad_pixels=0 taps=0 \
         src_bytes=0 dst_bytes=0 dma_reads=0 dma_writes=0 last_duration_ns=0"
    );
    assert!(!ai2d.supports_report());

    let perf_kpu = ProfileDevice::from_unit(
        build_unit("rhetsim-accel-kpu", FidelityLevel::Loose),
        &json!({}),
    )
    .expect("performance KPU hook");
    assert_eq!(perf_kpu.model(), "performance");
    assert_eq!(
        perf_kpu.summary(),
        "model=performance jobs=0 failed_jobs=0 kpu_steps=0 last_duration_ns=0"
    );
    assert!(perf_kpu.supports_report());

    let perf_ai2d = ProfileDevice::from_unit(
        build_unit("rhetsim-accel-ai2d", FidelityLevel::Loose),
        &json!({}),
    )
    .expect("performance AI2D hook");
    assert_eq!(perf_ai2d.model(), "performance");
    assert_eq!(
        perf_ai2d.summary(),
        "model=performance jobs=0 failed_jobs=0 output_pixels=0 pad_pixels=0 taps=0 \
         src_bytes=0 dst_bytes=0 dma_reads=0 dma_writes=0 last_duration_ns=0"
    );
    assert!(perf_ai2d.supports_report());

    let dir = std::env::temp_dir().join(format!("rhetsim-profile-hooks-{}", std::process::id()));
    let kpu_dir = dir.join("kpu");
    let ai2d_dir = dir.join("ai2d");
    let pipeline_dir = dir.join("pipeline");
    let mut labeled = profile();
    labeled
        .perf
        .labels
        .insert("kpu".to_string(), "k230".to_string());
    labeled
        .perf
        .labels
        .insert("ai2d".to_string(), "k230-ai2d".to_string());
    labeled
        .perf
        .labels
        .insert("pipeline".to_string(), "k230-pipeline".to_string());
    let mut hooks = ConfiguredHooks::new(
        Some(&labeled),
        &args(&[
            "--kpu-perf-report",
            kpu_dir.to_str().expect("path"),
            "--ai2d-perf-report",
            ai2d_dir.to_str().expect("path"),
            "--pipeline-perf-report",
            pipeline_dir.to_str().expect("path"),
        ]),
    )
    .expect("hooks");
    hooks.finish(&Finish {
        devices: &[perf_kpu, perf_ai2d],
        media: None,
    });
    for path in [
        kpu_dir.join("k230-perf.json"),
        kpu_dir.join("k230-perf.md"),
        ai2d_dir.join("k230-ai2d-perf.json"),
        ai2d_dir.join("k230-ai2d-perf.md"),
        pipeline_dir.join("k230-pipeline-perf.json"),
        pipeline_dir.join("k230-pipeline-perf.md"),
    ] {
        assert!(path.is_file(), "missing report {}", path.display());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn args(extra: &[&str]) -> ParsedArgs {
    let mut argv = vec!["rhetsim-test".to_string()];
    argv.extend(extra.iter().map(|value| value.to_string()));
    ParsedArgs::parse_for(rhetsim_cli::cli::Binary::Test, &argv).expect("parse test args")
}

fn profile() -> ProfileDesc {
    ProfileDesc {
        name: "workload".to_string(),
        ..ProfileDesc::default()
    }
}

#[test]
fn ai_stop_requires_an_aux_console() {
    let result = ConfiguredHooks::new(Some(&profile()), &args(&["--ai-stop-at-done"]));
    let Err(error) = result else {
        panic!("ai stop without aux log accepted");
    };
    assert!(error.contains("requires --aux-uart-log"), "{error}");
}

#[test]
fn pipeline_frames_must_be_positive() {
    let result = ConfiguredHooks::new(Some(&profile()), &args(&["--pipeline-frames", "0"]));
    let Err(error) = result else {
        panic!("zero pipeline frames accepted");
    };
    assert!(error.contains("must be positive"), "{error}");
}

#[test]
fn frame_limit_and_labels_come_from_args_or_profile() {
    let hooks =
        ConfiguredHooks::new(Some(&profile()), &args(&["--media-frames", "3"])).expect("hooks");
    assert_eq!(hooks.frame_limit(), Some(3));
    assert_eq!(hooks.report_label("kpu", &[]), "workload-kpu");
    assert_eq!(hooks.report_label("pipeline", &[]), "workload-pipeline");

    let mut labeled = profile();
    labeled
        .perf
        .labels
        .insert("kpu".to_string(), "k230".to_string());
    let hooks = ConfiguredHooks::new(Some(&labeled), &args(&[])).expect("hooks");
    assert_eq!(hooks.report_label("kpu", &[]), "k230");
}

#[test]
fn legacy_flags_canonicalize_to_generic_options() {
    let hooks = ConfiguredHooks::new(
        Some(&profile()),
        &args(&["--k230-media-frames", "2", "--k230-perf-label", "legacy"]),
    )
    .expect("hooks");
    assert_eq!(hooks.frame_limit(), Some(2));
    assert_eq!(
        hooks.perf.labels.get("kpu").map(String::as_str),
        Some("legacy")
    );
}
