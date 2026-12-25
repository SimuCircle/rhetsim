//! H2 child-domain slot container.

use rhetsim_core::error::{OrchestrationError, RhetResult};
use rhetsim_core::service::SharedServices;
use rhetsim_core::slot::SlotSpec;
use rhetsim_core::sync::{MutexExt, RwLockExt};
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::{
    BootSide, HostPollCapability, QuiesceStatus, SlotBinding, SlotEndpointCapability, Unit,
    UnitPowerState,
};
use rhetsim_hotplug::{HotplugContainer, ReadyGate, ReadyPoll, SlotRealizeEnv};
use rhetsim_kit::{
    Boundary, BoundaryProbe, BoundarySideId, Clock, DomainPath, ScopeId, SharedCatalog,
};
use rhetsim_manifest::expanded::DomainTemplateDesc;
use rhetsim_realizer::{HotplugDomainRequest, HotplugDomainRuntime, Realizer};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn slot_binding(spec: &SlotSpec) -> SlotBinding {
    SlotBinding {
        bdf: spec.bdf.map(|bdf| (bdf.bus, bdf.device, bdf.function)),
        intx: spec.intx,
        window: spec.window.map(|window| (window.base, window.size)),
        guest_requests: spec.guest_requests,
    }
}

fn child_domain_path(slot_id: &str) -> DomainPath {
    let sanitized: String = slot_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('_');
    let name = if sanitized.is_empty() {
        "slot".to_string()
    } else {
        format!("hotplug_{sanitized}")
    };
    DomainPath::new(name)
}

fn slot_scope_id(slot_id: &str) -> ScopeId {
    let mut hash: u32 = 2_166_136_261;
    for byte in slot_id.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    0x8000_0000 | (hash & 0x7fff_ffff)
}

/// H2 slot container: owns one dynamic child domain realizing a domain
/// template, with a platform-owned ready Channel boundary.
pub(super) struct DomainSlotContainer {
    slot_id: String,
    template: DomainTemplateDesc,
    catalog: SharedCatalog,
    manifest_dir: PathBuf,
    clock: Clock,
    timeline: Option<TimelineHandle>,
    services: SharedServices,
    domain_path: DomainPath,
    scope_id: ScopeId,
    runtime: Option<HotplugDomainRuntime>,
    ready_gate: Option<ReadyGate>,
    function_unit: Option<Arc<Mutex<Box<dyn Unit>>>>,
    attached: bool,
    child_kind: String,
    power_state: UnitPowerState,
    owned_service_keys: Vec<String>,
}

impl DomainSlotContainer {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        slot_id: String,
        template: DomainTemplateDesc,
        catalog: SharedCatalog,
        manifest_dir: PathBuf,
        clock: Clock,
        timeline: Option<TimelineHandle>,
        services: SharedServices,
    ) -> Self {
        let domain_path = child_domain_path(&slot_id);
        let scope_id = slot_scope_id(&slot_id);
        let child_kind = format!("domain:{}", template.id);
        Self {
            slot_id,
            template,
            catalog,
            manifest_dir,
            clock,
            timeline,
            services,
            domain_path,
            scope_id,
            runtime: None,
            ready_gate: None,
            function_unit: None,
            attached: false,
            child_kind,
            power_state: UnitPowerState::Off,
            owned_service_keys: Vec::new(),
        }
    }

    fn release_owned_services(&mut self) {
        for key in self.owned_service_keys.drain(..) {
            let _ = self.services.remove(&key);
        }
    }

    fn cleanup_new_services(&self, before: &std::collections::BTreeSet<String>) {
        for key in self.services.keys() {
            if !before.contains(&key) {
                let _ = self.services.remove(&key);
            }
        }
    }

    fn ready_poll(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<ReadyPoll, OrchestrationError> {
        let _ = spec;
        let _ = env;
        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| OrchestrationError::invalid_state("H2 child domain is not realized"))?;
        for id in runtime.domain.units.all_ids() {
            let Some(unit) = runtime.domain.units.get(&id) else {
                continue;
            };
            let guard = unit.lock_or_recover();
            if let Some(poll) = guard.capability::<HostPollCapability>() {
                poll.poll_host();
            }
        }
        let gate = self
            .ready_gate
            .as_mut()
            .ok_or_else(|| OrchestrationError::invalid_state("H2 ready gate missing"))?;
        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| OrchestrationError::invalid_state("H2 child domain is not realized"))?;
        let side = match self.template.ready.side {
            BootSide::A => BoundarySideId::A,
            BootSide::B => BoundarySideId::B,
        };
        let boundary = &runtime.ready_boundary;
        gate.poll(|register| {
            let probe = BoundaryProbe::DataRegister { index: register };
            match boundary.probe_ops() {
                Some(ops) => ops
                    .probe(side, &probe)
                    .map_err(|error| OrchestrationError::hotplug(error.to_string())),
                None => Err(OrchestrationError::invalid_state("boundary probe")),
            }
        })
    }

    fn with_function_endpoint<T>(
        &self,
        spec: &SlotSpec,
        f: impl FnOnce(&mut dyn rhetsim_core::unit::SlotEndpoint, &SlotBinding) -> RhetResult<T>,
    ) -> Result<T, OrchestrationError> {
        let unit = self.function_unit.as_ref().ok_or_else(|| {
            OrchestrationError::hotplug(format!("slot '{}': H2 function unit missing", spec.id))
        })?;
        let binding = slot_binding(spec);
        let mut guard = unit.lock_or_recover();
        let endpoint = guard
            .capability_mut::<SlotEndpointCapability>()
            .ok_or_else(|| {
                OrchestrationError::hotplug(format!(
                    "slot '{}': H2 pcie_function unit is not a SlotEndpoint",
                    spec.id
                ))
            })?;
        f(endpoint, &binding).map_err(|error| OrchestrationError::hotplug(error.to_string()))
    }
}

impl HotplugContainer for DomainSlotContainer {
    fn realize(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        let _ = env;
        let catalog = Arc::new(self.catalog.read_or_recover().clone());
        let mut realizer = Realizer::with_catalog(catalog);
        realizer = realizer.with_clock(self.clock.clone());
        if let Some(timeline) = self.timeline.clone() {
            realizer = realizer.with_timeline(timeline);
        }
        let before: std::collections::BTreeSet<String> = self.services.keys().into_iter().collect();
        let runtime = match realizer.realize_hotplug_domain(HotplugDomainRequest {
            path: self.domain_path.clone(),
            template: &self.template,
            manifest_dir: &self.manifest_dir,
            scope_id: self.scope_id,
            services: &self.services,
            binding: slot_binding(spec),
        }) {
            Ok(runtime) => runtime,
            Err(error) => {
                self.cleanup_new_services(&before);
                return Err(OrchestrationError::hotplug(error.to_string()));
            }
        };
        let added_keys: Vec<String> = self
            .services
            .keys()
            .into_iter()
            .filter(|key| !before.contains(key))
            .collect();
        let mut runtime = runtime;
        self.owned_service_keys = added_keys;
        let function_id = self.domain_path.qualify(&self.template.pcie_function);
        let function_unit = runtime.domain.units.get(&function_id).ok_or_else(|| {
            format!(
                "slot '{}': H2 function unit '{}' was not realized",
                self.slot_id, function_id
            )
        })?;
        {
            let mut guard = function_unit.lock_or_recover();
            if guard.capability_mut::<SlotEndpointCapability>().is_none() {
                return Err(OrchestrationError::hotplug(format!(
                    "slot '{}': H2 function unit '{}' is not a SlotEndpoint",
                    self.slot_id, function_id
                )));
            }
        }
        runtime
            .ready_boundary
            .reset()
            .map_err(|error| format!("slot '{}': ready reset failed: {error}", self.slot_id))?;
        let mut gate = ReadyGate::new(
            self.template.ready.register,
            self.template.ready.value,
            self.template.ready.timeout_steps,
        );
        gate.arm();
        self.ready_gate = Some(gate);
        self.function_unit = Some(function_unit);
        self.runtime = Some(runtime);
        Ok(())
    }

    fn poll_ready(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<ReadyPoll, OrchestrationError> {
        self.ready_poll(spec, env)
    }

    fn attach(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        if self.attached {
            return Ok(());
        }
        let host = env
            .host
            .as_deref_mut()
            .ok_or_else(|| format!("slot '{}': no PCI host", spec.id))?;
        // Mark attached before calling so a partial attach failure is rolled
        // back by the endpoint detach path below.
        self.attached = true;
        match self.with_function_endpoint(spec, |endpoint, binding| endpoint.attach(host, binding))
        {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = self.with_function_endpoint(spec, |endpoint, binding| {
                    endpoint.detach(host, binding)
                });
                self.attached = false;
                Err(error)
            }
        }
    }

    fn power(
        &mut self,
        spec: &SlotSpec,
        on: bool,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        let unit = self
            .function_unit
            .as_ref()
            .ok_or_else(|| format!("slot '{}': H2 function unit missing", spec.id))?
            .clone();
        let host = env
            .host
            .as_deref_mut()
            .ok_or_else(|| format!("slot '{}': no PCI host", spec.id))?;
        let previous = self.power_state;
        let state = if on {
            UnitPowerState::On
        } else {
            UnitPowerState::Off
        };
        {
            let mut guard = unit.lock_or_recover();
            guard
                .set_power(state)
                .map_err(|error| format!("slot '{}' power: {error}", spec.id))?;
        }
        let binding = slot_binding(spec);
        let endpoint_result = {
            let mut guard = unit.lock_or_recover();
            match guard.capability_mut::<SlotEndpointCapability>() {
                Some(endpoint) => endpoint.set_power(host, &binding, on),
                None => Err(rhetsim_core::error::RhetError::InvalidState(format!(
                    "slot '{}': H2 function unit is not a SlotEndpoint",
                    spec.id
                ))),
            }
        };
        if let Err(error) = endpoint_result {
            {
                let mut guard = unit.lock_or_recover();
                let _ = guard.set_power(previous);
                if let Some(endpoint) = guard.capability_mut::<SlotEndpointCapability>() {
                    let _ = endpoint.set_power(host, &binding, previous == UnitPowerState::On);
                }
            }
            return Err(OrchestrationError::hotplug(format!(
                "slot '{}' power: {error}",
                spec.id
            )));
        }
        self.power_state = state;
        Ok(())
    }

    fn attention(
        &mut self,
        spec: &SlotSpec,
        asserted: bool,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        let host = env
            .host
            .as_deref_mut()
            .ok_or_else(|| format!("slot '{}': no PCI host", spec.id))?;
        self.with_function_endpoint(spec, |endpoint, binding| {
            endpoint.set_attention(host, binding, asserted)
        })
    }

    fn quiesce(&mut self, _spec: &SlotSpec) -> QuiesceStatus {
        let Some(unit) = self.function_unit.as_ref() else {
            return QuiesceStatus::Ready;
        };
        let mut guard = unit.lock_or_recover();
        guard.quiesce()
    }

    fn before_detach(
        &mut self,
        _spec: &SlotSpec,
        _env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        // H2 v1 child domains are container-owned; stopping the child scope is
        // represented by dropping execution state on unrealize.
        Ok(())
    }

    fn detach(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        if !self.attached {
            return Ok(());
        }
        let host = env
            .host
            .as_deref_mut()
            .ok_or_else(|| format!("slot '{}': no PCI host", spec.id))?;
        self.with_function_endpoint(spec, |endpoint, binding| endpoint.detach(host, binding))?;
        self.attached = false;
        Ok(())
    }

    fn unrealize(&mut self, _spec: &SlotSpec) -> Result<(), OrchestrationError> {
        let mut first_error = None;
        if let Some(runtime) = self.runtime.as_ref() {
            for id in runtime.domain.units.all_ids() {
                let Some(unit) = runtime.domain.units.get(&id) else {
                    continue;
                };
                let mut guard = unit.lock_or_recover();
                if let Err(error) = guard.unrealize() {
                    if first_error.is_none() {
                        first_error = Some(error.to_string());
                    }
                }
            }
        }
        self.attached = false;
        self.release_owned_services();
        match first_error {
            Some(error) => Err(OrchestrationError::hotplug(error)),
            None => Ok(()),
        }
    }

    fn shutdown(&mut self, spec: &SlotSpec) -> Result<(), OrchestrationError> {
        let mut first_error = None;
        if let Some(runtime) = self.runtime.as_ref() {
            for id in runtime.domain.units.all_ids() {
                let Some(unit) = runtime.domain.units.get(&id) else {
                    continue;
                };
                let mut guard = unit.lock_or_recover();
                if let Err(error) = guard.shutdown() {
                    if first_error.is_none() {
                        first_error = Some(format!("slot '{}' shutdown: {error}", spec.id));
                    }
                }
            }
        }
        self.runtime = None;
        self.function_unit = None;
        self.ready_gate = None;
        self.release_owned_services();
        match first_error {
            Some(error) => Err(OrchestrationError::hotplug(error)),
            None => Ok(()),
        }
    }

    fn child_kind(&self) -> String {
        self.child_kind.clone()
    }

    fn live_unit_kinds(&self) -> std::collections::BTreeMap<String, usize> {
        let Some(runtime) = self.runtime.as_ref() else {
            return std::collections::BTreeMap::new();
        };
        let mut kinds = std::collections::BTreeMap::new();
        for unit in runtime.domain.units.inner().all_units() {
            let guard = unit.lock_or_recover();
            *kinds.entry(guard.kind().to_string()).or_insert(0) += 1;
        }
        kinds
    }

    fn needs_detach_step(&self) -> bool {
        true
    }
}
