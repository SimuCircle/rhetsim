use rhetsim_control::execute::*;
use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::error::RhetResult;
use rhetsim_kit::{
    Boundary, BoundaryCapabilities, BoundaryId, BoundaryKind, BoundarySide, BoundarySideId,
    BoundaryState, ComponentCatalog, DomainPath, ExecutionBinding, ExecutionScopeKind,
};
use rhetsim_manifest::{
    BusDesc, DomainDesc, ExpandedManifest, ExpandedUnit, ManifestDocument, MemTargetDesc,
    EXPANDED_SCHEMA_VERSION,
};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[test]
fn replayable_requires_deterministic_scopes_and_no_host_paths() {
    let det = [ExecutionScopeKind::Deterministic];
    assert!(replayable_from_parts(
        det.into_iter(),
        false,
        false,
        false,
        std::iter::empty()
    ));
    assert!(!replayable_from_parts(
        det.into_iter(),
        true,
        false,
        false,
        std::iter::empty()
    ));
    assert!(!replayable_from_parts(
        det.into_iter(),
        false,
        true,
        false,
        std::iter::empty()
    ));
    assert!(!replayable_from_parts(
        det.into_iter(),
        false,
        false,
        true,
        std::iter::empty()
    ));

    let free = [
        ExecutionScopeKind::Deterministic,
        ExecutionScopeKind::FreeRunning,
    ];
    assert!(!replayable_from_parts(
        free.into_iter(),
        false,
        false,
        false,
        std::iter::empty()
    ));
    let host = [ExecutionScopeKind::HostDriven];
    assert!(!replayable_from_parts(
        host.into_iter(),
        false,
        false,
        false,
        std::iter::empty()
    ));
    assert!(!replayable_from_parts(
        [ExecutionScopeKind::Deterministic].into_iter(),
        false,
        false,
        false,
        [BoundaryKind::ExternalDomain].into_iter()
    ));
    assert!(replayable_from_parts(
        [ExecutionScopeKind::Deterministic].into_iter(),
        false,
        false,
        false,
        [BoundaryKind::Channel, BoundaryKind::PcieFunction].into_iter()
    ));
}

fn expanded_with(domains: Vec<DomainDesc>) -> ExpandedManifest {
    ExpandedManifest {
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "expanded-validation".to_string(),
        boot: Default::default(),
        domains,
        boundaries: Vec::new(),
        power_grants: Vec::new(),
        profile: None,
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
    }
}

fn build_expanded(expanded: ExpandedManifest) -> Result<BuiltPlatform, String> {
    build_platform(
        &ManifestDocument::Expanded(expanded),
        Path::new("."),
        CheckerMode::Off,
        None,
        ComponentCatalog::new(),
        None,
        None,
    )
    .map_err(|error| error.to_string())
}

#[test]
fn expanded_manifest_without_root_is_rejected() {
    let error = build_expanded(expanded_with(Vec::new()))
        .err()
        .expect("missing root must be rejected");
    assert!(error.contains("root"), "{error}");
}

struct ProbeBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    sync_times: Arc<Mutex<Vec<u64>>>,
    next_event: Arc<Mutex<Option<u64>>>,
}

impl ProbeBoundary {
    fn side(id: BoundarySideId, domain: &str) -> BoundarySide {
        BoundarySide {
            id,
            domain: DomainPath::new(domain),
            view: None,
            window_base: 0,
            window_size: 0,
            irq: None,
            irq_sink: None,
        }
    }
}

impl Boundary for ProbeBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::ExternalDomain
    }

    fn capabilities(&self) -> BoundaryCapabilities {
        BoundaryCapabilities::SYNC
    }

    fn sides(&self) -> &[BoundarySide; 2] {
        &self.sides
    }

    fn state(&self) -> BoundaryState {
        BoundaryState::Armed
    }

    fn arm(&mut self) -> RhetResult<()> {
        Ok(())
    }

    fn quiesce(&mut self) -> RhetResult<()> {
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        Ok(())
    }

    fn sync(&mut self, time_ns: u64) -> RhetResult<()> {
        {
            let mut times = self.sync_times.lock().expect("sync log");
            if times.last() != Some(&time_ns) {
                times.push(time_ns);
            }
        }
        let mut next = self.next_event.lock().expect("next event");
        if next.is_some_and(|event| time_ns >= event) {
            *next = None;
        }
        Ok(())
    }

    fn next_event_ns(&self) -> Option<u64> {
        *self.next_event.lock().expect("next event")
    }
}

struct ProbeHooks {
    after_quantum: Arc<AtomicU64>,
}

impl PlatformHooks for ProbeHooks {
    fn start(
        &mut self,
        ctx: &mut RuntimeContext<'_>,
    ) -> Result<(), rhetsim_control::OrchestrationError> {
        let ids: Vec<_> = ctx.built.scopes.iter().map(|scope| scope.id).collect();
        for id in ids {
            match ctx.scheduler.scope_state(id) {
                Some(rhetsim_kit::ExecutionScopeState::Created) => ctx
                    .scheduler
                    .start_scope(id)
                    .map_err(|error| error.to_string())?,
                Some(rhetsim_kit::ExecutionScopeState::Paused) => ctx
                    .scheduler
                    .resume_scope(id)
                    .map_err(|error| error.to_string())?,
                _ => {}
            }
        }
        Ok(())
    }

    fn after_quantum(
        &mut self,
        _ctx: &mut RuntimeContext<'_>,
    ) -> Result<(), rhetsim_control::OrchestrationError> {
        self.after_quantum.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn deterministic_manifest() -> ExpandedManifest {
    let root = DomainDesc {
        id: "root".to_string(),
        parent: None,
        execution: ExecutionBinding::Inherit,
        always_on: false,
        boot: None,
        units: vec![
            ExpandedUnit {
                id: "cpu0".to_string(),
                kind: "rhetsim-cpu-mock".to_string(),
                backend: BackendKind::default(),
                timing: TimingKind::default(),
                fidelity: None,
                config: serde_json::json!({}),
                execution: None,
                depends_on: Vec::new(),
            },
            ExpandedUnit {
                id: "dram0".to_string(),
                kind: "rhetsim-mem-dram".to_string(),
                backend: BackendKind::default(),
                timing: TimingKind::default(),
                fidelity: None,
                config: serde_json::json!({"base": 0x8000_0000u64, "size": 4096}),
                execution: None,
                depends_on: Vec::new(),
            },
        ],
        buses: vec![BusDesc::Mem {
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
        initial_power: Default::default(),
        wake: Vec::new(),
        shared_devices: None,
        clock: None,
    };
    ExpandedManifest {
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "deterministic-sync".to_string(),
        boot: Default::default(),
        domains: vec![root],
        boundaries: Vec::new(),
        power_grants: Vec::new(),
        profile: None,
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
    }
}

#[test]
fn deterministic_path_syncs_boundaries_each_quantum_and_caps_next_event() {
    let sync_times = Arc::new(Mutex::new(Vec::new()));
    let next_event = Arc::new(Mutex::new(Some(150u64)));
    let after_quantum = Arc::new(AtomicU64::new(0));
    let manifest = deterministic_manifest();
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_cpu_mock::mock_cpu_class().expect("mock cpu"))
        .expect("insert mock cpu");
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("dram"))
        .expect("insert dram");
    let options = RunOptions {
        run_time_ns: 300,
        quantum_ns: 100,
        steps: None,
        free_running_max_steps: None,
        max_reboots: 0,
        checker_mode: CheckerMode::Off,
        timeline: None,
    };
    let sync_times_for_build = Arc::clone(&sync_times);
    let next_event_for_build = Arc::clone(&next_event);
    let after_quantum_for_build = Arc::clone(&after_quantum);
    let mut build = move |_mode: CheckerMode, _timeline| {
        let mut built = build_platform(
            &ManifestDocument::Expanded(manifest.clone()),
            Path::new("."),
            CheckerMode::Off,
            None,
            catalog.clone(),
            None,
            None,
        )?;
        built.platform.boundaries.push(Box::new(ProbeBoundary {
            id: BoundaryId::new("probe0"),
            sides: [
                ProbeBoundary::side(BoundarySideId::A, "root"),
                ProbeBoundary::side(BoundarySideId::B, "root"),
            ],
            sync_times: Arc::clone(&sync_times_for_build),
            next_event: Arc::clone(&next_event_for_build),
        }));
        built.hooks = Some(Box::new(ProbeHooks {
            after_quantum: Arc::clone(&after_quantum_for_build),
        }));
        Ok(built)
    };
    let report = execute(&options, &mut build, &mut |_| {}).expect("deterministic run");
    assert_eq!(report.simulated_ns, 300);
    assert_eq!(
        *sync_times.lock().expect("sync log"),
        vec![0, 100, 150, 250, 300],
        "deterministic path must sync per quantum and cap idle advance at next_event_ns"
    );
    assert_eq!(after_quantum.load(Ordering::SeqCst), 4);
}

#[test]
fn expanded_manifest_with_unknown_unit_kind_is_rejected() {
    let root = DomainDesc {
        id: "root".to_string(),
        parent: None,
        execution: ExecutionBinding::Inherit,
        always_on: false,
        boot: None,
        units: vec![ExpandedUnit {
            id: "bogus".to_string(),
            kind: "missing-kind".to_string(),
            backend: Default::default(),
            timing: Default::default(),
            fidelity: None,
            config: serde_json::json!({}),
            execution: None,
            depends_on: Vec::new(),
        }],
        buses: Vec::new(),
        initial_power: Default::default(),
        wake: Vec::new(),
        shared_devices: None,
        clock: None,
    };
    let error = build_expanded(expanded_with(vec![root]))
        .err()
        .expect("unknown unit kind must be rejected");
    assert!(
        error.contains("missing-kind") || error.contains("unknown"),
        "{error}"
    );
}

#[test]
fn external_boundary_makes_built_platform_non_replayable() {
    let manifest = deterministic_manifest();
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_cpu_mock::mock_cpu_class().expect("mock cpu"))
        .expect("insert mock cpu");
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("dram"))
        .expect("insert dram");
    let mut built = build_platform(
        &ManifestDocument::Expanded(manifest),
        Path::new("."),
        CheckerMode::Off,
        None,
        catalog,
        None,
        None,
    )
    .expect("build platform");
    assert!(built.is_replayable(), "internal deterministic platform");
    built.platform.boundaries.push(Box::new(ProbeBoundary {
        id: BoundaryId::new("ext0"),
        sides: [
            ProbeBoundary::side(BoundarySideId::A, "root"),
            ProbeBoundary::side(BoundarySideId::B, "root"),
        ],
        sync_times: Arc::new(Mutex::new(Vec::new())),
        next_event: Arc::new(Mutex::new(None)),
    }));
    assert!(
        !built.is_replayable(),
        "external-domain boundary must clear replayable"
    );
}
