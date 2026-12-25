//! Component class metadata and factories.

use crate::behavior::ComponentBehavior;
use crate::config::{validate_config_impl, ComponentConfig};
use crate::context::ComponentBuildCtx;
use crate::execution::{ExecutionBinding, ResolvedExecution};
use crate::registry::DomainPath;
use crate::regs::RegisterMap;
use crate::system_desc::{SystemDescUnit, SystemDescriber, SystemDescriberFactory};
use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::boot::BootContext;
use rhetsim_core::error::RhetResult;
use rhetsim_core::host::HostMemory;
use rhetsim_core::mem::MemTarget;
use rhetsim_core::metrics::MetricDesc;
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Errors raised while building the catalog or a component class.
#[derive(Debug, thiserror::Error)]
pub enum ComponentError {
    /// Two classes claim the same manifest kind.
    #[error("duplicate component kind '{0}'")]
    DuplicateKind(String),
    /// A class definition is incomplete or inconsistent.
    #[error("invalid component class '{kind}': {message}")]
    InvalidClass { kind: String, message: String },
}

/// Broad component category used for discovery and documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentCategory {
    Cpu,
    Accelerator,
    Memory,
    InterruptController,
    Io,
    Bus,
    Cache,
    Storage,
    Net,
    Char,
    Misc,
}

impl ComponentCategory {
    /// Stable name for listings and expanded manifests.
    pub fn name(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Accelerator => "accelerator",
            Self::Memory => "memory",
            Self::InterruptController => "interrupt-controller",
            Self::Io => "io",
            Self::Bus => "bus",
            Self::Cache => "cache",
            Self::Storage => "storage",
            Self::Net => "net",
            Self::Char => "char",
            Self::Misc => "misc",
        }
    }
}

/// Capability roles advertised to the platform and tooling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentRole {
    MmioDevice,
    IrqSource,
    IrqSink,
    IrqProvider,
    TimerSource,
    DmaInitiator,
    Executable,
    BootProtocol,
    SystemDescriber,
    Memory,
    MainMemory,
    Console,
    ShutdownSink,
    Debuggable,
    Composite,
    TimingModel,
}

impl ComponentRole {
    /// Stable name used by listings and descriptors.
    pub fn name(self) -> &'static str {
        match self {
            Self::MmioDevice => "mmio_device",
            Self::IrqSource => "irq_source",
            Self::IrqSink => "irq_sink",
            Self::IrqProvider => "irq_provider",
            Self::TimerSource => "timer_source",
            Self::DmaInitiator => "dma_initiator",
            Self::Executable => "executable",
            Self::BootProtocol => "boot_protocol",
            Self::SystemDescriber => "system_describer",
            Self::Memory => "memory",
            Self::MainMemory => "main_memory",
            Self::Console => "console",
            Self::ShutdownSink => "shutdown_sink",
            Self::Debuggable => "debuggable",
            Self::Composite => "composite",
            Self::TimingModel => "timing_model",
        }
    }
}

/// Behavioral guarantees a model makes to the rest of the platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct ModelGuarantees {
    /// The model keeps the same MMIO/IRQ/software contract, including the
    /// guest-visible data plane (writes to guest memory). Pure timing models
    /// that only model latency/completions set this to `false`.
    pub io_contract: bool,
    /// Metrics marked invariant match the functional model on the same
    /// workload.
    pub preserves_invariant_metrics: bool,
    /// The model reports non-zero modeled latency.
    pub latency_modeled: bool,
    /// Completions are delivered through `TimingModel` after time advances.
    pub deferred_completion: bool,
    /// The model is deterministic for a fixed workload.
    pub deterministic: bool,
}

impl ModelGuarantees {
    /// Functional model: no modeled time, synchronous completions.
    pub const FUNCTIONAL: Self = Self {
        io_contract: true,
        preserves_invariant_metrics: true,
        latency_modeled: false,
        deferred_completion: false,
        deterministic: true,
    };
    /// Analytical/accounting model: reports duration, completes synchronously.
    pub const ACCOUNTING: Self = Self {
        io_contract: true,
        preserves_invariant_metrics: true,
        latency_modeled: true,
        deferred_completion: false,
        deterministic: true,
    };
    /// Event-timed model: reports duration and defers completion to time.
    pub const EVENT_TIMED: Self = Self {
        io_contract: true,
        preserves_invariant_metrics: true,
        latency_modeled: true,
        deferred_completion: true,
        deterministic: true,
    };
    /// Timing-only performance model: models latency and deferred completion
    /// without preserving the guest-visible data plane (`io_contract = false`).
    /// Workload/invariant accounting metrics still match the functional model.
    pub const TIMING_ONLY: Self = Self {
        io_contract: false,
        preserves_invariant_metrics: true,
        latency_modeled: true,
        deferred_completion: true,
        deterministic: true,
    };
}

impl Default for ModelGuarantees {
    fn default() -> Self {
        Self::FUNCTIONAL
    }
}

impl ModelGuarantees {
    /// Whether this model makes a timing/latency claim.
    pub fn claims_timing(&self) -> bool {
        self.latency_modeled || self.deferred_completion
    }
}

/// Kind of evidence backing a model's fidelity/timing claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// No evidence declared; admissible only for non-timing functional models.
    #[default]
    Unverified,
    /// Derived analytically from documented architecture parameters/assumptions.
    Analytical,
    /// Parameters calibrated against measured benchmark/reference data.
    Calibrated,
    /// Validated by co-simulation against an RTL/reference implementation.
    RtlCosim,
    /// Validated against silicon measurements.
    Silicon,
}

impl EvidenceKind {
    /// Stable name used in listings and evidence.
    pub fn name(self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::Analytical => "analytical",
            Self::Calibrated => "calibrated",
            Self::RtlCosim => "rtl_cosim",
            Self::Silicon => "silicon",
        }
    }

    /// Evidence strength rank (`unverified` = 0 ... `silicon` = 4).
    pub fn rank(self) -> u8 {
        match self {
            Self::Unverified => 0,
            Self::Analytical => 1,
            Self::Calibrated => 2,
            Self::RtlCosim => 3,
            Self::Silicon => 4,
        }
    }
}

/// Confidence level attached to model evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceLevel {
    /// Architectural assumptions or uncalibrated analytical model.
    Low,
    /// Calibrated/validated against reference data with bounded error.
    Medium,
    /// Validated against RTL or silicon with bounded error.
    High,
}

impl ConfidenceLevel {
    /// Stable name used in listings and evidence.
    pub fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Confidence rank (`low` = 0, `medium` = 1, `high` = 2).
    pub fn rank(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::Medium => 1,
            Self::High => 2,
        }
    }
}

/// Evidence attached to a model fidelity/timing claim.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelEvidence {
    /// Evidence kind.
    pub kind: EvidenceKind,
    /// Calibration/derivation methodology (non-empty for timing claims).
    pub method: String,
    /// Reference to calibration data, RTL/silicon source or methodology doc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// Confidence level for calibrated/RTL/silicon evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<ConfidenceLevel>,
    /// Maximum reported error bound in percent (required for calibrated+).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_bound_pct: Option<u32>,
}

impl Default for ModelEvidence {
    fn default() -> Self {
        Self {
            kind: EvidenceKind::Unverified,
            method: String::new(),
            reference: None,
            confidence: None,
            error_bound_pct: None,
        }
    }
}

impl ModelEvidence {
    /// No evidence declared.
    pub fn unverified() -> Self {
        Self::default()
    }

    /// Analytical derivation from documented parameters/assumptions.
    pub fn analytical(method: impl Into<String>) -> Self {
        Self {
            kind: EvidenceKind::Analytical,
            method: method.into(),
            ..Self::default()
        }
    }

    /// Calibration against measured benchmark/reference data.
    pub fn calibrated(method: impl Into<String>, reference: impl Into<String>) -> Self {
        Self {
            kind: EvidenceKind::Calibrated,
            method: method.into(),
            reference: Some(reference.into()),
            ..Self::default()
        }
    }

    /// Validation against RTL co-simulation.
    pub fn rtl_cosim(method: impl Into<String>, reference: impl Into<String>) -> Self {
        Self {
            kind: EvidenceKind::RtlCosim,
            method: method.into(),
            reference: Some(reference.into()),
            ..Self::default()
        }
    }

    /// Validation against silicon measurements.
    pub fn silicon(method: impl Into<String>, reference: impl Into<String>) -> Self {
        Self {
            kind: EvidenceKind::Silicon,
            method: method.into(),
            reference: Some(reference.into()),
            ..Self::default()
        }
    }

    /// Set the reference source/dataset/artifact.
    pub fn reference(mut self, reference: impl Into<String>) -> Self {
        self.reference = Some(reference.into());
        self
    }

    /// Set the confidence level and optional reported error bound.
    pub fn confidence(mut self, level: ConfidenceLevel, error_bound_pct: Option<u32>) -> Self {
        self.confidence = Some(level);
        self.error_bound_pct = error_bound_pct;
        self
    }
}

/// Declarative deviation envelope for a non-invariant metric against a
/// reference model in the same class family.
///
/// A cross-model comparison allows `|actual - reference| <= absolute +
/// ceil(reference * relative_pct / 100)`. Invariant metrics are always
/// compared exactly and cannot declare a tolerance.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelTolerance {
    /// Non-invariant metric name (for example `last_duration_ns`).
    pub metric: String,
    /// Reference model name providing the baseline value.
    pub reference: String,
    /// Relative deviation allowance in percent of the reference value.
    #[serde(default)]
    pub relative_pct: u32,
    /// Absolute deviation allowance in the metric's unit.
    #[serde(default)]
    pub absolute: u64,
}

impl ModelTolerance {
    /// Create a deviation envelope against `reference` for `metric`.
    pub fn new(
        metric: impl Into<String>,
        reference: impl Into<String>,
        relative_pct: u32,
        absolute: u64,
    ) -> Self {
        Self {
            metric: metric.into(),
            reference: reference.into(),
            relative_pct,
            absolute,
        }
    }
}

/// A named functional or performance model.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ModelDesc {
    /// Model name shown to users.
    pub name: String,
    /// Fidelity level implemented by this model.
    pub fidelity: FidelityLevel,
    /// Behavioral guarantees of this model.
    pub guarantees: ModelGuarantees,
    /// Metrics exposed by this model.
    pub metrics: Vec<MetricDesc>,
    /// Evidence backing the model's fidelity/timing claims.
    pub evidence: ModelEvidence,
    /// Declarative deviation envelopes for non-invariant metrics.
    pub tolerances: Vec<ModelTolerance>,
}

impl ModelDesc {
    /// Create a model descriptor with functional guarantees and no metrics.
    pub fn new(name: impl Into<String>, fidelity: FidelityLevel) -> Self {
        Self {
            name: name.into(),
            fidelity,
            guarantees: ModelGuarantees::FUNCTIONAL,
            metrics: Vec::new(),
            evidence: ModelEvidence::default(),
            tolerances: Vec::new(),
        }
    }

    /// Set the model guarantees.
    pub fn guarantees(mut self, guarantees: ModelGuarantees) -> Self {
        self.guarantees = guarantees;
        self
    }

    /// Set the metrics exposed by this model.
    pub fn metrics(mut self, metrics: &[MetricDesc]) -> Self {
        self.metrics = metrics.to_vec();
        self
    }

    /// Set the evidence backing this model's fidelity/timing claims.
    pub fn evidence(mut self, evidence: ModelEvidence) -> Self {
        self.evidence = evidence;
        self
    }

    /// Add one declarative deviation envelope.
    pub fn tolerance(mut self, tolerance: ModelTolerance) -> Self {
        self.tolerances.push(tolerance);
        self
    }

    /// Set the declarative deviation envelopes.
    pub fn tolerances(mut self, tolerances: &[ModelTolerance]) -> Self {
        self.tolerances = tolerances.to_vec();
        self
    }

    /// Fidelity level implemented by this model.
    pub fn level(&self) -> FidelityLevel {
        self.fidelity
    }
}

/// Where a component class came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentSource {
    /// Linked through `register_component!`.
    Builtin,
    /// Inserted by a conformance harness or an external author.
    External,
}

/// Dynamic configuration validator used by external plugin classes.
pub type ConfigValidator = Arc<dyn Fn(&serde_json::Value) -> Result<(), String> + Send + Sync>;

/// Serialisable CPU profile metadata for tooling discovery.
///
/// The platform only displays these descriptors; profile semantics and
/// validation stay inside the owning component.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProfileDescriptor {
    /// Canonical profile name.
    pub name: String,
    /// Accepted profile selector aliases.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// One-line summary for listings.
    #[serde(default)]
    pub summary: String,
}

impl ProfileDescriptor {
    /// Build a profile descriptor.
    pub fn new(name: impl Into<String>, aliases: &[&str], summary: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            aliases: aliases.iter().map(|alias| (*alias).to_string()).collect(),
            summary: summary.into(),
        }
    }
}

/// Plain-data view of one component class for tooling and documentation.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ComponentDescriptor {
    /// Canonical manifest kind.
    pub kind: String,
    /// Component version.
    pub version: String,
    /// Broad category.
    pub category: ComponentCategory,
    /// Advertised roles.
    pub roles: Vec<ComponentRole>,
    /// Runtime capability bits.
    pub caps: u32,
    /// Supported fidelity levels.
    pub fidelities: Vec<FidelityLevel>,
    /// Named models.
    pub models: Vec<ModelDesc>,
    /// Display-only CPU profile descriptors.
    pub profiles: Vec<ProfileDescriptor>,
    /// At most one instance per domain when true.
    pub singleton: bool,
    /// Registration source.
    pub source: ComponentSource,
    /// Rust type name of the typed configuration.
    pub config_type: &'static str,
    /// Optional draft-07 JSON schema for the configuration.
    pub schema: Option<serde_json::Value>,
    /// Optional MMIO register map.
    pub registers: Option<RegisterMap>,
    /// Declarative behavior metadata for generic simulator selection.
    pub behavior: ComponentBehavior,
}

/// A memory component's build result.
pub struct BuiltMemory {
    /// Addressable target mapped into a MemBus.
    pub target: Arc<dyn MemTarget>,
    /// Host-side view for boot/dumps/MTTCG, when the component provides one.
    pub host: Option<Arc<dyn HostMemory>>,
}

/// Factory for a behavior unit.
pub type UnitFactory =
    Arc<dyn Fn(&ComponentBuildCtx<'_>) -> RhetResult<Box<dyn Unit>> + Send + Sync>;

/// Factory for a memory target.
pub type MemoryFactory =
    Arc<dyn Fn(&ComponentBuildCtx<'_>) -> RhetResult<BuiltMemory> + Send + Sync>;

/// Inputs available to a composite component's child-domain factory.
pub struct CompositeExpandCtx<'a> {
    /// Parent domain path that owns the composite unit.
    pub parent_domain: &'a str,
    /// Composite unit id inside the parent domain.
    pub unit_id: &'a str,
    /// Component kind of the composite owner.
    pub kind: &'a str,
    /// Raw manifest configuration of the composite owner.
    pub config: &'a serde_json::Value,
}

/// Rust factory that generates a composite child domain template.
pub trait CompositeChildDomainFactory: Send + Sync {
    /// Return the expanded domain template (a `DomainDesc` object without
    /// id/parent) for the composite instance described by `ctx`.
    fn child_domain(&self, ctx: &CompositeExpandCtx<'_>) -> RhetResult<serde_json::Value>;
}

impl<F> CompositeChildDomainFactory for F
where
    F: Fn(&CompositeExpandCtx<'_>) -> RhetResult<serde_json::Value> + Send + Sync,
{
    fn child_domain(&self, ctx: &CompositeExpandCtx<'_>) -> RhetResult<serde_json::Value> {
        self(ctx)
    }
}

/// Description of a composite component's child domain and ports.
#[derive(Clone, Default)]
pub struct CompositeClassDesc {
    /// Expanded domain template used when no factory is set (a `DomainDesc`
    /// object without id/parent).
    pub child_domain: serde_json::Value,
    /// Optional Rust factory that generates the child domain from the
    /// composite unit's config.
    pub child_domain_factory: Option<Arc<dyn CompositeChildDomainFactory>>,
    /// Ports expanded into composite-owned boundaries.
    pub ports: Vec<CompositePortDesc>,
}

impl std::fmt::Debug for CompositeClassDesc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompositeClassDesc")
            .field("child_domain", &self.child_domain)
            .field("has_factory", &self.child_domain_factory.is_some())
            .field("ports", &self.ports)
            .finish()
    }
}

/// One composite port expanded into a composite-owned boundary.
#[derive(Debug, Clone)]
pub struct CompositePortDesc {
    /// Boundary id suffix; the generated id is `<unit>.<suffix>`.
    pub suffix: String,
    /// Boundary kind.
    pub kind: crate::boundary::BoundaryKind,
    /// Declarative channel (no side views or windows).
    pub declarative: bool,
    /// Window base in both domains (non-declarative ports).
    pub window_base: u64,
    /// Window size in both domains (non-declarative ports).
    pub window_size: u64,
    /// Unit inside the child domain seen by the child side.
    pub child_view: Option<String>,
}

impl CompositePortDesc {
    /// Create a port description with a zero window.
    pub fn new(suffix: impl Into<String>, kind: crate::boundary::BoundaryKind) -> Self {
        Self {
            suffix: suffix.into(),
            kind,
            declarative: false,
            window_base: 0,
            window_size: 0,
            child_view: None,
        }
    }
}

/// The two factory shapes supported by the A1 catalog.
#[derive(Clone)]
pub enum ComponentFactory {
    Unit(UnitFactory),
    Memory(MemoryFactory),
}

/// Metadata and factory for one component class.
#[derive(Clone)]
pub struct ComponentClass {
    /// Canonical manifest kind.
    pub kind: String,
    /// Component version.
    pub version: String,
    /// Broad category.
    pub category: ComponentCategory,
    /// Advertised roles.
    pub roles: Vec<ComponentRole>,
    /// Runtime capabilities.
    pub caps: UnitCaps,
    /// Optional static schema source used to derive `caps`.
    pub caps_schema: Option<fn() -> UnitCaps>,
    /// Named models; each level declares its guarantees and metrics.
    pub models: Vec<ModelDesc>,
    /// Display-only CPU profile descriptors.
    pub profiles: Vec<ProfileDescriptor>,
    /// Per-fidelity factories. A missing level falls back to `factory`.
    pub model_factories: BTreeMap<FidelityLevel, ComponentFactory>,
    /// Supported fidelity levels; the first is the default.
    pub fidelities: Vec<FidelityLevel>,
    /// At most one instance per domain when true.
    pub singleton: bool,
    /// Default execution binding when the manifest does not override it.
    pub default_execution: ExecutionBinding,
    /// Where the class came from.
    pub source: ComponentSource,
    /// Rust type name of the typed configuration.
    pub config_type: &'static str,
    /// Validates a raw manifest config object.
    pub validate_config: fn(&serde_json::Value) -> Result<(), String>,
    /// Optional dynamic validator used by external plugin classes.
    ///
    /// When present it takes precedence over [`Self::validate_config`].
    pub config_validator: Option<ConfigValidator>,
    /// Optional draft-07 JSON schema for the configuration.
    pub schema_json: Option<serde_json::Value>,
    /// Optional MMIO register map.
    pub registers: Option<RegisterMap>,
    /// Component factory.
    pub factory: ComponentFactory,
    /// Optional machine-core boot classifier: whether a loaded boot context
    /// boots Linux. Machine-core classes register their architecture's
    /// classification here so callers never depend on concrete CPU crates.
    pub boots_linux: Option<fn(&BootContext) -> bool>,
    /// Optional system description contributor factory.
    pub system_describer: Option<SystemDescriberFactory>,
    /// Composite child-domain and port declaration, if any.
    pub composite: Option<CompositeClassDesc>,
    /// Declarative behavior metadata for generic simulator selection.
    pub behavior: ComponentBehavior,
}

impl ComponentClass {
    /// Start building a component class.
    pub fn builder(kind: impl Into<String>, category: ComponentCategory) -> ComponentClassBuilder {
        ComponentClassBuilder {
            kind: kind.into(),
            version: "0.1.0".to_string(),
            category,
            roles: Vec::new(),
            caps: UnitCaps::empty(),
            caps_schema: None,
            models: Vec::new(),
            profiles: Vec::new(),
            model_factories: BTreeMap::new(),
            fidelities: vec![FidelityLevel::Functional],
            singleton: false,
            default_execution: ExecutionBinding::Inherit,
            source: ComponentSource::Builtin,
            config_type: "",
            validate_config: |_| Ok(()),
            config_validator: None,
            schema_raw: None,
            registers: None,
            factory: None,
            boots_linux: None,
            system_describer: None,
            composite: None,
            behavior: ComponentBehavior::new(),
        }
    }

    /// Return the capabilities declared by the class's Unit schema, when known.
    pub fn schema_declared_caps(&self) -> Option<UnitCaps> {
        self.caps_schema.map(|declared| declared())
    }

    /// Validate a manifest config object using the dynamic validator when
    /// present, otherwise the built-in validator function.
    pub fn validate_config_value(&self, value: &serde_json::Value) -> Result<(), String> {
        match &self.config_validator {
            Some(validator) => validator(value),
            None => (self.validate_config)(value),
        }
    }

    /// Default fidelity level.
    pub fn default_fidelity(&self) -> FidelityLevel {
        self.fidelities
            .first()
            .copied()
            .unwrap_or(FidelityLevel::Functional)
    }

    /// Factory used for a resolved fidelity level.
    pub fn factory_for(&self, level: FidelityLevel) -> &ComponentFactory {
        self.model_factories.get(&level).unwrap_or(&self.factory)
    }

    /// Model declared for a fidelity level, if any.
    pub fn model_for(&self, level: FidelityLevel) -> Option<&ModelDesc> {
        self.models.iter().find(|model| model.fidelity == level)
    }

    /// Model name declared for a fidelity level, if any.
    pub fn model_name(&self, level: FidelityLevel) -> Option<&str> {
        self.model_for(level).map(|model| model.name.as_str())
    }

    /// Add a model supplied by a model-provider crate.
    ///
    /// Model crates stay independent of the IP class crate and contribute
    /// their model descriptor and factory through this contract. Duplicate
    /// fidelities and factory-shape mismatches are rejected.
    pub fn add_model_provider(
        &mut self,
        model: ModelDesc,
        factory: ComponentFactory,
    ) -> Result<(), ComponentError> {
        let fidelity = model.fidelity;
        if self
            .models
            .iter()
            .any(|existing| existing.fidelity == fidelity)
        {
            return Err(ComponentError::InvalidClass {
                kind: self.kind.clone(),
                message: format!("duplicate model for fidelity '{}'", fidelity.name()),
            });
        }
        let default_is_unit = matches!(&self.factory, ComponentFactory::Unit(_));
        let is_unit = matches!(&factory, ComponentFactory::Unit(_));
        if is_unit != default_is_unit {
            return Err(ComponentError::InvalidClass {
                kind: self.kind.clone(),
                message: format!(
                    "model factory for '{}' has a different shape than the default factory",
                    fidelity.name()
                ),
            });
        }
        self.models.push(model);
        self.models
            .sort_by_key(|entry| fidelity_rank(entry.fidelity));
        if !self.fidelities.contains(&fidelity) {
            self.fidelities.push(fidelity);
            self.fidelities.sort_by_key(|level| fidelity_rank(*level));
        }
        self.model_factories.insert(fidelity, factory);
        validate_model_class(self)?;
        Ok(())
    }

    /// Plain-data descriptor for tooling and documentation.
    pub fn descriptor(&self) -> ComponentDescriptor {
        ComponentDescriptor {
            kind: self.kind.clone(),
            version: self.version.clone(),
            category: self.category,
            roles: self.roles.clone(),
            caps: self.caps.bits(),
            fidelities: self.fidelities.clone(),
            models: self.models.clone(),
            profiles: self.profiles.clone(),
            singleton: self.singleton,
            source: self.source,
            config_type: self.config_type,
            schema: self.schema_json.clone(),
            registers: self.registers.clone(),
            behavior: self.behavior.clone(),
        }
    }
}

/// Metadata for a realized component instance within a domain.
#[derive(Debug, Clone)]
pub struct Component {
    /// Fully qualified unit id.
    pub id: UnitId,
    /// Canonical class kind.
    pub class_kind: String,
    /// Owning domain.
    pub domain: DomainPath,
    /// Singleton policy from the class.
    pub singleton: bool,
    /// Resolved execution binding.
    pub execution: ResolvedExecution,
}

fn fidelity_rank(level: FidelityLevel) -> u8 {
    match level {
        FidelityLevel::Functional => 0,
        FidelityLevel::Analytical => 1,
        FidelityLevel::Loose => 2,
        FidelityLevel::Approximate => 3,
        FidelityLevel::CycleAccurate => 4,
    }
}

fn validate_model_class(class: &ComponentClass) -> Result<(), ComponentError> {
    let mut model_levels: Vec<FidelityLevel> = Vec::new();
    for model in &class.models {
        if !class.fidelities.contains(&model.fidelity) {
            return Err(ComponentError::InvalidClass {
                kind: class.kind.clone(),
                message: format!(
                    "model '{}' uses undeclared fidelity '{}'",
                    model.name,
                    model.fidelity.name()
                ),
            });
        }
        if model_levels.contains(&model.fidelity) {
            return Err(ComponentError::InvalidClass {
                kind: class.kind.clone(),
                message: format!("duplicate model for fidelity '{}'", model.fidelity.name()),
            });
        }
        model_levels.push(model.fidelity);
    }
    if !class.models.is_empty() {
        for level in &class.fidelities {
            if !model_levels.contains(level) {
                return Err(ComponentError::InvalidClass {
                    kind: class.kind.clone(),
                    message: format!("models do not cover declared fidelity '{}'", level.name()),
                });
            }
        }
    }
    let mut invariant_metrics: BTreeMap<
        &'static str,
        (
            rhetsim_core::metrics::MetricUnit,
            rhetsim_core::metrics::MetricKind,
        ),
    > = BTreeMap::new();
    for model in &class.models {
        for metric in &model.metrics {
            if !metric.invariant {
                continue;
            }
            match invariant_metrics.get(metric.name) {
                Some(&(unit, kind)) if unit == metric.unit && kind == metric.kind => {}
                Some(_) => {
                    return Err(ComponentError::InvalidClass {
                        kind: class.kind.clone(),
                        message: format!(
                            "invariant metric '{}' has conflicting definitions across models",
                            metric.name
                        ),
                    });
                }
                None => {
                    invariant_metrics.insert(metric.name, (metric.unit, metric.kind));
                }
            }
        }
    }
    Ok(())
}

/// Builder for [`ComponentClass`].
pub struct ComponentClassBuilder {
    kind: String,
    version: String,
    category: ComponentCategory,
    roles: Vec<ComponentRole>,
    caps: UnitCaps,
    caps_schema: Option<fn() -> UnitCaps>,
    models: Vec<ModelDesc>,
    profiles: Vec<ProfileDescriptor>,
    model_factories: BTreeMap<FidelityLevel, ComponentFactory>,
    fidelities: Vec<FidelityLevel>,
    singleton: bool,
    default_execution: ExecutionBinding,
    source: ComponentSource,
    config_type: &'static str,
    validate_config: fn(&serde_json::Value) -> Result<(), String>,
    config_validator: Option<ConfigValidator>,
    schema_raw: Option<String>,
    registers: Option<RegisterMap>,
    factory: Option<ComponentFactory>,
    boots_linux: Option<fn(&BootContext) -> bool>,
    system_describer: Option<SystemDescriberFactory>,
    composite: Option<CompositeClassDesc>,
    behavior: ComponentBehavior,
}

impl ComponentClassBuilder {
    pub fn version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    pub fn roles(mut self, roles: &[ComponentRole]) -> Self {
        self.roles = roles.to_vec();
        self
    }

    /// Set capabilities explicitly (plugin descriptors and dynamic classes).
    pub fn explicit_caps(mut self, caps: UnitCaps) -> Self {
        self.caps = caps;
        self.caps_schema = None;
        self
    }

    /// Derive capabilities from a unit type's static capability schema.
    pub fn unit_caps<T>(self) -> Self
    where
        T: rhetsim_core::unit::UnitCapsSchema,
    {
        let declared: fn() -> UnitCaps = T::declared_caps;
        self.unit_caps_from(declared)
    }

    /// Derive capabilities from a static schema function (transport helpers).
    pub fn unit_caps_from(mut self, declared: fn() -> UnitCaps) -> Self {
        self.caps = declared();
        self.caps_schema = Some(declared);
        self
    }

    pub fn models(mut self, models: &[ModelDesc]) -> Self {
        self.models = models.to_vec();
        self
    }

    /// Add one model declaration.
    pub fn model(mut self, model: ModelDesc) -> Self {
        self.models.push(model);
        self
    }

    /// Declare display-only CPU profile descriptors.
    pub fn profiles(mut self, profiles: &[ProfileDescriptor]) -> Self {
        self.profiles = profiles.to_vec();
        self
    }

    /// Register the factory used when this class is realized at `level`.
    pub fn unit_model_factory<F>(mut self, level: FidelityLevel, factory: F) -> Self
    where
        F: Fn(&ComponentBuildCtx<'_>) -> RhetResult<Box<dyn Unit>> + Send + Sync + 'static,
    {
        self.model_factories
            .insert(level, ComponentFactory::Unit(Arc::new(factory)));
        self
    }

    /// Register the memory factory used when this class is realized at `level`.
    pub fn memory_model_factory<F>(mut self, level: FidelityLevel, factory: F) -> Self
    where
        F: Fn(&ComponentBuildCtx<'_>) -> RhetResult<BuiltMemory> + Send + Sync + 'static,
    {
        self.model_factories
            .insert(level, ComponentFactory::Memory(Arc::new(factory)));
        self
    }

    pub fn fidelities(mut self, levels: &[FidelityLevel]) -> Self {
        self.fidelities = levels.to_vec();
        self
    }

    pub fn singleton(mut self, singleton: bool) -> Self {
        self.singleton = singleton;
        self
    }

    pub fn default_execution(mut self, binding: ExecutionBinding) -> Self {
        self.default_execution = binding;
        self
    }

    pub fn source(mut self, source: ComponentSource) -> Self {
        self.source = source;
        self
    }

    pub fn config<C: ComponentConfig>(mut self) -> Self {
        self.config_type = std::any::type_name::<C>();
        self.validate_config = validate_config_impl::<C>;
        self.schema_raw = C::schema_json();
        self
    }

    /// Use a dynamic validator closure (external plugin classes).
    pub fn config_validator<F>(mut self, validator: F) -> Self
    where
        F: Fn(&serde_json::Value) -> Result<(), String> + Send + Sync + 'static,
    {
        self.config_validator = Some(Arc::new(validator));
        self
    }

    pub fn schema(mut self, schema: impl Into<String>) -> Self {
        self.schema_raw = Some(schema.into());
        self
    }

    pub fn registers(mut self, registers: RegisterMap) -> Self {
        self.registers = Some(registers);
        self
    }

    /// Register the machine-core classifier for Linux boots (firmware or
    /// architecture kernel image).
    pub fn boots_linux(mut self, classifier: fn(&BootContext) -> bool) -> Self {
        self.boots_linux = Some(classifier);
        self
    }

    /// Register the system description contributor factory.
    pub fn system_describer<F>(mut self, factory: F) -> Self
    where
        F: Fn(&SystemDescUnit) -> RhetResult<Box<dyn SystemDescriber>> + Send + Sync + 'static,
    {
        self.system_describer = Some(Arc::new(factory));
        self
    }

    pub fn unit_factory<F>(mut self, factory: F) -> Self
    where
        F: Fn(&ComponentBuildCtx<'_>) -> RhetResult<Box<dyn Unit>> + Send + Sync + 'static,
    {
        self.factory = Some(ComponentFactory::Unit(Arc::new(factory)));
        self
    }

    pub fn memory_factory<F>(mut self, factory: F) -> Self
    where
        F: Fn(&ComponentBuildCtx<'_>) -> RhetResult<BuiltMemory> + Send + Sync + 'static,
    {
        self.factory = Some(ComponentFactory::Memory(Arc::new(factory)));
        self
    }

    /// Declare a composite child domain and its ports.
    pub fn composite(mut self, composite: CompositeClassDesc) -> Self {
        self.composite = Some(composite);
        self
    }

    /// Declare ports with a Rust child-domain factory invoked per instance.
    pub fn composite_factory<F>(mut self, ports: Vec<CompositePortDesc>, factory: F) -> Self
    where
        F: Fn(&CompositeExpandCtx<'_>) -> RhetResult<serde_json::Value> + Send + Sync + 'static,
    {
        self.composite = Some(CompositeClassDesc {
            child_domain: serde_json::Value::Null,
            child_domain_factory: Some(Arc::new(factory)),
            ports,
        });
        self
    }

    /// Declare behavior metadata for generic simulator selection.
    pub fn behavior(mut self, behavior: ComponentBehavior) -> Self {
        self.behavior = behavior;
        self
    }

    /// Validate and finish the class.
    pub fn build(self) -> Result<ComponentClass, ComponentError> {
        if self.kind.is_empty() {
            return Err(ComponentError::InvalidClass {
                kind: self.kind,
                message: "kind must not be empty".to_string(),
            });
        }
        let Some(factory) = self.factory else {
            return Err(ComponentError::InvalidClass {
                kind: self.kind,
                message: "factory is required".to_string(),
            });
        };
        let fidelities = if self.fidelities.is_empty() {
            vec![FidelityLevel::Functional]
        } else {
            self.fidelities
        };
        let mut model_levels: Vec<FidelityLevel> = Vec::new();
        for model in &self.models {
            if !fidelities.contains(&model.fidelity) {
                return Err(ComponentError::InvalidClass {
                    kind: self.kind,
                    message: format!(
                        "model '{}' uses undeclared fidelity '{}'",
                        model.name,
                        model.fidelity.name()
                    ),
                });
            }
            if model_levels.contains(&model.fidelity) {
                return Err(ComponentError::InvalidClass {
                    kind: self.kind,
                    message: format!("duplicate model for fidelity '{}'", model.fidelity.name()),
                });
            }
            model_levels.push(model.fidelity);
        }
        if !self.models.is_empty() {
            for level in &fidelities {
                if !model_levels.contains(level) {
                    return Err(ComponentError::InvalidClass {
                        kind: self.kind,
                        message: format!(
                            "models do not cover declared fidelity '{}'",
                            level.name()
                        ),
                    });
                }
            }
        }
        for level in self.model_factories.keys() {
            if !fidelities.contains(level) {
                return Err(ComponentError::InvalidClass {
                    kind: self.kind,
                    message: format!("model factory uses undeclared fidelity '{}'", level.name()),
                });
            }
        }
        let default_is_unit = matches!(&factory, ComponentFactory::Unit(_));
        for (level, model_factory) in &self.model_factories {
            let is_unit = matches!(model_factory, ComponentFactory::Unit(_));
            if is_unit != default_is_unit {
                return Err(ComponentError::InvalidClass {
                    kind: self.kind,
                    message: format!(
                        "model factory for '{}' has a different shape than the default factory",
                        level.name()
                    ),
                });
            }
        }
        let mut invariant_metrics: BTreeMap<
            &'static str,
            (
                rhetsim_core::metrics::MetricUnit,
                rhetsim_core::metrics::MetricKind,
            ),
        > = BTreeMap::new();
        for model in &self.models {
            for metric in &model.metrics {
                if !metric.invariant {
                    continue;
                }
                match invariant_metrics.get(metric.name) {
                    Some(&(unit, kind)) if unit == metric.unit && kind == metric.kind => {}
                    Some(_) => {
                        return Err(ComponentError::InvalidClass {
                            kind: self.kind,
                            message: format!(
                                "invariant metric '{}' has conflicting definitions across models",
                                metric.name
                            ),
                        });
                    }
                    None => {
                        invariant_metrics.insert(metric.name, (metric.unit, metric.kind));
                    }
                }
            }
        }
        let schema_json = match self.schema_raw {
            Some(raw) => {
                let schema: serde_json::Value =
                    serde_json::from_str(&raw).map_err(|error| ComponentError::InvalidClass {
                        kind: self.kind.clone(),
                        message: format!("invalid config schema: {error}"),
                    })?;
                if !schema.is_object() {
                    return Err(ComponentError::InvalidClass {
                        kind: self.kind,
                        message: "config schema must be a JSON object".to_string(),
                    });
                }
                Some(schema)
            }
            None => None,
        };
        let class = ComponentClass {
            kind: self.kind,
            version: self.version,
            category: self.category,
            roles: self.roles,
            caps: self.caps,
            caps_schema: self.caps_schema,
            models: self.models,
            profiles: self.profiles,
            model_factories: self.model_factories,
            fidelities,
            singleton: self.singleton,
            default_execution: self.default_execution,
            source: self.source,
            config_type: self.config_type,
            validate_config: self.validate_config,
            config_validator: self.config_validator,
            schema_json,
            registers: self.registers,
            factory,
            boots_linux: self.boots_linux,
            system_describer: self.system_describer,
            composite: self.composite,
            behavior: self.behavior.clone(),
        };
        // A1 gate: every class entering a registry must satisfy the model
        // evidence contract, not just the structural coverage checks above.
        // This is the single choke point for builtin, plugin and
        // harness-registered classes alike.
        crate::conformance::check_behavior(&class).map_err(|message| {
            ComponentError::InvalidClass {
                kind: class.kind.clone(),
                message,
            }
        })?;
        crate::conformance::check_models(&class).map_err(|message| {
            ComponentError::InvalidClass {
                kind: class.kind.clone(),
                message,
            }
        })?;
        Ok(class)
    }
}
