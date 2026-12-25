//! Component conformance harness.
//!
//! A component test builds a [`Conformance`] from its class factory, supplies
//! a representative configuration and optional MMIO/IRQ/DMA cases, then calls
//! [`Conformance::run`] (or `run_with_evidence` + `assert_ok`). The harness
//! automatically checks metadata, typed configuration, realize, reset, fidelity
//! selection, multi-instance behavior and unrealize; built-in memory classes
//! (SRAM/DRAM/GDDR) are ordinary unit factories and go through the full unit
//! lifecycle, while legacy `ComponentFactory::Memory` classes realize as bus
//! targets without a `Unit` lifecycle (their realize check probes the mapped
//! target and reset/unrealize are not applicable). Report serialization is
//! pure; writing
//! deterministic evidence to `RHETSIM_CONFORMANCE_DIR` is an explicit
//! simulator-side opt-in through [`write_evidence_if_requested`].

use crate::platform::{CompanionUnit, TestPlatform, DUT_BASE};
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::conformance::{
    check_config, check_metadata, check_models, compare_cross_model_observations,
    ConformanceReport, CrossModelObservation,
};
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::metrics::sample as sample_metric;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::UnitCaps;
use rhetsim_kit::{ComponentClass, ComponentFactory, ComponentRole, MetricUnit};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type CaseFn = Box<dyn Fn(&TestPlatform) -> Result<(), String>>;
type CrossModelFn = Box<dyn Fn(FidelityLevel, &TestPlatform) -> Result<(), String>>;

/// Conformance suite for one component class.
pub struct Conformance {
    class: ComponentClass,
    config: Value,
    companions: Vec<CompanionUnit>,
    extra_classes: Vec<ComponentClass>,
    cases: Vec<(String, CaseFn)>,
    cross_models: Vec<(String, CrossModelFn)>,
}

impl Conformance {
    /// Start a suite for `class`.
    pub fn new(class: ComponentClass) -> Self {
        Self {
            class,
            config: Value::Null,
            companions: Vec::new(),
            extra_classes: Vec::new(),
            cases: Vec::new(),
            cross_models: Vec::new(),
        }
    }

    /// Set the representative configuration.
    pub fn config(mut self, config: Value) -> Self {
        self.config = config;
        self
    }

    /// Add a companion unit materialized before the DUT for classes that
    /// require platform topology (for example a PCI host bridge).
    pub fn companion(
        mut self,
        id: impl Into<String>,
        class: ComponentClass,
        config: Value,
    ) -> Self {
        self.companions.push(CompanionUnit {
            id: id.into(),
            class,
            config,
        });
        self
    }

    /// Add a class to the platform catalog without materializing a top-level
    /// unit (for composite child-domain classes).
    pub fn catalog_class(mut self, class: ComponentClass) -> Self {
        self.extra_classes.push(class);
        self
    }

    /// Add a component-specific case (MMIO, IRQ, DMA, ...).
    pub fn case(
        mut self,
        name: &str,
        case: impl Fn(&TestPlatform) -> Result<(), String> + 'static,
    ) -> Self {
        self.cases.push((name.to_string(), Box::new(case)));
        self
    }

    /// Add a model-family case.
    ///
    /// The exercise runs once per declared fidelity and must leave the device
    /// idle while preserving the workload (advance timing for deferred
    /// models). The harness then compares every invariant metric across the
    /// realized models and checks the declared latency guarantee.
    pub fn cross_model(
        mut self,
        name: &str,
        exercise: impl Fn(FidelityLevel, &TestPlatform) -> Result<(), String> + 'static,
    ) -> Self {
        self.cross_models
            .push((name.to_string(), Box::new(exercise)));
        self
    }

    /// Run every automatic and component-specific case.
    pub fn run(self) -> ConformanceReport {
        let mut report = ConformanceReport::new(self.class.kind.clone());
        report.add("metadata", check_metadata(&self.class));
        report.add("models", check_models(&self.class));
        report.add("config", check_config(&self.class, &self.config));

        match TestPlatform::new_with_companions(
            &self.class,
            self.config.clone(),
            self.class.default_fidelity(),
            1,
            &self.companions,
            &self.extra_classes,
        ) {
            Ok(platform) => {
                if is_memory_class(&self.class) {
                    report.add("realize", check_memory_realize(&self.class, &platform));
                    for (name, case) in &self.cases {
                        report.add(name, case(&platform));
                    }
                } else {
                    report.add("realize", check_realize(&self.class, &platform));
                    for (name, case) in &self.cases {
                        report.add(name, case(&platform));
                    }
                    report.add("reset", platform.reset().map_err(|error| error.to_string()));
                    report.add(
                        "unrealize",
                        platform.unrealize().map_err(|error| error.to_string()),
                    );
                }
            }
            Err(error) => {
                report.add("realize", Err(error));
                for (name, _) in &self.cases {
                    report.add(name, Err("skipped: realize failed".to_string()));
                }
                if !is_memory_class(&self.class) {
                    report.add("reset", Err("skipped: realize failed".to_string()));
                    report.add("unrealize", Err("skipped: realize failed".to_string()));
                }
            }
        }

        report.add(
            "fidelity",
            check_fidelity(
                &self.class,
                &self.config,
                &self.companions,
                &self.extra_classes,
            ),
        );
        report.add(
            "multi_instance",
            check_multi_instance(
                &self.class,
                &self.config,
                &self.companions,
                &self.extra_classes,
            ),
        );
        for (name, exercise) in &self.cross_models {
            report.add(
                name,
                check_cross_model(
                    &self.class,
                    &self.config,
                    exercise.as_ref(),
                    &self.companions,
                    &self.extra_classes,
                ),
            );
        }
        report
    }

    /// Run the suite and write deterministic evidence when
    /// `RHETSIM_CONFORMANCE_DIR` is set.
    pub fn run_with_evidence(self) -> ConformanceReport {
        let report = self.run();
        let _ = write_evidence_if_requested(&report);
        report
    }
}

/// Write deterministic JSON/Markdown evidence for `report` into `dir`.
pub fn write_evidence_to(report: &ConformanceReport, dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let json_path = dir.join(format!("{}-conformance.json", report.kind));
    let md_path = dir.join(format!("{}-conformance.md", report.kind));
    std::fs::write(&json_path, report.to_json())?;
    std::fs::write(&md_path, report.to_markdown())?;
    Ok(json_path)
}

/// Write deterministic evidence when `RHETSIM_CONFORMANCE_DIR` is set.
pub fn write_evidence_if_requested(report: &ConformanceReport) -> Option<PathBuf> {
    let dir = std::env::var_os(rhetsim_kit::diag::env::CONFORMANCE_DIR)?;
    let dir = Path::new(&dir);
    match write_evidence_to(report, dir) {
        Ok(path) => Some(path),
        Err(error) => {
            eprintln!(
                "conformance: cannot write evidence in {}: {error}",
                dir.display()
            );
            None
        }
    }
}

fn check_cross_model(
    class: &ComponentClass,
    config: &Value,
    exercise: &dyn Fn(FidelityLevel, &TestPlatform) -> Result<(), String>,
    companions: &[CompanionUnit],
    extra_classes: &[ComponentClass],
) -> Result<(), String> {
    let mut observations = Vec::new();
    for level in &class.fidelities {
        let platform = TestPlatform::new_with_companions(
            class,
            config.clone(),
            *level,
            1,
            companions,
            extra_classes,
        )
        .map_err(|error| format!("{}: {error}", level.name()))?;
        exercise(*level, &platform).map_err(|error| format!("{}: {error}", level.name()))?;
        let canonical_events = platform.canonical_events();
        if class
            .caps
            .intersects(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
            && canonical_events.is_empty()
        {
            return Err(format!(
                "{}: exercise produced no canonical MMIO/IRQ/DMA events",
                level.name()
            ));
        }
        let model = class.model_for(*level);
        let (invariant_metrics, metrics) = {
            let unit = platform
                .unit(platform.dut_id().as_str())
                .ok_or_else(|| format!("{}: DUT was not realized", level.name()))?;
            let guard = unit.lock_or_recover();
            let source = guard
                .capability::<rhetsim_kit::unit::MetricsSourceCapability>()
                .ok_or_else(|| {
                    format!(
                        "{}: realized unit does not expose MetricsSource",
                        level.name()
                    )
                })?;
            let descs = source.metric_descs();
            let samples = source.sample_metrics();
            if let Some(model) = model {
                for metric in model.metrics.iter().filter(|metric| metric.invariant) {
                    let Some(desc) = descs.iter().find(|desc| desc.name == metric.name) else {
                        return Err(format!(
                            "{}: model metric '{}' is not exposed by the unit",
                            level.name(),
                            metric.name
                        ));
                    };
                    if desc.unit != metric.unit || desc.kind != metric.kind {
                        return Err(format!(
                            "{}: model metric '{}' has a different definition",
                            level.name(),
                            metric.name
                        ));
                    }
                }
                if model.guarantees.latency_modeled {
                    let has_latency = samples.iter().any(|sample| {
                        sample.value > 0
                            && descs.iter().any(|desc| {
                                desc.name == sample.name && desc.unit == MetricUnit::Nanoseconds
                            })
                    });
                    if !has_latency {
                        return Err(format!(
                            "{}: model declares modeled latency but no nanosecond metric is non-zero (advance time in the exercise)",
                            level.name()
                        ));
                    }
                }
            }
            let invariant_metrics: BTreeMap<String, u64> = descs
                .iter()
                .filter(|desc| desc.invariant)
                .map(|desc| {
                    (
                        desc.name.to_string(),
                        sample_metric(&samples, desc.name).unwrap_or(0),
                    )
                })
                .collect();
            let metrics: BTreeMap<String, u64> = samples
                .iter()
                .map(|sample| (sample.name.to_string(), sample.value))
                .collect();
            (invariant_metrics, metrics)
        };
        if let Some(model) = model {
            if model.guarantees.deferred_completion {
                if platform.clock().now_ns() == 0 {
                    return Err(format!(
                        "{}: model '{}' declares deferred_completion but the exercise never advanced modeled time",
                        level.name(),
                        model.name
                    ));
                }
                if platform.next_timing_event_ns().is_some() {
                    return Err(format!(
                        "{}: model '{}' declares deferred_completion but a timing event is still pending after the exercise",
                        level.name(),
                        model.name
                    ));
                }
            }
        }
        observations.push(match model {
            Some(model) => CrossModelObservation {
                unit: String::new(),
                model: model.name.clone(),
                io_contract: model.guarantees.io_contract,
                preserves_invariant_metrics: model.guarantees.preserves_invariant_metrics,
                canonical_events_comparable: true,
                canonical_events,
                invariant_metrics,
                metrics,
                tolerances: model.tolerances.clone(),
            },
            None => CrossModelObservation {
                unit: String::new(),
                model: level.name().to_string(),
                io_contract: true,
                preserves_invariant_metrics: true,
                canonical_events_comparable: true,
                canonical_events,
                invariant_metrics,
                metrics,
                tolerances: Vec::new(),
            },
        });
    }
    let findings = compare_cross_model_observations(&observations);
    if findings.is_empty() {
        return Ok(());
    }
    let details: Vec<String> = findings
        .iter()
        .map(|finding| format!("{}: {}", finding.rule.name(), finding.detail))
        .collect();
    Err(details.join("; "))
}

fn is_memory_class(class: &ComponentClass) -> bool {
    matches!(class.factory, ComponentFactory::Memory(_))
}

fn check_memory_realize(class: &ComponentClass, platform: &TestPlatform) -> Result<(), String> {
    if !class.caps.contains(UnitCaps::ADDRESSABLE) {
        return Err("memory class must declare the ADDRESSABLE capability".to_string());
    }
    if !class
        .roles
        .iter()
        .all(|role| matches!(role, ComponentRole::Memory | ComponentRole::MainMemory))
    {
        return Err("memory class declares a non-memory role".to_string());
    }
    platform
        .bus_read(DUT_BASE, MemAccessSize::U32)
        .map(|_| ())
        .map_err(|error| format!("memory target at {DUT_BASE:#x} is not readable: {error}"))
}

fn check_realize(class: &ComponentClass, platform: &TestPlatform) -> Result<(), String> {
    let unit = platform
        .unit(platform.dut_id().as_str())
        .ok_or_else(|| "DUT was not realized".to_string())?;
    let mut guard = unit.lock_or_recover();
    if guard.kind() != class.kind {
        return Err(format!(
            "unit kind '{}' does not match class kind '{}'",
            guard.kind(),
            class.kind
        ));
    }
    if let Some(declared) = class.schema_declared_caps() {
        if class.caps != declared {
            return Err(format!(
                "class caps {:?} do not match unit schema {:?}",
                class.caps, declared
            ));
        }
    }
    let runtime = UnitCaps::of(&**guard);
    if !class.caps.contains(runtime) {
        return Err(format!(
            "realized unit exposes capabilities {:?} not declared by class {:?}",
            runtime, class.caps
        ));
    }
    check_declared_views(class.caps, &mut **guard)?;
    check_roles(class, &mut **guard, runtime)?;
    Ok(())
}

fn check_declared_views(
    caps: UnitCaps,
    guard: &mut dyn rhetsim_kit::unit::Unit,
) -> Result<(), String> {
    use rhetsim_kit::unit::{
        DebugBackendCapability, ExecutionBackendCapability, IrqControllerCapability,
        IrqProviderCapability, IrqSinkCapability, IrqSourceDescsCapability, MemTargetCapability,
        SnapshotCapability, TimingModelCapability, TransactionEngineCapability,
    };
    if caps.contains(UnitCaps::ADDRESSABLE) && guard.capability::<MemTargetCapability>().is_none() {
        return Err("ADDRESSABLE class did not expose a MemTarget".to_string());
    }
    if caps.contains(UnitCaps::IRQ_SOURCE)
        && !guard
            .capability::<IrqSourceDescsCapability>()
            .is_some_and(|descs| !descs.is_empty())
    {
        return Err("IRQ_SOURCE class did not expose IRQ source descriptions".to_string());
    }
    if caps.contains(UnitCaps::IRQ_SINK) && guard.capability_owned::<IrqSinkCapability>().is_none()
    {
        return Err("IRQ_SINK class did not expose an IrqSink".to_string());
    }
    if caps.contains(UnitCaps::EXECUTABLE)
        && guard
            .capability_mut::<ExecutionBackendCapability>()
            .is_none()
        && !UnitCaps::of(&*guard).contains(UnitCaps::EXECUTABLE)
    {
        return Err("EXECUTABLE class did not expose an ExecutionBackend".to_string());
    }
    if caps.contains(UnitCaps::DEBUGGABLE)
        && guard.capability_mut::<DebugBackendCapability>().is_none()
    {
        return Err("DEBUGGABLE class did not expose a DebugBackend".to_string());
    }
    if caps.contains(UnitCaps::SNAPSHOTTABLE)
        && guard.capability_mut::<SnapshotCapability>().is_none()
    {
        return Err("SNAPSHOTTABLE class did not expose a snapshot store".to_string());
    }
    if caps.contains(UnitCaps::TRANSACTIONAL)
        && guard.capability::<TransactionEngineCapability>().is_none()
    {
        return Err("TRANSACTIONAL class did not expose a TransactionEngine".to_string());
    }
    if caps.contains(UnitCaps::TIMED) && guard.capability_mut::<TimingModelCapability>().is_none() {
        return Err("TIMED class did not expose a TimingModel".to_string());
    }
    if caps.contains(UnitCaps::IRQ_PROVIDER)
        && guard.capability_owned::<IrqProviderCapability>().is_none()
        && guard
            .capability_owned::<IrqControllerCapability>()
            .is_none()
    {
        return Err("IRQ_PROVIDER class did not expose an IrqProvider".to_string());
    }
    if caps.contains(UnitCaps::COMPOSITE) && !UnitCaps::of(&*guard).contains(UnitCaps::COMPOSITE) {
        return Err("COMPOSITE class did not declare the composite marker".to_string());
    }
    Ok(())
}

fn check_roles(
    class: &ComponentClass,
    guard: &mut dyn rhetsim_kit::unit::Unit,
    runtime: UnitCaps,
) -> Result<(), String> {
    use rhetsim_kit::class::ComponentRole;
    use rhetsim_kit::unit::{
        BootProtocolCapability, ConsoleIoCapability, ConsoleWriterCapability,
        ShutdownSinkCapability, TimerSourceCapability,
    };
    for role in &class.roles {
        let ok = match role {
            ComponentRole::Executable => runtime.contains(UnitCaps::EXECUTABLE),
            ComponentRole::IrqSource => runtime.contains(UnitCaps::IRQ_SOURCE),
            ComponentRole::IrqSink => runtime.contains(UnitCaps::IRQ_SINK),
            ComponentRole::IrqProvider => runtime.contains(UnitCaps::IRQ_PROVIDER),
            ComponentRole::TimerSource => {
                guard.capability_owned::<TimerSourceCapability>().is_some()
            }
            ComponentRole::Memory | ComponentRole::MainMemory => {
                runtime.contains(UnitCaps::ADDRESSABLE)
            }
            ComponentRole::Console => {
                guard.capability_owned::<ConsoleIoCapability>().is_some()
                    || guard
                        .capability_owned::<ConsoleWriterCapability>()
                        .is_some()
            }
            ComponentRole::ShutdownSink => {
                guard.capability_owned::<ShutdownSinkCapability>().is_some()
            }
            ComponentRole::BootProtocol => {
                guard.capability_mut::<BootProtocolCapability>().is_some()
            }
            ComponentRole::Debuggable => runtime.contains(UnitCaps::DEBUGGABLE),
            ComponentRole::Composite => runtime.contains(UnitCaps::COMPOSITE),
            ComponentRole::TimingModel => runtime.contains(UnitCaps::TIMED),
            ComponentRole::SystemDescriber => class.system_describer.is_some(),
            ComponentRole::MmioDevice | ComponentRole::DmaInitiator => true,
        };
        if !ok {
            return Err(format!(
                "class role {:?} has no matching realized unit capability",
                role
            ));
        }
    }
    Ok(())
}

fn check_fidelity(
    class: &ComponentClass,
    config: &Value,
    companions: &[CompanionUnit],
    extra_classes: &[ComponentClass],
) -> Result<(), String> {
    for level in &class.fidelities {
        let platform = TestPlatform::new_with_companions(
            class,
            config.clone(),
            *level,
            1,
            companions,
            extra_classes,
        )
        .map_err(|error| format!("fidelity {}: {error}", level.name()))?;
        let actual = platform.fidelity(platform.dut_id());
        if actual != Some(*level) {
            return Err(format!(
                "requested {} but resolved {:?}",
                level.name(),
                actual
            ));
        }
    }
    let all = [
        FidelityLevel::Functional,
        FidelityLevel::Analytical,
        FidelityLevel::Loose,
        FidelityLevel::Approximate,
        FidelityLevel::CycleAccurate,
    ];
    if let Some(level) = all.iter().find(|level| !class.fidelities.contains(level)) {
        if TestPlatform::new_with_companions(
            class,
            config.clone(),
            *level,
            1,
            companions,
            extra_classes,
        )
        .is_ok()
        {
            return Err(format!("undeclared fidelity {} was accepted", level.name()));
        }
    }
    Ok(())
}

fn check_multi_instance(
    class: &ComponentClass,
    config: &Value,
    companions: &[CompanionUnit],
    extra_classes: &[ComponentClass],
) -> Result<(), String> {
    if class.singleton {
        return match TestPlatform::new_with_companions(
            class,
            config.clone(),
            class.default_fidelity(),
            2,
            companions,
            extra_classes,
        ) {
            Ok(_) => Err("singleton class realized twice in one domain".to_string()),
            Err(_) => Ok(()),
        };
    }
    let platform = TestPlatform::new_with_companions(
        class,
        config.clone(),
        class.default_fidelity(),
        2,
        companions,
        extra_classes,
    )
    .map_err(|error| format!("multi-instance realize: {error}"))?;
    if platform.dut_ids().len() != 2 {
        return Err("expected two DUT instances".to_string());
    }
    if is_memory_class(class) {
        for id in platform.dut_ids() {
            platform
                .mmio_read_at(id, 0, MemAccessSize::U32)
                .map_err(|error| format!("memory instance '{}' is not readable: {error}", id))?;
        }
        return Ok(());
    }
    if platform.unit("dev0").is_none() || platform.unit("dev1").is_none() {
        return Err("multi-instance units are missing".to_string());
    }
    Ok(())
}
