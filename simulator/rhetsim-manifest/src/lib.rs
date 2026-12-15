mod data;
mod plans;
mod realize;

pub use data::{expanded, layers, manifest, profile, view};
pub use plans::{boot_plan, dtb, fidelity, scope_plan};
pub use realize::{compat, composite, expander, loader, power_runtime, realizer, validator};

pub use boot_plan::{
    domain_dram, plan_boot_assets, BootAssetPlan, BootDescSource, BootDomainRole, DomainBootAsset,
    DomainBootPlan, DEFAULT_DRAM_BASE, DEFAULT_DRAM_SIZE, DEFAULT_DTB_OFFSET,
    DEFAULT_FIRMWARE_OFFSET, DEFAULT_INITRD_OFFSET, DEFAULT_KERNEL_OFFSET,
};
pub use compat::{catalog_from_registry, extend_catalog_from_registry};
pub use composite::expand_composites;
pub use expanded::{
    BoundaryDesc, BoundaryOwner, BoundarySideDesc, BoundarySync, ChipletDesc, ChipletLinkDesc,
    CxlDesc, CxlHdmDesc, DmaPortDesc, DomainDesc, DomainPlan, ExpandedManifest, ExpandedUnit,
    ExternalDomainDesc, ExternalWindowDesc, FabricPortDesc, FabricQosDesc, FabricRouteDesc,
    IommuPermsDesc, IrqDomainDesc, IrqRouteDesc, PcieFunctionDesc, PowerGrantDesc,
    SecurityDomainDesc, SlotTemplateDesc, StreamDesc, TranslationDomainDesc, TranslationMapDesc,
    WakeSourceDesc, DEFAULT_BOUNDARY_WINDOW_SIZE, EXPANDED_SCHEMA_VERSION,
    MIN_BOUNDARY_WINDOW_SIZE,
};
pub use expander::Expander;
pub use fidelity::resolve_fidelity;

pub use layers::{
    is_layered_toml, load_layered, load_layered_from_strs, LayerDef, MachineDef, ResolvedLayers,
};
pub use loader::{
    load_document_from_file, load_document_from_str, load_from_file, load_from_file_with_report,
    load_from_str, LoadedDocument, ManifestDocument,
};
pub use manifest::{
    BootAssetKind, BootAssetRef, BootDesc, BootRoute, BusDesc, FidelityRequest, IrqConnectionDesc,
    Manifest, MemTargetDesc, MemoryDesc, UnitDesc,
};
pub use power_runtime::{apply_scope_power, reset_boundaries_touching};
pub use profile::{ProfileConsoleDesc, ProfileDesc, ProfilePerfDesc, ProfileStopDesc};
pub use realizer::{
    BootBoundaryView, ChildBootDomain, ChildDomains, ComponentDesc, ComponentRegistry,
    DomainRuntime, MemoryFactory, Platform, Realizer, RegisteredMemory, RegisteredUnit,
    UnitBuildCtx, UnitFactory,
};
pub use rhetsim_component::{
    Boundary, BoundaryCapabilities, BoundaryId, BoundaryKind, BoundarySide, BoundarySideId,
    BoundaryState, DomainPowerState, ExecutionScope, ExecutionScopeState, PowerAction, PowerGrant,
    PowerManager, PowerTransition, ScopeId, ScopeOrigin,
};
pub use scope_plan::{plan_scopes, ScopePlan, DEFAULT_ROOT_SCOPE_MODE};
pub use validator::{ValidationReport, Validator};
pub use view::DomainView;
