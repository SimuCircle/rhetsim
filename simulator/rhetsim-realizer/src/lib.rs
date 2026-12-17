//! RhetSim realizer — expanded manifest → runtime platform.
//!
//! This crate owns every runtime object the platform creates and holds:
//! `Realizer`/`Platform`/`DomainRuntime`, the scope/boundary/power plans and
//! the concrete boundary implementations. `rhetsim-manifest` stays data-only
//! (schema, loader, expander, validator); component crates keep depending on
//! the `rhetsim-component` author/contract API only.

mod boot;
mod boot_prepare;
mod boundary_channel;
mod boundary_ext;
mod boundary_plan;
mod dma_port;
mod fidelity;
mod power_manager;
mod power_plan;
mod power_runtime;
mod realizer;
mod scope_plan;

pub use boot::{
    default_offset as default_boot_offset, load_boot_context, patch_chosen, resolve_asset_path,
    timebase_from_dtb, write_asset_to_bus,
};
pub use boot_prepare::{prepare_boot_context, BoundaryDtNode};
pub use boundary_channel::{ChannelBoundary, ChannelBuild, DeclarativeBoundary};
pub use boundary_ext::{
    ExternalDomainBoundary, ExternalTransport, FabricPortBoundary, FabricRoute, FunctionResetSink,
    IrqDomainBoundary, IrqDomainState, IrqRoute, LoopbackTransport, PcieFunctionBoundary,
    PcieFunctionRouting, RemapMsiSender, SecurityBoundary, TranslationDomainBoundary,
};
pub use dma_port::{DmaPort, DmaPortRegistry};
pub use fidelity::{legacy_fidelity_request, normalize_legacy_fidelity, resolve_fidelity};
pub use power_manager::{PowerManager, PowerTransition};
pub use power_runtime::{apply_scope_power, reset_boundaries_touching};
pub use realizer::{
    BootBoundaryView, BusSet, ChildBootDomain, ChildDomains, DomainRuntime, Platform, Realizer,
};
pub use rhetsim_core::iommu::TranslationState;
pub use scope_plan::{plan_scopes, ScopePlan, DEFAULT_ROOT_SCOPE_MODE};

/// Boundary/power/scope contract types re-exported for runtime consumers.
pub use rhetsim_component::{
    Boundary, BoundaryCapabilities, BoundaryId, BoundaryKind, BoundarySide, BoundarySideId,
    BoundaryState, DomainPowerState, ExecutionScope, ExecutionScopeState, PowerAction, PowerGrant,
    ScopeId, ScopeOrigin,
};
