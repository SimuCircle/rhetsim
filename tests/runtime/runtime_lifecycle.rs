//! SchedulerRuntime lifecycle and one-shot exit/reset regressions.

use rhetsim_control::execute::{build_platform, BuiltPlatform, PlatformHooks, RuntimeContext};
use rhetsim_control::{
    PlatformBootBackend, PlatformBootOps, RunOptions, SchedulerRuntime, SessionRuntime,
};
use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::host::{ExitKind, ExitRequest, ShutdownSink};
use rhetsim_core::unit::BootStep;
use rhetsim_kit::{
    ComponentCatalog, DomainPath, DomainPowerState, ExecutionBinding, ExecutionScopeState,
};
use rhetsim_manifest::{
    BusDesc, DomainDesc, ExpandedManifest, ExpandedUnit, ManifestDocument, MemTargetDesc,
    EXPANDED_SCHEMA_VERSION,
};
use rhetsim_runtime::{BootSequencer, Scheduler};
use std::path::Path;
use std::sync::{Arc, Mutex};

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

fn minimal_manifest() -> ExpandedManifest {
    let root = DomainDesc {
        id: "root".to_string(),
        parent: None,
        execution: ExecutionBinding::Inherit,
        always_on: false,
        boot: None,
        units: vec![
            unit("cpu0", "rhetsim-cpu-mock", serde_json::json!({})),
            unit(
                "dram0",
                "rhetsim-mem-dram",
                serde_json::json!({"base": 0x8000_0000u64, "size": 4096}),
            ),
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
        name: "runtime-lifecycle".to_string(),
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

fn catalog() -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_cpu_mock::mock_cpu_class().expect("mock cpu class"))
        .expect("insert mock cpu");
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("dram class"))
        .expect("insert dram");
    catalog
}

fn options() -> RunOptions {
    RunOptions {
        run_time_ns: 1000,
        quantum_ns: 100,
        steps: None,
        free_running_max_steps: None,
        max_reboots: 0,
        checker_mode: CheckerMode::Off,
        timeline: None,
    }
}

fn built_platform() -> BuiltPlatform {
    build_platform(
        &ManifestDocument::Expanded(minimal_manifest()),
        Path::new("."),
        CheckerMode::Off,
        None,
        catalog(),
        None,
        None,
    )
    .expect("build platform")
}

struct OneShotSink {
    request: Mutex<Option<ExitRequest>>,
}

impl ShutdownSink for OneShotSink {
    fn take_exit_request(&self) -> Option<ExitRequest> {
        self.request.lock().expect("sink lock").take()
    }
}

fn platform_with_sink(request: ExitRequest) -> BuiltPlatform {
    let mut built = built_platform();
    built.exit_sinks.push((
        rhetsim_kit::DomainPath::root(),
        vec![Arc::new(OneShotSink {
            request: Mutex::new(Some(request)),
        })],
    ));
    built
}

struct NoopBootOps;

impl PlatformBootOps for NoopBootOps {
    fn cold_boot(
        &mut self,
        _domain: &DomainPath,
        _built: &mut BuiltPlatform,
        _scheduler: &mut Scheduler,
    ) -> Result<(), rhetsim_control::OrchestrationError> {
        Ok(())
    }

    fn power_off_domain(
        &mut self,
        _domain: &DomainPath,
        _built: &mut BuiltPlatform,
        _scheduler: &mut Scheduler,
    ) -> Result<(), rhetsim_control::OrchestrationError> {
        Ok(())
    }
}

fn empty_domain(
    id: &str,
    parent: &str,
    initial_power: rhetsim_kit::DomainPowerState,
) -> DomainDesc {
    DomainDesc {
        id: id.to_string(),
        parent: Some(parent.to_string()),
        execution: ExecutionBinding::Passive,
        always_on: false,
        boot: None,
        units: Vec::new(),
        buses: Vec::new(),
        initial_power,
        wake: Vec::new(),
        shared_devices: None,
        clock: None,
    }
}

#[test]
fn platform_boot_resolves_nested_domain_ids() {
    let mut manifest = minimal_manifest();
    manifest.domains.push(empty_domain(
        "mid",
        "root",
        rhetsim_kit::DomainPowerState::On,
    ));
    manifest.domains.push(empty_domain(
        "leaf",
        "mid",
        rhetsim_kit::DomainPowerState::Off,
    ));
    let mut built = build_platform(
        &ManifestDocument::Expanded(manifest),
        Path::new("."),
        CheckerMode::Off,
        None,
        catalog(),
        None,
        None,
    )
    .expect("build nested platform");
    let mut scheduler = Scheduler::new(100);
    let mut ops = NoopBootOps;
    let mut backend = PlatformBootBackend {
        built: &mut built,
        scheduler: &mut scheduler,
        ops: &mut ops,
        root_released: false,
    };
    BootSequencer::run(
        &mut backend,
        &[BootStep::PowerOn {
            domain: "leaf".to_string(),
        }],
    )
    .expect("nested boot step resolves canonical domain path");
    assert_eq!(
        built.platform.power_state(&DomainPath::new("mid.leaf")),
        Some(DomainPowerState::On)
    );
}

#[test]
fn stopped_scope_is_not_cold_started_by_runtime_start() {
    let built = built_platform();
    let scope = built.platform.scopes()[0].clone();
    assert_eq!(scope.state(), ExecutionScopeState::Created);
    scope.stop().expect("stop scope");

    let mut runtime = SchedulerRuntime::new(built, &options(), 0);
    runtime.start().expect("runtime start");
    assert_eq!(scope.state(), ExecutionScopeState::Stopped);
    runtime.step(100).expect("runtime step");
    assert_eq!(runtime.now_ns(), 0);
}

#[test]
fn runtime_stop_pauses_and_start_resumes_running_scope() {
    let built = built_platform();
    let scope = built.platform.scopes()[0].clone();

    let mut runtime = SchedulerRuntime::new(built, &options(), 0);
    runtime.start().expect("runtime start");
    assert_eq!(scope.state(), ExecutionScopeState::Running);
    runtime.stop().expect("runtime stop");
    assert_eq!(scope.state(), ExecutionScopeState::Paused);
    runtime.start().expect("runtime restart");
    assert_eq!(scope.state(), ExecutionScopeState::Running);
}

#[test]
fn reset_request_is_consumed_once() {
    let mut runtime = SchedulerRuntime::new(
        platform_with_sink(ExitRequest {
            kind: ExitKind::Reset,
            code: None,
        }),
        &options(),
        0,
    );
    assert!(runtime.reset_requested());
    assert!(!runtime.reset_requested());
    assert_eq!(runtime.take_exit_request(), None);
}

#[test]
fn poweroff_and_failure_requests_are_delivered_once() {
    let poweroff = ExitRequest {
        kind: ExitKind::PowerOff,
        code: None,
    };
    let mut runtime = SchedulerRuntime::new(platform_with_sink(poweroff), &options(), 0);
    assert!(runtime.request_guest_poweroff().expect("poweroff request"));
    assert_eq!(runtime.take_exit_request(), Some(poweroff));
    assert_eq!(runtime.take_exit_request(), None);
    assert!(!runtime.request_guest_poweroff().expect("no more exits"));

    let failure = ExitRequest {
        kind: ExitKind::Failure,
        code: Some(7),
    };
    let mut runtime = SchedulerRuntime::new(platform_with_sink(failure), &options(), 0);
    assert_eq!(runtime.take_exit_request(), Some(failure));
    assert_eq!(runtime.take_exit_request(), None);
}

struct OneShotHooks {
    reset: bool,
    exit: Option<ExitRequest>,
}

impl PlatformHooks for OneShotHooks {
    fn reset_requested(&mut self, _built: &BuiltPlatform) -> bool {
        std::mem::take(&mut self.reset)
    }

    fn take_exit_request(&mut self) -> Option<ExitRequest> {
        self.exit.take()
    }

    fn request_guest_poweroff(
        &mut self,
        _ctx: &mut RuntimeContext<'_>,
    ) -> Result<bool, rhetsim_control::OrchestrationError> {
        Ok(false)
    }
}

#[test]
fn hooks_reset_and_exit_requests_are_consumed_once() {
    let failure = ExitRequest {
        kind: ExitKind::Failure,
        code: Some(3),
    };
    let mut built = built_platform();
    built.hooks = Some(Box::new(OneShotHooks {
        reset: true,
        exit: Some(failure),
    }));
    let mut runtime = SchedulerRuntime::new(built, &options(), 0);
    assert!(runtime.reset_requested());
    assert!(!runtime.reset_requested());
    assert_eq!(runtime.take_exit_request(), Some(failure));
    assert_eq!(runtime.take_exit_request(), None);
}
