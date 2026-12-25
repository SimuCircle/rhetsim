//! Realizer / Platform — Manifest → 运行时平台
//!
//! The realizer is the generic assembly path: memory targets are created
//! first, mapped into their `MemBus`es, then executable units are built from
//! the registry and given a `RealizeCtx`. Concrete component crates are
//! registered by the composition root (the CLI), so this crate stays free of
//! component dependencies.

use self::domain::{DomainRealizeContext, DomainRealizeOutputs};
use self::pipeline::RealizePipeline;
use self::wiring::{composite_domain_run_gates, domain_worlds};
use crate::boundary_plan::{BoundarySet, BoundaryViewBinding};
use crate::dma_port::DmaPortRegistry;
use crate::power_manager::PowerManager;
use crate::power_plan::build_power_manager;
use crate::scope_plan::{plan_scopes, ScopePlan};
use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::bus::{
    data_bus::DataBus,
    interconnect_bus::InterconnectBus,
    irq_bus::{IrqBus, IrqRouter},
    mem_bus::{MemBus, OverlapPolicy},
    power_bus::PowerBus,
    reset_bus::ResetBus,
    sync_bus::SyncBus,
};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::host::HostMemory;
use rhetsim_core::irq::IrqLine;
use rhetsim_core::mem::{MemAttrs, MemTarget};
use rhetsim_core::mem_handle::UnitMemTarget;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::service::{HostMemoryService, MemTargetService, SharedServices};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::{RealizeCtx, RunGate, Unit, UnitCaps, UnitId};
use rhetsim_kit::class::{ComponentClass, ComponentFactory};
use rhetsim_kit::{
    Boundary, BoundaryCapabilities, BoundarySideId, Clock, Component, ComponentBuildCtx,
    ComponentCatalog, DomainClock, DomainPath, DomainPowerState, ExecutionBinding, ExecutionScope,
    PowerAction, PowerGrant, ResolvedExecution, ScopeId, ScopeOrigin, ScopedUnitRegistry,
    TraceSink,
};
use rhetsim_manifest::expanded::{DomainPlan, ExpandedManifest, ExpandedUnit};
use rhetsim_manifest::expander::Expander;
use rhetsim_manifest::manifest::{BootDesc, BusDesc, FidelityRequest, Manifest};
use rhetsim_manifest::validator::Validator;
use rhetsim_manifest::DomainView;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

mod domain;
mod hotplug;
mod pipeline;
mod platform_model;
mod wiring;
pub use hotplug::{HotplugDomainRequest, HotplugDomainRuntime};
pub use platform_model::*;

/// Realizer — 把 Manifest 转换为运行时 Platform
pub struct Realizer {
    /// Authoritative unit/memory class catalog.
    catalog: Arc<ComponentCatalog>,
    /// Deterministic clock injected into component build contexts.
    clock: Option<Clock>,
    /// Optional process-wide timeline injected into component build contexts.
    timeline: Option<TimelineHandle>,
    /// Optional trace sink injected into component build contexts.
    trace_sink: Option<Arc<dyn TraceSink>>,
    /// Explicit `-m` memory override; when set, boot DTB memory nodes are
    /// patched to this size (range-checked) instead of left untouched.
    memory_override: Option<u64>,
}

impl Realizer {
    /// Build a realizer from a component catalog; only catalog classes are
    /// available.
    pub fn with_catalog(catalog: Arc<ComponentCatalog>) -> Self {
        Self {
            catalog,
            clock: None,
            timeline: None,
            trace_sink: None,
            memory_override: None,
        }
    }

    /// Inject a deterministic clock into every component build context.
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Record an explicit memory override for DTB memory-node patching.
    pub fn with_memory_override(mut self, size: Option<u64>) -> Self {
        self.memory_override = size;
        self
    }

    /// Inject the process-wide timeline into every component build context.
    pub fn with_timeline(mut self, timeline: TimelineHandle) -> Self {
        self.timeline = Some(timeline);
        self
    }

    /// Inject a trace sink into every component build context.
    pub fn with_trace_sink(mut self, sink: Arc<dyn TraceSink>) -> Self {
        self.trace_sink = Some(sink);
        self
    }

    fn class(&self, kind: &str) -> Option<&ComponentClass> {
        self.catalog.get(kind).map(|class| class.as_ref())
    }

    fn check_expanded_with_catalog(&self, expanded: &ExpandedManifest) -> RhetResult<()> {
        let validator = Validator::new();
        let report = validator.validate_expanded_with_catalog(expanded, &self.catalog)?;
        if report.is_ok() {
            Ok(())
        } else {
            Err(RhetError::RealizeFailed(report.errors.join("; ")))
        }
    }

    /// 组装平台；相对路径以当前目录为基准（兼容旧调用）。
    pub fn realize(&self, manifest: &Manifest) -> RhetResult<Platform> {
        self.realize_with_dir(manifest, Path::new(""))
    }

    /// 组装平台：内存目标 → Mem 总线 → 其余总线 → 单元 → realize()。
    pub fn realize_with_dir(
        &self,
        manifest: &Manifest,
        manifest_dir: &Path,
    ) -> RhetResult<Platform> {
        let document = self.prepare_author_document(manifest)?;
        RealizePipeline::new(self, &document).realize_platform(manifest_dir, &[])
    }

    /// Realize one child domain using boundary side views already taken by
    /// the boot path.
    ///
    /// The regular child realization reserves booted domains and returns
    /// their views as [`BootBoundaryView`]. The active-child boot machine
    /// hands those views back here so memory targets, buses, IRQ wiring and
    /// `Unit::realize` still run through the generic catalog pipeline.
    pub fn realize_child_domain_with_views(
        &self,
        expanded: &ExpandedManifest,
        path: &DomainPath,
        manifest_dir: &Path,
        views: Vec<BootBoundaryView>,
    ) -> RhetResult<DomainRuntime> {
        if path.is_root() {
            return Err(RhetError::InvalidConfig(
                "realize_child_domain_with_views requires a non-root domain".to_string(),
            ));
        }
        let document = self.prepare_expanded_document(expanded)?;
        RealizePipeline::new(self, &document).realize_single_domain(manifest_dir, Some(path), views)
    }

    /// Realize an expanded manifest, including child domains.
    pub fn realize_expanded(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
    ) -> RhetResult<Platform> {
        let document = self.prepare_expanded_document(expanded)?;
        RealizePipeline::new(self, &document).realize_platform(manifest_dir, &[])
    }

    /// Realize an expanded manifest that was expanded from `author`, keeping
    /// the author context for platform metadata and asset synthesis.
    pub fn realize_expanded_author(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
        author: &Manifest,
    ) -> RhetResult<Platform> {
        let document = self.prepare_expanded_author_document(expanded, author)?;
        RealizePipeline::new(self, &document).realize_platform(manifest_dir, &[])
    }

    /// Realize an expanded manifest while reserving adapter-owned domains
    /// (F1.12).
    ///
    /// Reserved domains are validated, keep their tree position, execution
    /// scope and power metadata, but are not realized here: the adapter
    /// (for DC-1, the x86 PCI host device) owns their runtime. Boundary side
    /// views are still built for non-reserved domains.
    pub fn realize_expanded_reserved(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
        reserved: &[DomainPath],
    ) -> RhetResult<Platform> {
        let document = self.prepare_expanded_document(expanded)?;
        RealizePipeline::new(self, &document).realize_platform(manifest_dir, reserved)
    }

    /// Realize only the root domain for the boot path.
    ///
    /// Firmware boot owns the root execution loop directly, but device
    /// construction still goes through the same catalog/`Realizer` pipeline
    /// as every other document route: memory targets, buses, IRQ wiring and
    /// `Unit::realize` all happen here. Boundary side views and passive child
    /// domains are realized separately by [`Self::realize_child_domains_for_boot`].
    pub fn realize_root_domain(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
    ) -> RhetResult<DomainRuntime> {
        self.realize_root_domain_with_views(expanded, manifest_dir, Vec::new())
    }

    /// Realize the root domain together with its boundary side views.
    ///
    /// The boot path obtains root-side views from boundary planning and hands
    /// them back so the realizer registers, maps, wires and realizes them
    /// through the same generic pipeline as every other unit.
    pub fn realize_root_domain_with_views(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
        views: Vec<BootBoundaryView>,
    ) -> RhetResult<DomainRuntime> {
        let document = self.prepare_expanded_document(expanded)?;
        RealizePipeline::new(self, &document).realize_single_domain(manifest_dir, None, views)
    }

    /// Realize every non-root domain without realizing the root.
    ///
    /// The whole expanded document is validated against this realizer's
    /// catalog first, so Passive domains with executable units and
    /// cross-domain references fail here. Root units are never built; the
    /// boot path owns the root runtime through [`rhetsim_manifest::DomainView`].
    /// Boundary side views in child domains are registered normally; root
    /// side views and the boundary/PowerManager metadata are returned for
    /// the boot machine to install.
    pub fn realize_child_domains(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
    ) -> RhetResult<ChildDomains> {
        self.realize_child_domains_for_boot(expanded, manifest_dir, &[])
    }

    /// Realize child domains while reserving `booted` domains for the boot
    /// machine (F1.9).
    ///
    /// Booted domains are validated but not built. Their child-side boundary
    /// views are taken out of the boundary set and returned in
    /// [`ChildDomains::boot_domains`], so the boot machine can install them
    /// without realizing the domain twice.
    pub fn realize_child_domains_for_boot(
        &self,
        expanded: &ExpandedManifest,
        manifest_dir: &Path,
        booted: &[DomainPath],
    ) -> RhetResult<ChildDomains> {
        let document = self.prepare_expanded_document(expanded)?;
        RealizePipeline::new(self, &document).realize_child_domains_for_boot(manifest_dir, booted)
    }
}
