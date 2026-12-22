//! RhetSim realizer — expanded manifest → runtime platform.
//!
//! This crate owns every runtime object the platform creates and holds:
//! `Realizer`/`Platform`/`DomainRuntime`, the scope/boundary/power plans and
//! the concrete boundary implementations. `rhetsim-manifest` stays data-only
//! (schema, loader, expander, validator); component crates keep depending on
//! the `rhetsim-kit` author/contract API only.

pub mod boot;
pub mod boot_dtb;
pub mod boot_plan;
pub mod boot_prepare;
pub mod boundary_channel;
pub mod boundary_ext;
mod boundary_plan;
pub mod dma_port;
pub mod fidelity;
pub mod power_manager;
mod power_plan;
pub mod power_runtime;
mod realizer;
mod scope_plan;
pub mod system_desc;

pub use boot::{
    default_offset as default_boot_offset, load_boot_context, patch_chosen, resolve_asset_path,
    timebase_from_dtb, write_asset_to_bus,
};
pub use boot_dtb::{count_cpu_nodes, count_cpu_nodes_bytes};
pub use boot_plan::{
    domain_dram, plan_boot, plan_boot_assets, shared_device_group_cpus, validate_boot_requirements,
    BootAssetPlan, BootDescSource, BootDomainRole, BootPlan, DomainBootAsset, DomainBootPlan,
    DEFAULT_DRAM_BASE, DEFAULT_DRAM_SIZE, DEFAULT_DTB_OFFSET, DEFAULT_FIRMWARE_OFFSET,
    DEFAULT_INITRD_OFFSET, DEFAULT_KERNEL_OFFSET,
};
pub use boot_prepare::{
    patch_root_dtb, prepare_boot_context, BootContextRequest, BoundaryDtNode, RootDtbPatch,
};
pub use boundary_channel::{ChannelBoundary, ChannelBuild, DeclarativeBoundary};
pub use boundary_ext::{
    ExternalDomainBoundary, ExternalTransport, FabricPortBoundary, FabricRoute, FunctionResetSink,
    IrqDomainBoundary, IrqDomainState, IrqRoute, LoopbackTransport, PcieFunctionBoundary,
    PcieFunctionRouting, RemapMsiSender, SecurityBoundary, TranslationDomainBoundary,
};
pub use dma_port::{DmaPort, DmaPortRegistry};
pub use fidelity::resolve_fidelity;
pub use power_manager::{PowerManager, PowerTransition};
pub use power_runtime::{apply_scope_power, reset_boundaries_touching};
pub use realizer::{
    BootBoundaryView, BusSet, ChildBootDomain, ChildDomains, DomainRuntime, HotplugDomainRequest,
    HotplugDomainRuntime, Platform, Realizer,
};
pub use rhetsim_core::iommu::TranslationState;
pub use scope_plan::{plan_scopes, ScopePlan, DEFAULT_ROOT_SCOPE_MODE};

/// Boundary/power/scope contract types re-exported for runtime consumers.
pub use rhetsim_kit::{
    Boundary, BoundaryCapabilities, BoundaryId, BoundaryKind, BoundarySide, BoundarySideId,
    BoundaryState, DomainPowerState, ExecutionScope, ExecutionScopeState, PowerAction, PowerGrant,
    ScopeId, ScopeOrigin,
};
