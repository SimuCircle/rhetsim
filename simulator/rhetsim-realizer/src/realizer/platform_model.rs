//! Realized platform model: buses, domains, boundaries and the
//! `Platform` runtime surface. Extracted from the realizer for size.

use super::*;
use rhetsim_core::irq::{IrqProvider, TimerSource};

pub struct BusSet {
    pub mem_buses: BTreeMap<String, Arc<MemBus>>,
    pub irq_buses: BTreeMap<String, IrqBus>,
    pub data_buses: BTreeMap<String, DataBus>,
    pub sync_buses: BTreeMap<String, SyncBus>,
    pub reset_buses: BTreeMap<String, ResetBus>,
    pub power_buses: BTreeMap<String, PowerBus>,
    pub interconnect_buses: BTreeMap<String, InterconnectBus>,
}

impl BusSet {
    pub fn new() -> Self {
        Self {
            mem_buses: BTreeMap::new(),
            irq_buses: BTreeMap::new(),
            data_buses: BTreeMap::new(),
            sync_buses: BTreeMap::new(),
            reset_buses: BTreeMap::new(),
            power_buses: BTreeMap::new(),
            interconnect_buses: BTreeMap::new(),
        }
    }
}

impl Default for BusSet {
    fn default() -> Self {
        Self::new()
    }
}

/// Shared-device composition binding of an execution domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedDevicesBinding {
    /// Domain that owns the shared devices.
    pub provider: DomainPath,
    /// First guest hart index / bus initiator assigned to this domain within
    /// the shared-device group.
    pub hart_base: u32,
}

/// Runtime state of one domain.
pub struct DomainRuntime {
    /// Domain path.
    pub path: DomainPath,
    /// Parent domain path; `None` for the root domain.
    pub parent: Option<DomainPath>,
    /// Domain-scoped unit registry.
    pub units: ScopedUnitRegistry,
    /// Domain-local buses.
    pub buses: BusSet,
    /// Host-side memory views, keyed by qualified unit id.
    pub host_memory: BTreeMap<String, Arc<dyn HostMemory>>,
    /// Domain-local IRQ router.
    pub irq_router: IrqRouter,
    /// Resolved domain execution binding.
    pub execution: ResolvedExecution,
    /// Per-domain clock reference (`None` for Passive domains).
    pub clock: Option<DomainClock>,
    /// Shared-device provider binding, when this domain shares devices.
    pub shared_devices: Option<SharedDevicesBinding>,
    /// Interrupt providers exposed as views from the shared provider.
    pub shared_providers: Vec<Arc<dyn IrqProvider>>,
    /// Timer sources exposed as views from the shared provider.
    pub shared_timers: Vec<Arc<dyn TimerSource>>,
    /// Realized component metadata.
    pub components: Vec<Component>,
    /// Whether this domain subtree has been unrealized at runtime.
    pub unrealized: bool,
}

/// Runtime state of the non-root domains realized by a boot that only
/// executes the root domain (F1.3 passive-child plumbing).
#[derive(Default)]
pub struct ChildDomains {
    /// Non-root domains in canonical plan order (parents before children).
    pub domains: Vec<DomainRuntime>,
    /// Non-root domains reserved for the boot machine (F1.9).
    pub boot_domains: Vec<ChildBootDomain>,
    /// Platform-wide scope allocation for the expanded document.
    pub scopes: Vec<ExecutionScope>,
    /// Root-side boundary views awaiting installation in the boot machine.
    pub root_views: Vec<BootBoundaryView>,
    /// Boundary runtimes; unarmed until the boot path installs root views.
    pub boundaries: Vec<Box<dyn Boundary>>,
    /// Boundary-owned DMA ports, keyed by port id.
    pub dma_ports: Arc<DmaPortRegistry>,
    /// Power state and authorization metadata for the boot path.
    pub power: PowerManager,
    /// Qualified unit id -> resolved model fidelity.
    pub fidelity: BTreeMap<String, FidelityLevel>,
    /// Qualified unit id -> raw requested fidelity.
    pub requested_fidelity: BTreeMap<String, Option<FidelityRequest>>,
    /// Warnings collected while realizing child domains.
    pub warnings: Vec<String>,
}

impl ChildDomains {
    /// Look up an allocated execution scope.
    pub fn scope(&self, id: ScopeId) -> Option<&ExecutionScope> {
        self.scopes.iter().find(|scope| scope.id() == id)
    }
}

/// One non-root domain whose units are built by the boot machine instead of
/// the generic Realizer (F1.9 active child).
pub struct ChildBootDomain {
    /// Domain path.
    pub path: DomainPath,
    /// Parent domain path.
    pub parent: Option<DomainPath>,
    /// Resolved execution binding, scope and mode.
    pub execution: ResolvedExecution,
    /// Child-side boundary views; the boot machine owns the units.
    pub boundary_views: Vec<BootBoundaryView>,
}

/// Root-side boundary view returned to the boot machine.
#[derive(Clone)]
pub struct BootBoundaryView {
    /// Boundary id.
    pub boundary_id: String,
    /// Side id (A/B).
    pub side: BoundarySideId,
    /// Qualified view unit id.
    pub view_id: UnitId,
    /// Root-side resolved memory bus id (diagnostic).
    pub bus: String,
    /// Window base in the root domain.
    pub window_base: u64,
    /// Window size in bytes.
    pub window_size: u64,
    /// IRQ line on the root controller.
    pub irq: Option<u32>,
    /// Qualified root IRQ sink unit id.
    pub irq_sink: Option<UnitId>,
    /// Shared view unit; a new boot realization reuses the same handle.
    pub unit: Option<Arc<Mutex<Box<dyn Unit>>>>,
}

impl BootBoundaryView {
    pub(crate) fn from_binding(binding: BoundaryViewBinding) -> Self {
        Self {
            boundary_id: binding.boundary_id,
            side: binding.side,
            view_id: binding.view_id,
            bus: binding.bus,
            window_base: binding.window_base,
            window_size: binding.window_size,
            irq: binding.irq,
            irq_sink: binding.irq_sink,
            unit: binding.unit,
        }
    }
}

impl BootBoundaryView {
    pub(crate) fn into_binding(self) -> BoundaryViewBinding {
        BoundaryViewBinding {
            boundary_id: self.boundary_id,
            side: self.side,
            view_id: self.view_id,
            bus: self.bus,
            window_base: self.window_base,
            window_size: self.window_size,
            irq: self.irq,
            irq_sink: self.irq_sink,
            unit: self.unit,
        }
    }
}

/// 运行时平台 — realize 的产物
pub struct Platform {
    pub name: String,
    pub domains: Vec<DomainRuntime>,
    /// Execution scopes allocated at realization time, in id order.
    pub scopes: Vec<ExecutionScope>,
    /// Platform-owned boundaries, in declaration order.
    pub boundaries: Vec<Box<dyn Boundary>>,
    /// Boundary-owned DMA ports, keyed by port id.
    pub dma_ports: Arc<DmaPortRegistry>,
    /// Platform power state and authorization authority.
    pub power: PowerManager,
    pub boot: BootDesc,
    /// Flat author input, or the root-domain projection of a v2 document.
    pub manifest: Manifest,
    /// Full expanded document, including child domains.
    pub expanded: ExpandedManifest,
    /// Unit id -> resolved model fidelity.
    pub fidelity: BTreeMap<String, FidelityLevel>,
    /// Unit id -> raw requested fidelity (preset or level; None = default).
    pub requested_fidelity: BTreeMap<String, Option<FidelityRequest>>,
    /// 未实现或跳过的声明，供 CLI 记录。
    pub warnings: Vec<String>,
    /// Composite-owned domain run gates bound by the realizer.
    pub domain_run_gates: BTreeMap<DomainPath, Arc<dyn RunGate>>,
    /// Domain -> security world derived from the security boundaries.
    pub world_map: BTreeMap<DomainPath, SecurityWorld>,
    /// Type-erased services published during realization (for example PCI
    /// host handles used by hotplug and boot slots).
    pub services: SharedServices,
    /// Index of the validated root domain in `domains`.
    pub(super) root_index: usize,
}

impl Platform {
    /// Root domain.
    ///
    /// Platform constructors validate that a root domain exists, so this
    /// accessor cannot panic on a realized platform.
    pub fn root(&self) -> &DomainRuntime {
        &self.domains[self.root_index]
    }

    /// Mutable root domain.
    pub fn root_mut(&mut self) -> &mut DomainRuntime {
        &mut self.domains[self.root_index]
    }

    /// Fallible root lookup for callers holding an untrusted platform value.
    pub fn try_root(&self) -> RhetResult<&DomainRuntime> {
        self.domains
            .get(self.root_index)
            .ok_or_else(|| RhetError::InvalidConfig("platform has no root domain".into()))
    }

    /// Find a live (not unrealized) domain by path.
    pub fn domain(&self, path: &DomainPath) -> Option<&DomainRuntime> {
        self.domains
            .iter()
            .find(|domain| !domain.unrealized && &domain.path == path)
    }

    /// Resolve a declared domain id (or an explicit canonical path) to the
    /// canonical [`DomainPath`] in this platform.
    pub fn resolve_domain_path(&self, domain: &str) -> Option<DomainPath> {
        let path = DomainPath::new(domain);
        if self.domains.iter().any(|candidate| candidate.path == path) {
            return Some(path);
        }
        self.expanded
            .domain_plan()
            .ok()?
            .into_iter()
            .find(|plan| plan.domain.id == domain)
            .map(|plan| plan.path)
    }

    /// Find a live (not unrealized) domain by path, mutably.
    pub fn domain_mut(&mut self, path: &DomainPath) -> Option<&mut DomainRuntime> {
        self.domains
            .iter_mut()
            .find(|domain| !domain.unrealized && &domain.path == path)
    }

    /// Direct children of a domain, in canonical domain order.
    pub fn children_of<'a>(
        &'a self,
        path: &'a DomainPath,
    ) -> impl Iterator<Item = &'a DomainRuntime> + 'a {
        self.domains
            .iter()
            .filter(move |domain| !domain.unrealized && domain.parent.as_ref() == Some(path))
    }

    /// Allocated execution scopes in id order.
    pub fn scopes(&self) -> &[ExecutionScope] {
        &self.scopes
    }

    /// Platform-owned boundaries in declaration order.
    pub fn boundaries(&self) -> &[Box<dyn Boundary>] {
        &self.boundaries
    }

    /// Look up a boundary by id.
    pub fn boundary(&self, id: &str) -> Option<&dyn Boundary> {
        self.boundaries
            .iter()
            .find(|boundary| boundary.id().as_str() == id)
            .map(|boundary| boundary.as_ref())
    }

    /// Synchronize every boundary to `time_ns` (quantum/step boundary and
    /// before idle time advancement).
    pub fn sync_boundaries(&mut self, time_ns: u64) -> RhetResult<()> {
        for boundary in &mut self.boundaries {
            boundary.sync(time_ns)?;
        }
        Ok(())
    }

    /// Earliest pending boundary event time, if any.
    pub fn next_boundary_event_ns(&self) -> Option<u64> {
        self.boundaries
            .iter()
            .filter_map(|boundary| boundary.next_event_ns())
            .min()
    }

    /// Shared synchronization handles for runtime polling closures.
    pub fn boundary_sync_handles(&self) -> Vec<Arc<dyn rhetsim_kit::BoundarySync>> {
        self.boundaries
            .iter()
            .filter_map(|boundary| boundary.sync_handle())
            .collect()
    }

    /// Boundary-owned evidence records.
    pub fn boundary_evidence(&self) -> Vec<serde_json::Value> {
        self.boundaries
            .iter()
            .filter_map(|boundary| boundary.evidence())
            .collect()
    }

    /// Bind an adapter-owned execution gate to a domain (F1.12).
    pub fn bind_domain_run_gate(&mut self, path: DomainPath, gate: Arc<dyn RunGate>) {
        self.domain_run_gates.insert(path, gate);
    }

    /// Adapter-owned execution gate for a domain, when one was bound.
    pub fn domain_run_gate(&self, path: &DomainPath) -> Option<&Arc<dyn RunGate>> {
        self.domain_run_gates.get(path)
    }

    /// Reset all boundaries: clear shared state and deassert IRQ lines.
    pub fn reset_boundaries(&mut self) -> RhetResult<()> {
        for boundary in &mut self.boundaries {
            boundary.reset()?;
        }
        Ok(())
    }

    /// Current power state of a live domain.
    pub fn power_state(&self, path: &DomainPath) -> Option<DomainPowerState> {
        self.domain(path)?;
        self.power.state(path)
    }

    /// Whether the domain is declared always-on.
    pub fn is_always_on(&self, path: &DomainPath) -> bool {
        self.domain(path).is_some() && self.power.is_always_on(path)
    }

    /// Manifest power grants resolved to runtime domains.
    pub fn power_grants(&self) -> &[PowerGrant] {
        self.power.grants()
    }

    /// All execution scopes owned by a domain: the primary scope plus
    /// component-local scopes whose unit belongs to that domain.
    pub fn scopes_for_domain(&self, path: &DomainPath) -> Vec<ScopeId> {
        let mut scopes = Vec::new();
        let Some(domain) = self.domain(path) else {
            return scopes;
        };
        if let Some(primary) = domain.execution.scope {
            scopes.push(primary);
        }
        for scope in &self.scopes {
            if let ScopeOrigin::Component(unit) = scope.origin() {
                if domain.units.get(unit).is_some() && !scopes.contains(&scope.id()) {
                    scopes.push(scope.id());
                }
            }
        }
        scopes
    }

    /// Request a power action through a boundary side.  The boundary must
    /// advertise `power_control` and the manifest must grant the action.
    pub fn request_power(
        &mut self,
        boundary_id: &str,
        side: BoundarySideId,
        target: &DomainPath,
        action: PowerAction,
    ) -> RhetResult<()> {
        let (id, capabilities) = {
            let boundary = self.boundary(boundary_id).ok_or_else(|| {
                rhetsim_core::error::RhetError::UnitNotFound(format!("boundary '{boundary_id}'"))
            })?;
            (boundary.id().clone(), boundary.capabilities())
        };
        if !capabilities.contains(BoundaryCapabilities::POWER_CONTROL) {
            return Err(rhetsim_core::error::RhetError::PermissionDenied(format!(
                "boundary '{boundary_id}' has no power_control capability"
            )));
        }
        self.power.authorize(&id, side, target, action)?;
        self.apply_power(target, action)
    }

    /// Platform-owned power request (no grant check; always-on still applies).
    pub fn set_power(&mut self, target: &DomainPath, action: PowerAction) -> RhetResult<()> {
        self.apply_power(target, action)
    }

    /// Look up an execution scope by id.
    pub fn scope(&self, id: ScopeId) -> Option<&ExecutionScope> {
        self.scopes
            .get(id as usize)
            .filter(|scope| scope.id() == id)
    }

    /// Mutable execution scope lookup.
    pub fn scope_mut(&mut self, id: ScopeId) -> Option<&mut ExecutionScope> {
        self.scopes
            .get_mut(id as usize)
            .filter(|scope| scope.id() == id)
    }

    /// Primary scope driving a domain; `None` for Passive domains.
    pub fn scope_for_domain(&self, path: &DomainPath) -> Option<&ExecutionScope> {
        self.domain(path)
            .and_then(|domain| domain.execution.scope)
            .and_then(|id| self.scope(id))
    }

    /// Domains whose primary scope is `id`.
    pub fn domains_for_scope<'a>(
        &'a self,
        id: ScopeId,
    ) -> impl Iterator<Item = &'a DomainRuntime> + 'a {
        self.domains
            .iter()
            .filter(move |domain| !domain.unrealized && domain.execution.scope == Some(id))
    }

    /// Effective scope for a unit (component-local scope wins).
    pub fn scope_for_unit(&self, id: &UnitId) -> Option<&ExecutionScope> {
        let domain = self
            .domains
            .iter()
            .find(|domain| !domain.unrealized && domain.units.get(id).is_some())?;
        if let Some(component) = domain
            .components
            .iter()
            .find(|component| &component.id == id)
        {
            return component.execution.scope.and_then(|sid| self.scope(sid));
        }
        domain.execution.scope.and_then(|sid| self.scope(sid))
    }

    /// Start a scope (Created -> Running).
    pub fn start_scope(&mut self, id: ScopeId) -> RhetResult<()> {
        self.scope_mut(id)
            .ok_or_else(|| rhetsim_core::error::RhetError::UnitNotFound(format!("scope {id}")))?
            .start()
    }

    /// Pause a scope (Running -> Paused).
    pub fn pause_scope(&mut self, id: ScopeId) -> RhetResult<()> {
        self.scope_mut(id)
            .ok_or_else(|| rhetsim_core::error::RhetError::UnitNotFound(format!("scope {id}")))?
            .pause()
    }

    /// Resume a scope (Paused -> Running).
    pub fn resume_scope(&mut self, id: ScopeId) -> RhetResult<()> {
        self.scope_mut(id)
            .ok_or_else(|| rhetsim_core::error::RhetError::UnitNotFound(format!("scope {id}")))?
            .resume()
    }

    /// Stop a scope (terminal state; domains are not destroyed).
    pub fn stop_scope(&mut self, id: ScopeId) -> RhetResult<()> {
        self.scope_mut(id)
            .ok_or_else(|| rhetsim_core::error::RhetError::UnitNotFound(format!("scope {id}")))?
            .stop()
    }

    /// Restart a stopped scope (power-on after a power cycle).
    pub fn restart_scope(&mut self, id: ScopeId) -> RhetResult<()> {
        self.scope_mut(id)
            .ok_or_else(|| rhetsim_core::error::RhetError::UnitNotFound(format!("scope {id}")))?
            .restart()
    }

    /// Explicit I9 cascade reset: reset `target` and every descendant
    /// top-down, sharing `PowerAction::Reset` semantics.
    pub fn reset_domain(&mut self, target: &DomainPath) -> RhetResult<()> {
        self.require_live_domain(target)?;
        self.apply_power(target, PowerAction::Reset)
    }

    /// Explicit I9 subtree unrealize: stop bound scopes, unrealize units
    /// top-down and mark `target` plus descendants unrealized.
    ///
    /// Root domain teardown is not a runtime operation and returns
    /// `NotSupported`. Platform-owned boundaries are preserved; composite-owned
    /// boundaries whose owner unit is unrealized are removed.
    pub fn unrealize_domain(&mut self, target: &DomainPath) -> RhetResult<()> {
        if target.is_root() {
            return Err(RhetError::NotSupported(
                "root domain unrealize belongs to platform teardown",
            ));
        }
        self.require_live_domain(target)?;
        let paths = self.subtree_paths(target)?;
        for path in &paths {
            if self
                .domains
                .iter()
                .find(|domain| &domain.path == path)
                .is_some_and(|domain| domain.unrealized)
            {
                return Err(RhetError::InvalidState(format!(
                    "domain '{}' in subtree is already unrealized",
                    path.as_str()
                )));
            }
        }
        self.quiesce_lifecycle_subtree(&paths)?;
        self.execute_unrealize_subtree(&paths)
    }

    /// Resolve the declared wake channel of `target` for a path that needs a
    /// live wake source. This does not add wake runtime behavior.
    pub fn resolve_wake_source(&self, target: &DomainPath) -> RhetResult<String> {
        self.require_live_domain(target)?;
        let plans = self.expanded.domain_plan()?;
        let plan = plans
            .iter()
            .find(|plan| &plan.path == target)
            .ok_or_else(|| RhetError::UnitNotFound(format!("domain '{}'", target.as_str())))?;
        for source in &plan.domain.wake {
            let Some(channel) = source.channel.as_deref() else {
                continue;
            };
            if let Some(boundary) = self.boundaries.iter().find(|boundary| {
                boundary.id().as_str() == channel
                    && boundary.kind() == rhetsim_kit::BoundaryKind::Channel
                    && boundary.state() == rhetsim_kit::BoundaryState::Armed
            }) {
                return Ok(boundary.id().as_str().to_string());
            }
        }
        Err(RhetError::NoWakeSource(format!(
            "domain '{}' has no usable wake channel",
            target.as_str()
        )))
    }

    fn require_live_domain(&self, target: &DomainPath) -> RhetResult<()> {
        match self.domains.iter().find(|domain| &domain.path == target) {
            None => Err(RhetError::UnitNotFound(format!(
                "domain '{}'",
                target.as_str()
            ))),
            Some(domain) if domain.unrealized => Err(RhetError::InvalidState(format!(
                "domain '{}' has been unrealized",
                target.as_str()
            ))),
            Some(_) => Ok(()),
        }
    }

    /// Subtree paths in canonical DomainPlan order (parents before children).
    fn subtree_paths(&self, target: &DomainPath) -> RhetResult<Vec<DomainPath>> {
        if !self.domains.iter().any(|domain| &domain.path == target) {
            return Err(RhetError::UnitNotFound(format!(
                "domain '{}'",
                target.as_str()
            )));
        }
        let mut paths = Vec::new();
        for domain in &self.domains {
            let mut current = Some(&domain.path);
            while let Some(path) = current {
                if path == target {
                    paths.push(domain.path.clone());
                    break;
                }
                if path.is_root() {
                    break;
                }
                current = self
                    .domains
                    .iter()
                    .find(|candidate| &candidate.path == path)
                    .and_then(|candidate| candidate.parent.as_ref());
            }
        }
        Ok(paths)
    }

    /// Quiesce every unit and boundary touching `paths`, mapping Pending/Busy
    /// quiesce statuses and boundary Busy faults to `InFlight`.
    fn quiesce_lifecycle_subtree(&mut self, paths: &[DomainPath]) -> RhetResult<()> {
        // Ask units first: a Pending/Busy unit must reject the lifecycle
        // operation with `InFlight` before any boundary leaves Armed.
        for path in paths {
            let Some(domain) = self.domains.iter().find(|domain| &domain.path == path) else {
                continue;
            };
            for id in domain.units.all_ids() {
                let Some(unit) = domain.units.get(&id) else {
                    continue;
                };
                let status = unit.lock_or_recover().quiesce();
                if status != rhetsim_core::unit::QuiesceStatus::Ready {
                    return Err(RhetError::InFlight(format!(
                        "domain '{}': unit '{}' quiesce status is {}",
                        path.as_str(),
                        id,
                        status.name()
                    )));
                }
            }
        }
        for boundary in &mut self.boundaries {
            let touches = boundary
                .sides()
                .iter()
                .any(|side| paths.iter().any(|path| path == &side.domain));
            if !touches || boundary.state() != rhetsim_kit::BoundaryState::Armed {
                continue;
            }
            let id = boundary.id().as_str().to_string();
            if let Err(error) = boundary.quiesce() {
                return Err(match error {
                    RhetError::Busy(message) => {
                        RhetError::InFlight(format!("boundary '{id}' quiesce busy: {message}"))
                    }
                    RhetError::InFlight(message) => {
                        RhetError::InFlight(format!("boundary '{id}': {message}"))
                    }
                    other => other,
                });
            }
        }
        Ok(())
    }

    fn execute_reset_subtree(
        &mut self,
        target: &DomainPath,
        paths: &[DomainPath],
    ) -> RhetResult<()> {
        let mut boundary_done = vec![false; self.boundaries.len()];
        let mut gates_to_resume = Vec::new();
        let mut scopes_done = std::collections::HashSet::new();
        let mut first_error = None;
        for path in paths {
            let reset_scope =
                path == target || self.power.state(path) == Some(DomainPowerState::On);
            let gate = self.domain_run_gates.get(path).cloned();
            if reset_scope {
                if let Some(gate) = &gate {
                    gate.request_reset();
                    gates_to_resume.push(path.clone());
                }
            }
            for index in 0..self.boundaries.len() {
                if boundary_done[index] {
                    continue;
                }
                let touches = self.boundaries[index]
                    .sides()
                    .iter()
                    .any(|side| &side.domain == path);
                if !touches {
                    continue;
                }
                boundary_done[index] = true;
                let boundary = &mut self.boundaries[index];
                if let Err(error) = boundary.reset().and_then(|_| boundary.arm()) {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
            if let Some(domain) = self.domains.iter_mut().find(|domain| &domain.path == path) {
                for id in domain.units.all_ids() {
                    let Some(unit) = domain.units.get(&id) else {
                        continue;
                    };
                    let mut guard = unit.lock_or_recover();
                    if !guard.reset_on_domain_lifecycle() {
                        continue;
                    }
                    if let Err(error) = guard.reset() {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
            }
            if reset_scope {
                let scope_ids = self.scopes_for_domain(path);
                for scope in scope_ids {
                    if !scopes_done.insert(scope) {
                        continue;
                    }
                    if let Err(error) = crate::power_runtime::apply_scope_power(
                        &mut self.scopes,
                        scope,
                        PowerAction::Reset,
                    ) {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
            }
        }
        for path in gates_to_resume {
            if let Some(gate) = self.domain_run_gates.get(&path) {
                gate.resume();
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn execute_unrealize_subtree(&mut self, paths: &[DomainPath]) -> RhetResult<()> {
        for path in paths {
            let scope_ids = self.scopes_for_domain(path);
            for id in scope_ids {
                if let Some(scope) = self.scope(id) {
                    if scope.state() != rhetsim_kit::ExecutionScopeState::Stopped {
                        scope.stop()?;
                    }
                }
            }
            if let Some(gate) = self.domain_run_gates.get(path) {
                gate.quiesce();
            }
        }
        let mut first_error = None;
        for path in paths {
            let Some(domain) = self.domains.iter_mut().find(|domain| &domain.path == path) else {
                continue;
            };
            for id in domain.units.all_ids() {
                let Some(unit) = domain.units.get(&id) else {
                    continue;
                };
                let result = {
                    let mut guard = unit.lock_or_recover();
                    guard.unrealize()
                };
                if let Err(error) = result {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        let mut remove_ids = Vec::new();
        for boundary in &self.boundaries {
            let Some(desc) = self.expanded.boundary(boundary.id().as_str()) else {
                continue;
            };
            if !desc.owner.is_composite() {
                continue;
            }
            let Some(owner) = desc.owner_unit.as_deref() else {
                continue;
            };
            let owned_by_subtree = paths.iter().any(|path| {
                self.domains
                    .iter()
                    .find(|domain| &domain.path == path)
                    .is_some_and(|domain| domain.units.get(&path.qualify(owner)).is_some())
            });
            if owned_by_subtree {
                remove_ids.push(boundary.id().as_str().to_string());
            }
        }
        self.boundaries
            .retain(|boundary| !remove_ids.iter().any(|id| id == boundary.id().as_str()));
        for path in paths {
            if let Some(domain) = self.domains.iter_mut().find(|domain| &domain.path == path) {
                domain.unrealized = true;
            }
            self.power.remove_domain(path);
        }
        Ok(())
    }

    /// Apply a power action: validate the transition, reset boundaries when
    /// requested, update every scope owned by the domain and commit the state.
    fn apply_power(&mut self, target: &DomainPath, action: PowerAction) -> RhetResult<()> {
        if self.domain(target).is_none() {
            return Err(rhetsim_core::error::RhetError::UnitNotFound(format!(
                "domain '{}'",
                target.as_str()
            )));
        }
        if action == PowerAction::Reset {
            let paths = self.subtree_paths(target)?;
            for path in &paths {
                if self
                    .domains
                    .iter()
                    .find(|domain| &domain.path == path)
                    .is_some_and(|domain| domain.unrealized)
                {
                    return Err(RhetError::InvalidState(format!(
                        "domain '{}' in reset subtree is unrealized",
                        path.as_str()
                    )));
                }
            }
            self.power.validate(target, action)?;
            self.quiesce_lifecycle_subtree(&paths)?;
            let transition = self.power.begin(target, action)?;
            let result = self.execute_reset_subtree(target, &paths);
            self.power.finish(&transition, result.is_ok());
            self.publish_power_states();
            return result;
        }
        if let Some(primary) = self
            .domain(target)
            .and_then(|domain| domain.execution.scope)
        {
            if let Some(scope) = self.scope(primary) {
                if scope.domains() != std::slice::from_ref(target) {
                    return Err(rhetsim_core::error::RhetError::NotSupported(
                        "power transitions on a shared execution scope",
                    ));
                }
            }
        }

        let transition = self.power.begin(target, action)?;
        let gate = self.domain_run_gates.get(target).cloned();
        if let Some(gate) = &gate {
            match action {
                PowerAction::Off => gate.quiesce(),
                PowerAction::Suspend => gate.suspend(),
                PowerAction::Reset => gate.request_reset(),
                PowerAction::On | PowerAction::Resume => {}
            }
        }
        let result = (|| {
            for scope in self.scopes_for_domain(target) {
                crate::power_runtime::apply_scope_power(&mut self.scopes, scope, action)?;
            }
            if let Some(gate) = &gate {
                if matches!(action, PowerAction::On | PowerAction::Resume) {
                    gate.resume();
                }
            }
            Ok(())
        })();
        self.power.finish(&transition, result.is_ok());
        self.publish_power_states();
        result
    }

    /// Publish every boundary side's peer-domain power state.
    pub(crate) fn publish_power_states(&mut self) {
        for boundary in &mut self.boundaries {
            if boundary.kind() != rhetsim_kit::BoundaryKind::ExternalDomain
                && !boundary
                    .capabilities()
                    .contains(BoundaryCapabilities::POWER_CONTROL)
            {
                continue;
            }
            let peers = {
                let sides = boundary.sides();
                [sides[0].domain.clone(), sides[1].domain.clone()]
            };
            for side in [BoundarySideId::A, BoundarySideId::B] {
                let peer = &peers[side.peer().index()];
                if let Some(state) = self.power.state(peer) {
                    if let Some(ops) = boundary.power_ops() {
                        let _ = ops.set_power_state(side, state);
                    }
                }
            }
        }
    }

    /// Root unit registry (compatibility accessor).
    pub fn unit_reg(&self) -> &UnitRegistry {
        self.root().units.inner()
    }

    /// Root bus set (compatibility accessor).
    pub fn buses(&self) -> &BusSet {
        &self.root().buses
    }

    /// Root IRQ router (compatibility accessor).
    pub fn irq_router(&self) -> &IrqRouter {
        &self.root().irq_router
    }

    /// Find a unit in any live domain.
    pub fn unit(&self, id: &UnitId) -> Option<Arc<Mutex<Box<dyn Unit>>>> {
        self.domains
            .iter()
            .filter(|domain| !domain.unrealized)
            .find_map(|domain| domain.units.get(id))
    }

    /// Find a host memory view by qualified id in any live domain.
    pub fn host_memory(&self, id: &str) -> Option<Arc<dyn HostMemory>> {
        self.domains
            .iter()
            .filter(|domain| !domain.unrealized)
            .find_map(|domain| domain.host_memory.get(id).cloned())
    }

    /// All units across live domains, in domain order.
    pub fn all_units(&self) -> Vec<Arc<Mutex<Box<dyn Unit>>>> {
        self.domains
            .iter()
            .filter(|domain| !domain.unrealized)
            .flat_map(|domain| domain.units.inner().all_units())
            .collect()
    }

    /// All executable units across live domains.
    pub fn executable_units(&self) -> Vec<Arc<Mutex<Box<dyn Unit>>>> {
        self.domains
            .iter()
            .filter(|domain| !domain.unrealized)
            .flat_map(|domain| domain.units.inner().executable_units())
            .collect()
    }
}

/// Resolved shared-device composition for an expanded manifest.
#[derive(Debug, Default, Clone)]
pub(crate) struct SharedPlan {
    providers: HashMap<DomainPath, DomainPath>,
    hart_bases: HashMap<DomainPath, u32>,
    initiator_ids: HashMap<String, u32>,
}

impl SharedPlan {
    pub(crate) fn build(plans: &[DomainPlan<'_>], catalog: &ComponentCatalog) -> RhetResult<Self> {
        let mut providers = HashMap::new();
        for plan in plans {
            let Some(shared) = &plan.domain.shared_devices else {
                continue;
            };
            let mut current = plan.parent.clone();
            let mut found = None;
            while let Some(parent) = current {
                let Some(candidate) = plans.iter().find(|candidate| candidate.path == parent)
                else {
                    break;
                };
                if candidate.domain.id == shared.domain || candidate.path.as_str() == shared.domain
                {
                    found = Some(candidate.path.clone());
                    break;
                }
                current = candidate.parent.clone();
            }
            let provider = found.ok_or_else(|| {
                rhetsim_core::error::RhetError::InvalidConfig(format!(
                    "domain '{}': shared_devices domain '{}' must be an ancestor domain",
                    plan.path.as_str(),
                    shared.domain
                ))
            })?;
            providers.insert(plan.path.clone(), provider);
        }
        fn ultimate(path: &DomainPath, providers: &HashMap<DomainPath, DomainPath>) -> DomainPath {
            let mut current = path.clone();
            let mut seen = std::collections::HashSet::new();
            while let Some(provider) = providers.get(&current) {
                if !seen.insert(current.clone()) {
                    break;
                }
                current = provider.clone();
            }
            current
        }
        let mut next: HashMap<DomainPath, u32> = HashMap::new();
        let mut hart_bases = HashMap::new();
        for plan in plans {
            let group = ultimate(&plan.path, &providers);
            let base = next.get(&group).copied().unwrap_or(0);
            hart_bases.insert(plan.path.clone(), base);
            let executable = plan
                .domain
                .units
                .iter()
                .filter(|unit| {
                    catalog
                        .get(&unit.kind)
                        .is_some_and(|class| class.caps.contains(UnitCaps::EXECUTABLE))
                })
                .count() as u32;
            next.insert(group, base.saturating_add(executable));
        }
        // Assign deterministic initiator ids: executable units keep their
        // guest hart ids, non-executable units use a disjoint high-id range.
        let mut initiator_ids = HashMap::new();
        let mut per_domain_exec: HashMap<DomainPath, u32> = HashMap::new();
        let mut next_device_id: u32 = 0x8000_0000;
        for plan in plans {
            let base = hart_bases.get(&plan.path).copied().unwrap_or(0);
            for unit in &plan.domain.units {
                let qualified = plan.path.qualify(&unit.id).to_string();
                let executable = catalog
                    .get(&unit.kind)
                    .is_some_and(|class| class.caps.contains(UnitCaps::EXECUTABLE));
                let id = if executable {
                    let ordinal = per_domain_exec.entry(plan.path.clone()).or_insert(0);
                    let id = base.saturating_add(*ordinal);
                    *ordinal = ordinal.saturating_add(1);
                    id
                } else {
                    let id = next_device_id;
                    next_device_id = next_device_id.checked_add(1).ok_or_else(|| {
                        rhetsim_core::error::RhetError::InvalidConfig(
                            "unit initiator id space exhausted".to_string(),
                        )
                    })?;
                    id
                };
                initiator_ids.insert(qualified, id);
            }
        }
        Ok(Self {
            providers,
            hart_bases,
            initiator_ids,
        })
    }

    pub(crate) fn provider(&self, path: &DomainPath) -> Option<&DomainPath> {
        self.providers.get(path)
    }

    /// Deterministic bus initiator id for a qualified unit id.
    pub(crate) fn initiator_id(&self, qualified: &str) -> Option<u32> {
        self.initiator_ids.get(qualified).copied()
    }

    pub(crate) fn hart_base(&self, path: &DomainPath) -> u32 {
        self.hart_bases.get(path).copied().unwrap_or(0)
    }
}

pub(crate) fn resolve_domain_clock(
    plan: &DomainPlan<'_>,
    scope_plan: &ScopePlan,
) -> Option<DomainClock> {
    let scope_id = scope_plan.domain_scope(&plan.path)?;
    let scope = scope_plan.scope(scope_id)?;
    let scope_clock = scope
        .clock()
        .unwrap_or(rhetsim_core::time::ClockDomain::Sim);
    let desc = plan.domain.clock.as_ref();
    Some(match desc {
        Some(clock) => DomainClock::new(
            scope_clock,
            clock.ratio_num,
            clock.ratio_den,
            clock.frequency_hz,
        ),
        None => DomainClock::new(scope_clock, 1, 1, None),
    })
}

pub(crate) fn shared_timer_sources(provider: &DomainRuntime) -> Vec<Arc<dyn TimerSource>> {
    provider
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| provider.units.get(&id))
        .filter_map(|unit| {
            unit.lock_or_recover()
                .capability_owned::<rhetsim_kit::unit::TimerSourceCapability>()
        })
        .collect()
}

pub(crate) fn shared_irq_providers(provider: &DomainRuntime) -> Vec<Arc<dyn IrqProvider>> {
    provider
        .units
        .all_ids()
        .into_iter()
        .filter_map(|id| provider.units.get(&id))
        .filter_map(|unit| {
            unit.lock_or_recover()
                .capability_owned::<rhetsim_kit::unit::IrqProviderCapability>()
        })
        .collect()
}

pub(crate) fn copy_shared_mappings(provider: &DomainRuntime, dest: &mut MemBus) -> RhetResult<()> {
    let mut buses: Vec<&Arc<MemBus>> = provider.buses.mem_buses.values().collect();
    buses.sort_by(|left, right| left.id.cmp(&right.id));
    for bus in buses {
        bus.copy_static_mappings_into(dest).map_err(|error| {
            rhetsim_core::error::RhetError::RealizeFailed(format!(
                "shared-device memory view '{}': {error}",
                bus.id
            ))
        })?;
    }
    Ok(())
}
