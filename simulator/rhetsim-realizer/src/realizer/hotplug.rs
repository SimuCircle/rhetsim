//! Realization of one dynamic H2 child domain from a manifest domain template.

use super::domain::{DomainRealizeContext, DomainRealizeOutputs};
use super::*;
use crate::boundary_channel::{ChannelBoundary, ChannelBuild};
use crate::boundary_plan::BoundaryViewBinding;
use crate::scope_plan::plan_hotplug_domain;
use rhetsim_core::unit::SlotBinding;
use rhetsim_kit::{BoundaryId, BoundarySide, ExecutionScopeKind};
use rhetsim_manifest::expanded::{DomainDesc, DomainTemplateDesc, ReadyGateDesc};
use rhetsim_manifest::manifest::BusDesc as ManifestBusDesc;

/// Input for realizing a hotplug child domain.
pub struct HotplugDomainRequest<'a> {
    /// Child-domain path (a single root-child segment).
    pub path: DomainPath,
    /// Manifest domain template to instantiate.
    pub template: &'a DomainTemplateDesc,
    /// Platform manifest directory for child boot assets.
    pub manifest_dir: &'a Path,
    /// Scope id held by the container for this child domain.
    pub scope_id: ScopeId,
    /// Shared platform services visible to the child domain.
    pub services: &'a SharedServices,
    /// Fixed slot resources passed to slot-capable child units.
    pub binding: SlotBinding,
}

/// Realized H2 child domain owned by a slot container.
pub struct HotplugDomainRuntime {
    /// Realized child-domain runtime.
    pub domain: DomainRuntime,
    /// Execution scope allocated for the child domain.
    pub scope: Option<ExecutionScope>,
    /// Platform-owned ready Channel boundary (host side is not guest-mapped).
    pub ready_boundary: ChannelBoundary,
}

impl Realizer {
    /// Realize one H2 child domain from a domain template.
    ///
    /// The template is instantiated as a root child. Its ready Channel is
    /// created as a platform-owned boundary; only the child-side view is
    /// realized and mapped into the child domain, never into the root guest
    /// address space.
    pub fn realize_hotplug_domain(
        &self,
        request: HotplugDomainRequest<'_>,
    ) -> RhetResult<HotplugDomainRuntime> {
        let child_id = request.path.as_str().to_string();
        if child_id.is_empty() || child_id == "root" || child_id.contains('.') {
            return Err(RhetError::InvalidConfig(format!(
                "hotplug child domain path '{}' must be a single non-root segment",
                child_id
            )));
        }
        let template = request.template;
        let root = DomainDesc {
            id: "root".to_string(),
            parent: None,
            execution: ExecutionBinding::Inherit,
            always_on: false,
            initial_power: DomainPowerState::On,
            wake: Vec::new(),
            boot: None,
            units: Vec::new(),
            buses: Vec::new(),
            shared_devices: None,
            clock: None,
        };
        let child = DomainDesc {
            id: child_id.clone(),
            parent: Some("root".to_string()),
            execution: match template.execution {
                ExecutionBinding::Inherit => {
                    ExecutionBinding::Local(ExecutionScopeKind::Deterministic)
                }
                other => other,
            },
            always_on: false,
            initial_power: template.initial_power,
            wake: Vec::new(),
            boot: template.boot.clone(),
            units: template.units.clone(),
            buses: template.buses.clone(),
            shared_devices: None,
            clock: template.clock.clone(),
        };
        let synthetic = ExpandedManifest {
            schema_version: rhetsim_manifest::expanded::EXPANDED_SCHEMA_VERSION,
            name: format!("hotplug-domain-{}", request.path.as_str()),
            boot: BootDesc::default(),
            domains: vec![root, child],
            boundaries: Vec::new(),
            power_grants: Vec::new(),
            profile: None,
            slots: Vec::new(),
            slot_templates: Vec::new(),
            domain_templates: Vec::new(),
        };
        let plans = synthetic.domain_plan()?;
        let plan = plans
            .iter()
            .find(|plan| plan.path == request.path)
            .ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "hotplug template '{}' has no child domain '{}'",
                    template.id,
                    request.path.as_str()
                ))
            })?;
        let (scope_plan, scope) = plan_hotplug_domain(
            template,
            &request.path,
            self.catalog.as_ref(),
            request.scope_id,
        )?;
        let shared_plan = SharedPlan::build(&plans, &self.catalog)?;
        let mut world_map = BTreeMap::new();
        world_map.insert(DomainPath::root(), SecurityWorld::Normal);
        world_map.insert(request.path.clone(), SecurityWorld::Normal);

        let ready: &ReadyGateDesc = &template.ready;
        let mem_bus = template
            .buses
            .iter()
            .find_map(|bus| match bus {
                ManifestBusDesc::Mem { id, .. } => Some(id.clone()),
                _ => None,
            })
            .ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "domain template '{}' requires a memory bus for the ready channel",
                    template.id
                ))
            })?;
        let boundary_id = format!("{}.{}", request.path.as_str(), ready.boundary);
        let view_id = request.path.qualify(&ready.boundary);
        let side_a = BoundarySide {
            id: rhetsim_kit::BoundarySideId::A,
            domain: DomainPath::root(),
            view: Some(UnitId::new(format!("{boundary_id}.host"))),
            window_base: ready.window_base,
            window_size: ready.window_size,
            irq: None,
            irq_sink: None,
        };
        let side_b = BoundarySide {
            id: rhetsim_kit::BoundarySideId::B,
            domain: request.path.clone(),
            view: Some(view_id.clone()),
            window_base: ready.window_base,
            window_size: ready.window_size,
            irq: None,
            irq_sink: None,
        };
        let ChannelBuild {
            mut boundary,
            views: [root_view, child_view],
        } = ChannelBoundary::build(BoundaryId::new(boundary_id.clone()), [side_a, side_b])?;
        boundary.arm()?;
        // The root-side view is platform-owned and deliberately never mapped
        // into the guest address space.
        drop(root_view);
        let view_binding = BoundaryViewBinding {
            boundary_id,
            side: rhetsim_kit::BoundarySideId::B,
            view_id,
            bus: mem_bus,
            window_base: ready.window_base,
            window_size: ready.window_size,
            irq: None,
            irq_sink: None,
            unit: Some(Arc::new(Mutex::new(child_view))),
        };

        let mut fidelity = BTreeMap::new();
        let mut requested_fidelity = BTreeMap::new();
        let mut warnings = Vec::new();
        let mut boundary_set = BoundarySet::default();
        let ctx = DomainRealizeContext {
            expanded: &synthetic,
            manifest_dir: request.manifest_dir,
            scope_plan: &scope_plan,
            services: request.services,
            shared_plan: &shared_plan,
            world_map: &world_map,
            slot_binding: Some(request.binding),
        };
        let mut out = DomainRealizeOutputs {
            fidelity: &mut fidelity,
            requested_fidelity: &mut requested_fidelity,
            warnings: &mut warnings,
            boundary_set: &mut boundary_set,
        };
        let domain = self.realize_domain_with_bindings(
            plan,
            plan.domain.boot.as_ref(),
            &ctx,
            &mut out,
            vec![view_binding],
            &[],
        )?;
        let function_id = request.path.qualify(&template.pcie_function);
        if domain.units.get(&function_id).is_none() {
            return Err(RhetError::RealizeFailed(format!(
                "domain template '{}' pcie_function unit '{}' was not realized",
                template.id, function_id
            )));
        }
        Ok(HotplugDomainRuntime {
            domain,
            scope,
            ready_boundary: boundary,
        })
    }
}
