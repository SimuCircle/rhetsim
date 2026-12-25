//! RhetSim component object model (A1/A3).
//!
//! This crate is the foundation for the RhetSim Component Kit (RCK). It
//! defines the component class metadata, typed configuration and schema,
//! the build context, the self-registration catalog and the scoped
//! registry. It deliberately does not depend on `rhetsim-manifest`: the
//! manifest layer adapts author manifests into this model.

extern crate self as rhetsim_kit;

pub mod behavior;
pub mod boundary;
pub mod catalog;
pub mod class;
pub mod clock;
pub mod config;
pub mod conformance;
pub mod context;
pub mod dma;
pub mod dma_port;
pub mod execution;
pub mod irq;
pub mod power;
pub mod profile;
pub mod registry;
pub mod regs;
pub mod scope;
pub mod system_desc;
pub mod trace;

pub use rhetsim_core;

pub use rhetsim_core::metrics::{MetricDesc, MetricKind, MetricSample, MetricUnit, MetricsSource};
/// Re-exported foundation modules. Components depend on the kit crate only;
/// these aliases keep the path short (`rhetsim_kit::sync` instead of
/// `rhetsim_kit::rhetsim_core::sync`). Modules whose names collide with kit
/// modules (`dma`, `dma_port`, `irq`, `power`, `registry`, `trace`) keep the
/// nested path.
pub use rhetsim_core::{
    backend, boot, bus, checker, diag, error, function_reset, host, iommu, mem, memory_model,
    metrics, pci, pio, security, service, sync, time, unit, wake,
};

pub use behavior::{
    AssetRequirement, AttachRole, BootBehavior, BootRequirements, CompanionUnit, ComponentBehavior,
    MemoryBehavior, ServiceRequirement, SELF_UNIT_PLACEHOLDER,
};
pub use boundary::{
    encode_power_status, Boundary, BoundaryCapabilities, BoundaryFunctionResetOps, BoundaryId,
    BoundaryKind, BoundaryPowerCompletion, BoundaryPowerOps, BoundaryPowerPhase,
    BoundaryPowerRequest, BoundaryPowerResult, BoundaryProbe, BoundaryProbeOps, BoundaryQosOps,
    BoundarySecurityOps, BoundarySide, BoundarySideId, BoundaryState, BoundarySync,
    CHANNEL_REG_POWER_ACK, CHANNEL_REG_POWER_REQ, CHANNEL_REG_POWER_STATE,
    CHANNEL_REG_POWER_STATUS, CHANNEL_WINDOW_MIN, CHANNEL_WINDOW_SIZE,
};
pub use catalog::{
    shared_catalog, ClassFactory, ComponentCatalog, ModelProvider, ModelProviderFactory,
    SharedCatalog, COMPONENT_CLASSES, MODEL_PROVIDERS,
};
pub use class::{
    BuiltMemory, Component, ComponentCategory, ComponentClass, ComponentClassBuilder,
    ComponentDescriptor, ComponentError, ComponentFactory, ComponentRole, ComponentSource,
    CompositeChildDomainFactory, CompositeClassDesc, CompositeExpandCtx, CompositePortDesc,
    ConfidenceLevel, EvidenceKind, MemoryFactory, ModelDesc, ModelEvidence, ModelGuarantees,
    ModelTolerance, ProfileDescriptor, UnitFactory,
};
pub use clock::{Clock, DomainClock};
pub use config::ComponentConfig;
pub use context::ComponentBuildCtx;
pub use dma::DmaClient;
pub use dma_port::{
    DmaCompletion, DmaDirection, DmaPortClient, DmaPortStats, DmaRequest, DmaRequester, DmaStatus,
};
pub use execution::{ExecutionBinding, ExecutionScopeKind, ResolvedExecution};
pub use irq::IrqOutput;
pub use power::{DomainPowerState, PowerAction, PowerGrant};
pub use registry::{DomainPath, ScopedUnitRegistry};
pub use regs::{Access, RegSpec, RegisterArray, RegisterBank, RegisterMap, WriteOutcome};
pub use rhetsim_core::boot::{BootProtocol, MachineCoreControl};
pub use rhetsim_core::dma_port::{DmaFault, DmaPortGuestMem, DmaPortLookup};
pub use rhetsim_core::profile::{
    CompositeReportRequest, CompositeStage, ProfileComposer, ProfileHook, ProfileReportRequest,
};
pub use scope::{ExecutionScope, ExecutionScopeState, ScopeId, ScopeOrigin};
pub use system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescBoard, SystemDescCtx, SystemDescFormat,
    SystemDescFormats, SystemDescSink, SystemDescUnit, SystemDescWindow, SystemDescriber,
    SystemDescriberFactory, SystemDescriptionBehavior, SystemDescriptionRequirement,
};
pub use trace::{Trace, TraceEvent, TraceSink};

/// Derive macro for typed component configuration and its JSON schema.
pub use rhetsim_kit_macros::ComponentConfig;

/// Common Component API imports for component authors.
pub mod prelude {
    pub use crate::catalog::ComponentCatalog;
    pub use crate::class::{
        BuiltMemory, ComponentCategory, ComponentClass, ComponentError, ComponentRole,
        ConfidenceLevel, EvidenceKind, ModelDesc, ModelEvidence, ModelGuarantees, ModelTolerance,
        ProfileDescriptor,
    };
    pub use crate::clock::{Clock, DomainClock};
    pub use crate::config::ComponentConfig;
    pub use crate::context::ComponentBuildCtx;
    pub use crate::dma::DmaClient;
    pub use crate::dma_port::DmaPortClient;
    pub use crate::irq::IrqOutput;
    pub use crate::registry::DomainPath;
    pub use crate::regs::{
        Access, RegSpec, RegisterArray, RegisterBank, RegisterMap, WriteOutcome,
    };
    pub use crate::system_desc::{
        CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormats, SystemDescSink,
        SystemDescUnit, SystemDescriber,
    };
    pub use crate::trace::{Trace, TraceEvent, TraceSink};
    pub use rhetsim_core::backend::timing::FidelityLevel;
    pub use rhetsim_core::diag::TraceCategory;
    pub use rhetsim_core::dma_port::DmaPortGuestMem;
    pub use rhetsim_core::error::{RhetError, RhetResult};
    pub use rhetsim_core::host::{ConsoleIo, ExitKind, ExitRequest, ShutdownSink};
    pub use rhetsim_core::irq::{IrqSink, IrqSourceDesc};
    pub use rhetsim_core::mem::{MemAccessSize, MemTarget};
    pub use rhetsim_core::metrics::{
        MetricDesc, MetricKind, MetricSample, MetricUnit, MetricsSource,
    };
    pub use rhetsim_core::profile::{ProfileHook, ProfileReportRequest};
    pub use rhetsim_core::unit::{
        RealizeCtx, Unit, UnitCapabilities, UnitCaps, UnitCapsSchema, UnitExt, UnitId,
    };
}

#[doc(hidden)]
pub use linkme;

/// Register a component class factory in the built-in catalog.
///
/// The macro hides the `linkme` dependency: component crates depend only on
/// `rhetsim-kit` and do not need to declare `linkme` themselves.
#[macro_export]
macro_rules! register_component {
    ($factory:path, $name:ident) => {
        #[$crate::linkme::distributed_slice($crate::catalog::COMPONENT_CLASSES)]
        #[linkme(crate = $crate::linkme)]
        static $name: $crate::catalog::ClassFactory = $factory;
    };
}

/// Register a model provider (descriptor + factory) for an existing class.
///
/// Model crates depend only on the component façade/model API and plug into a
/// class owned by the IP class crate.
#[macro_export]
macro_rules! register_model_provider {
    ($factory:path, $name:ident) => {
        #[$crate::linkme::distributed_slice($crate::catalog::MODEL_PROVIDERS)]
        #[linkme(crate = $crate::linkme)]
        static $name: $crate::catalog::ModelProviderFactory = $factory;
    };
}

/// Register a profile-level composite report composer.
#[macro_export]
macro_rules! register_profile_composer {
    ($factory:path, $name:ident) => {
        #[$crate::linkme::distributed_slice($crate::profile::PROFILE_COMPOSERS)]
        #[linkme(crate = $crate::linkme)]
        static $name: $crate::profile::ProfileComposerFactory = $factory;
    };
}
