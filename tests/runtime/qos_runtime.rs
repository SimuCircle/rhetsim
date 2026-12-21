//! Generic runtime path tests for FabricPort QoS timing integration.

use rhetsim_control::execute::build_platform;
use rhetsim_control::{RunOptions, SchedulerRuntime, SessionRuntime};
use rhetsim_core::backend::execution::{BackendKind, ExecutionBackend};
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::error::RhetResult;
use rhetsim_core::qos::QosArbitration;
use rhetsim_core::time::Timeline;
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_kit::{
    ComponentCatalog, ComponentCategory, ComponentClass, DmaDirection, DmaRequest, DmaStatus,
    ExecutionBinding, ExecutionScopeKind,
};
use rhetsim_manifest::{
    BoundaryDesc, BoundaryKind, BoundaryOwner, BoundarySideDesc, BoundarySideId, BoundarySync,
    BusDesc, DmaPortDesc, DomainDesc, ExpandedManifest, ExpandedUnit, FabricPortDesc,
    FabricQosDesc, FabricRouteDesc, ManifestDocument, MemTargetDesc, EXPANDED_SCHEMA_VERSION,
};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

fn unit(id: &str, kind: &str, config: serde_json::Value) -> ExpandedUnit {
    ExpandedUnit {
        id: id.to_string(),
        kind: kind.to_string(),
        backend: BackendKind::default(),
        timing: TimingKind::default(),
        fidelity: None,
        config,
        execution: None,
        depends_on: Vec::new(),
    }
}

fn domain(
    id: &str,
    parent: Option<&str>,
    execution: ExecutionBinding,
    units: Vec<ExpandedUnit>,
    buses: Vec<BusDesc>,
) -> DomainDesc {
    DomainDesc {
        id: id.to_string(),
        parent: parent.map(str::to_string),
        execution,
        always_on: false,
        boot: None,
        units,
        buses,
        initial_power: Default::default(),
        wake: Vec::new(),
        shared_devices: None,
        clock: None,
    }
}

fn side(domain: &str) -> BoundarySideDesc {
    BoundarySideDesc {
        domain: domain.to_string(),
        view: None,
        bus: None,
        window_base: 0,
        window_size: 0,
        irq: None,
        irq_sink: None,
    }
}

fn qos_manifest(cpu_kind: &str, root_execution: ExecutionBinding) -> ExpandedManifest {
    let root = domain(
        "root",
        None,
        root_execution,
        vec![
            unit("cpu0", cpu_kind, serde_json::json!({})),
            unit(
                "dram0",
                "rhetsim-mem-dram",
                serde_json::json!({"base": 0x8000_0000u64, "size": 4096}),
            ),
        ],
        vec![BusDesc::Mem {
            id: "sys".to_string(),
            overlap: false,
            initiators: vec!["cpu0".to_string()],
            targets: vec![MemTargetDesc {
                unit: "dram0".to_string(),
                base: 0x8000_0000,
                size: None,
                visible_to: None,
            }],
        }],
    );
    let dev0 = domain(
        "dev0",
        Some("root"),
        ExecutionBinding::Passive,
        Vec::new(),
        Vec::new(),
    );
    let fabric = BoundaryDesc {
        id: "noc0".to_string(),
        kind: BoundaryKind::FabricPort,
        owner: BoundaryOwner::Platform,
        sync: BoundarySync::default(),
        declarative: false,
        sides: vec![side("root"), side("dev0")],
        dma_ports: vec![DmaPortDesc {
            id: "dev0.dma0".to_string(),
            requester_side: BoundarySideId::B,
            target_side: BoundarySideId::A,
            stream_id: 11,
            target_bus: Some("sys".to_string()),
            translation: None,
            identity: true,
            priority: Some(3),
        }],
        fabric: Some(FabricPortDesc {
            routes: vec![FabricRouteDesc {
                side: BoundarySideId::A,
                base: 0x8000_0000,
                size: 0x1000,
                target_base: 0x8000_0000,
            }],
            qos: Some(FabricQosDesc {
                bandwidth_gbps: Some(10),
                latency_ns: Some(0),
                class: Some("best-effort".to_string()),
                queue_depth: Some(4),
                arbitration: Some(QosArbitration::StrictPriority),
            }),
        }),
        ..BoundaryDesc::default()
    };
    ExpandedManifest {
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "qos-runtime".to_string(),
        boot: Default::default(),
        domains: vec![root, dev0],
        boundaries: vec![fabric],
        power_grants: Vec::new(),
        profile: None,
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
    }
}

fn catalog(cpu_class: rhetsim_kit::ComponentClass) -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    catalog.insert(cpu_class).expect("insert cpu");
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("dram class"))
        .expect("insert dram");
    catalog
}

fn run_dma_and_step(
    manifest: ExpandedManifest,
    catalog: ComponentCatalog,
) -> (
    rhetsim_core::time::TimelineHandle,
    Arc<rhetsim_core::qos::TimedQosAdapter>,
) {
    let timeline = Timeline::handle(0);
    let document = ManifestDocument::Expanded(manifest);
    let built = build_platform(
        &document,
        Path::new("."),
        CheckerMode::Off,
        Some(Arc::clone(&timeline)),
        catalog,
        None,
        None,
    )
    .expect("build platform");
    let port = built
        .platform
        .dma_ports
        .get("dev0.dma0")
        .expect("fabric dma port")
        .clone();
    let adapter = built
        .platform
        .boundary("noc0")
        .expect("noc0 boundary")
        .timed_qos()
        .expect("timed adapter")
        .clone();
    let request = DmaRequest::new(0x8000_0000, 100, DmaDirection::Write);
    let completion = port.write(&request, &[0u8; 100]);
    assert_eq!(completion.status, DmaStatus::Ok);
    assert_eq!(adapter.pending_len(), 1);
    let options = RunOptions {
        run_time_ns: 1000,
        quantum_ns: 100,
        steps: None,
        free_running_max_steps: None,
        max_reboots: 0,
        checker_mode: CheckerMode::Off,
        timeline: Some(Arc::clone(&timeline)),
    };
    let mut runtime = SchedulerRuntime::new(built, &options, 0);
    runtime.start().expect("start runtime");
    runtime.step(1000).expect("step runtime");
    (timeline, adapter)
}

fn assert_qos_completion(timeline: &rhetsim_core::time::TimelineHandle) {
    let events = timeline.lock().expect("timeline lock");
    let completion = events
        .events()
        .iter()
        .find(|event| event.kind == "qos.completion")
        .unwrap_or_else(|| panic!("no qos.completion event: {:?}", events.events()));
    assert!(completion.observed);
    assert_eq!(completion.time_ns, 10);
    assert!(
        completion.detail.contains("ready=10"),
        "{}",
        completion.detail
    );
    assert!(
        completion.detail.contains("class=best-effort"),
        "{}",
        completion.detail
    );
}

#[test]
fn generic_deterministic_scheduler_advances_boundary_qos_and_drains_timeline() {
    let manifest = qos_manifest("rhetsim-cpu-mock", ExecutionBinding::Inherit);
    let catalog = catalog(rhetsim_cpu_mock::mock_cpu_class().expect("mock cpu class"));
    let (timeline, adapter) = run_dma_and_step(manifest, catalog);
    assert_qos_completion(&timeline);
    assert_eq!(adapter.pending_len(), 0);
}

#[test]
fn generic_free_running_scope_advances_boundary_qos_and_drains_timeline() {
    let manifest = qos_manifest(
        rhetsim_cpu_mock::MTTCG_KIND,
        ExecutionBinding::Local(ExecutionScopeKind::FreeRunning),
    );
    let catalog = catalog(rhetsim_cpu_mock::mock_mttcg_cpu_class().expect("mttcg cpu class"));
    let (timeline, adapter) = run_dma_and_step(manifest, catalog);
    assert_qos_completion(&timeline);
    assert_eq!(adapter.pending_len(), 0);
}

struct MixedCountingUnit {
    id: UnitId,
    cycles: Arc<AtomicU64>,
}

impl Unit for MixedCountingUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-mixed-counting"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    MixedCountingUnit {
        execution_backend: |this| {
            Some(this)
        },
    }
}

impl ExecutionBackend for MixedCountingUnit {
    fn exec(&mut self, budget: u64) -> RhetResult<u64> {
        self.cycles.fetch_add(budget, Ordering::AcqRel);
        Ok(budget)
    }

    fn reset(&mut self) -> RhetResult<()> {
        Ok(())
    }

    fn save_state(&self) -> RhetResult<Vec<u8>> {
        Ok(Vec::new())
    }

    fn load_state(&mut self, _data: &[u8]) -> RhetResult<()> {
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "test-mixed-counting"
    }
}

fn mixed_counting_class(cycles: Arc<AtomicU64>) -> ComponentClass {
    ComponentClass::builder("test-mixed-counting", ComponentCategory::Misc)
        .explicit_caps(UnitCaps::EXECUTABLE)
        .unit_factory(move |ctx| {
            Ok(Box::new(MixedCountingUnit {
                id: ctx.id.clone(),
                cycles: Arc::clone(&cycles),
            }))
        })
        .build()
        .expect("mixed counting class")
}

fn mixed_manifest() -> ExpandedManifest {
    let root = domain(
        "root",
        None,
        ExecutionBinding::Local(ExecutionScopeKind::FreeRunning),
        vec![unit(
            "cpu0",
            rhetsim_cpu_mock::MTTCG_KIND,
            serde_json::json!({}),
        )],
        Vec::new(),
    );
    let det = domain(
        "det",
        Some("root"),
        ExecutionBinding::Local(ExecutionScopeKind::Deterministic),
        vec![unit("det0", "test-mixed-counting", serde_json::json!({}))],
        Vec::new(),
    );
    ExpandedManifest {
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "mixed-scopes".to_string(),
        boot: Default::default(),
        domains: vec![root, det],
        boundaries: Vec::new(),
        power_grants: Vec::new(),
        profile: None,
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
    }
}

fn mixed_catalog(cycles: Arc<AtomicU64>) -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_cpu_mock::mock_mttcg_cpu_class().expect("mttcg cpu class"))
        .expect("insert mttcg cpu");
    catalog
        .insert(mixed_counting_class(cycles))
        .expect("insert counting unit");
    catalog
}

#[test]
fn runtime_step_drains_deterministic_unit_after_free_running_completes() {
    let cycles = Arc::new(AtomicU64::new(0));
    let built = build_platform(
        &ManifestDocument::Expanded(mixed_manifest()),
        Path::new("."),
        CheckerMode::Off,
        None,
        mixed_catalog(Arc::clone(&cycles)),
        None,
        None,
    )
    .expect("build mixed platform");
    assert_eq!(built.free_running.len(), 1);
    let options = RunOptions {
        run_time_ns: 1000,
        quantum_ns: 100,
        steps: None,
        free_running_max_steps: None,
        max_reboots: 0,
        checker_mode: CheckerMode::Off,
        timeline: None,
    };
    let mut runtime = SchedulerRuntime::new(built, &options, 0);
    runtime.start().expect("start runtime");
    runtime.step(100).expect("mixed step");
    assert_eq!(cycles.load(Ordering::Acquire), 100);
    runtime.step(100).expect("deterministic-only step");
    assert_eq!(
        cycles.load(Ordering::Acquire),
        200,
        "step must keep advancing deterministic units after free-running completes"
    );
}

#[test]
fn execute_loop_drains_deterministic_scope_until_time_budget() {
    let cycles = Arc::new(AtomicU64::new(0));
    let shared = Arc::clone(&cycles);
    let options = RunOptions {
        run_time_ns: 1000,
        quantum_ns: 100,
        steps: None,
        free_running_max_steps: None,
        max_reboots: 0,
        checker_mode: CheckerMode::Off,
        timeline: None,
    };
    let report = rhetsim_control::execute::execute(
        &options,
        |checker_mode, timeline| {
            build_platform(
                &ManifestDocument::Expanded(mixed_manifest()),
                Path::new("."),
                checker_mode,
                timeline,
                mixed_catalog(Arc::clone(&shared)),
                None,
                None,
            )
        },
        &mut |_| {},
    )
    .expect("execute mixed platform");
    assert!(
        cycles.load(Ordering::Acquire) > 100,
        "execute must keep running deterministic units after free-running completes: {}",
        cycles.load(Ordering::Acquire)
    );
    assert_eq!(report.simulated_ns, 1000);
}
