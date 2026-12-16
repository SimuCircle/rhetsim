//! RhetSim realizer — expanded manifest → runtime platform.
//!
//! This crate owns every runtime object the platform creates and holds:
//! `Realizer`/`Platform`/`DomainRuntime`, the scope/boundary/power plans and
//! the concrete boundary implementations. `rhetsim-manifest` stays data-only
//! (schema, loader, expander, validator); component crates keep depending on
//! the `rhetsim-component` author/contract API only.

mod boundary_plan;
mod compat;
mod fidelity;
mod power_plan;
mod power_runtime;
mod realizer;
mod scope_plan;

pub use compat::{catalog_from_registry, extend_catalog_from_registry};
pub use fidelity::{legacy_fidelity_request, normalize_legacy_fidelity, resolve_fidelity};
pub use power_runtime::{apply_scope_power, reset_boundaries_touching};
pub use realizer::{
    BootBoundaryView, BusSet, ChildBootDomain, ChildDomains, ComponentDesc, ComponentRegistry,
    DomainRuntime, MemoryFactory, Platform, Realizer, RegisteredMemory, RegisteredUnit,
    UnitBuildCtx, UnitFactory,
};
pub use scope_plan::{plan_scopes, ScopePlan, DEFAULT_ROOT_SCOPE_MODE};
