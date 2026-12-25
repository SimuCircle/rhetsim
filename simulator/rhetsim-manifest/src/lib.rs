mod data;
pub(crate) mod diagnostics;
pub mod pipeline;

pub use composite::expand_composites;
pub use data::{expanded, layers, manifest, profile, quick_presets, view, x86_quick};
pub use expanded::{
    BoundaryDesc, BoundaryOwner, BoundarySideDesc, BoundarySync, ChipletDesc, ChipletLinkDesc,
    CxlDesc, CxlHdmDesc, DmaPortDesc, DomainClockDesc, DomainDesc, DomainPlan, DomainTemplateDesc,
    ExpandedManifest, ExpandedUnit, ExternalDomainDesc, ExternalIrqDesc, ExternalWindowDesc,
    FabricPortDesc, FabricQosDesc, FabricRouteDesc, IommuPermsDesc, IrqDomainDesc, IrqRouteDesc,
    PcieFunctionDesc, PowerGrantDesc, ReadyGateDesc, SecurityDomainDesc, SharedDevicesDesc,
    SlotTemplateDesc, StreamDesc, TranslationDomainDesc, TranslationMapDesc, WakeSourceDesc,
    DEFAULT_BOUNDARY_WINDOW_SIZE, EXPANDED_SCHEMA_VERSION, MIN_BOUNDARY_WINDOW_SIZE,
};
pub use expander::{expand_companions, Expander};
pub use pipeline::{composite, expander, loader, validator};

pub use layers::{
    default_platform_for_arch, device_names, find_platform, find_quick_platform, is_layered_toml,
    load_layered, load_layered_from_str, load_layered_from_strs, normalize_arch, platform_arch,
    platform_names, quick_platforms, supported_arches, EmbeddedPlatform, EmbeddedQuickPlatform,
    LayerDef, LayerRef, MachineDef, ResolvedLayers,
};
pub use loader::{
    load_document_from_file, load_document_from_str, load_from_file, load_from_file_with_report,
    load_from_str, LoadedDocument, ManifestDocument,
};
pub use manifest::{
    AssetKind, BootAssetRef, BootDesc, BootRoute, BusDesc, ExtraAssetDesc, FidelityRequest,
    IrqConnectionDesc, Manifest, MemTargetDesc, MemoryDesc, UnitDesc,
};
pub use profile::{ProfileConsoleDesc, ProfileDesc, ProfilePerfDesc, ProfileStopDesc};
pub use rhetsim_core::qos::QosArbitration;
pub use rhetsim_core::slot::{SlotBdf, SlotPowerState, SlotSpec, SlotWindow};
pub use rhetsim_kit::{
    Boundary, BoundaryCapabilities, BoundaryId, BoundaryKind, BoundarySide, BoundarySideId,
    BoundaryState, DomainPowerState, ExecutionScope, ExecutionScopeState, PowerAction, PowerGrant,
    ScopeId, ScopeOrigin,
};
pub use validator::{ValidationReport, Validator};
pub use view::DomainView;
