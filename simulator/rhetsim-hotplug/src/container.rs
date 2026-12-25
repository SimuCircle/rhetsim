//! Container-owned child lifecycle contract and H1 unit adapter.

use super::hooks::{
    attach_child, attention_child, detach_child, power_child, prepare_child, SlotRealizeEnv,
};
use super::model::SlotTemplateSpec;
use super::ready::ReadyPoll;
use rhetsim_core::error::OrchestrationError;
use rhetsim_core::slot::SlotSpec;
use rhetsim_core::unit::{QuiesceStatus, RealizeCtx, Unit};
use std::collections::BTreeMap;

/// Container-owned child lifecycle used by the slot controller.
///
/// `HotplugController` owns policy, queueing and completion; implementations
/// of this trait own the child (H1 slot-owned unit, H2 parent-owned child
/// domain) and translate lifecycle operations onto it.
pub trait HotplugContainer: Send {
    /// Receive slot resources before realize.
    fn prepare(&mut self, spec: &SlotSpec) -> Result<(), OrchestrationError> {
        let _ = spec;
        Ok(())
    }

    /// Build/realize the child.
    fn realize(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError>;

    /// Poll an H2 ready gate; H1 units are ready immediately after realize.
    fn poll_ready(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<ReadyPoll, OrchestrationError> {
        let _ = env;
        let _ = spec;
        Ok(ReadyPoll::Ready)
    }

    /// Attach the realized child to container resources (fixed BDF etc.).
    fn attach(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError>;

    /// Apply slot power.
    fn power(
        &mut self,
        spec: &SlotSpec,
        on: bool,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError>;

    /// Apply attention indicator.
    fn attention(
        &mut self,
        spec: &SlotSpec,
        asserted: bool,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError>;

    /// Ask the child to quiesce before unplug.
    fn quiesce(&mut self, spec: &SlotSpec) -> QuiesceStatus;

    /// Stop child-side execution before detaching bus resources.
    fn before_detach(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        let _ = env;
        let _ = spec;
        Ok(())
    }

    /// Detach the child from container resources.
    fn detach(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError>;

    /// Unrealize child state after detach.
    fn unrealize(&mut self, spec: &SlotSpec) -> Result<(), OrchestrationError>;

    /// Final shutdown before drop.
    fn shutdown(&mut self, spec: &SlotSpec) -> Result<(), OrchestrationError>;

    /// Child kind shown in slot snapshots.
    fn child_kind(&self) -> String;

    /// Live unit kind counts owned by this container's realized child.
    fn live_unit_kinds(&self) -> BTreeMap<String, usize> {
        BTreeMap::new()
    }

    /// Whether unplug exposes a distinct `Detaching` step.
    fn needs_detach_step(&self) -> bool {
        false
    }

    /// Template spec used for diagnostics.
    fn template_hint(&self, _template: &SlotTemplateSpec) {}
}

/// H1 adapter: container-owned slot unit.
pub struct UnitContainer {
    unit: Box<dyn Unit>,
}

impl UnitContainer {
    /// Wrap a factory-built slot unit.
    pub fn new(unit: Box<dyn Unit>) -> Self {
        Self { unit }
    }
}

impl HotplugContainer for UnitContainer {
    fn prepare(&mut self, spec: &SlotSpec) -> Result<(), OrchestrationError> {
        prepare_child(&mut *self.unit, spec)
    }

    fn realize(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        let mut ctx = RealizeCtx {
            mem_bus: env.slot_buses.get(&spec.id).cloned(),
            hart_id: None,
            initiator_id: 0,
            dma_ports: None,
            translation_domains: None,
            irq_domains: None,
            irq_router: &mut *env.irq_router,
            registry: env.registry,
            shared_providers: &[],
            shared_timers: &[],
            world: env
                .world_map
                .get(spec.effective_domain())
                .copied()
                .unwrap_or_default(),
        };
        self.unit
            .realize(&mut ctx)
            .map_err(|error| OrchestrationError::Hotplug(error.to_string()))
    }

    fn attach(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        attach_child(&mut *self.unit, spec, env)
    }

    fn power(
        &mut self,
        spec: &SlotSpec,
        on: bool,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        power_child(&mut *self.unit, spec, on, env)
    }

    fn attention(
        &mut self,
        spec: &SlotSpec,
        asserted: bool,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        attention_child(&mut *self.unit, spec, asserted, env)
    }

    fn quiesce(&mut self, _spec: &SlotSpec) -> QuiesceStatus {
        self.unit.quiesce()
    }

    fn detach(
        &mut self,
        spec: &SlotSpec,
        env: &mut SlotRealizeEnv<'_>,
    ) -> Result<(), OrchestrationError> {
        detach_child(&mut *self.unit, spec, env)
    }

    fn unrealize(&mut self, _spec: &SlotSpec) -> Result<(), OrchestrationError> {
        self.unit
            .unrealize()
            .map_err(|error| OrchestrationError::Hotplug(error.to_string()))
    }

    fn shutdown(&mut self, _spec: &SlotSpec) -> Result<(), OrchestrationError> {
        self.unit
            .shutdown()
            .map_err(|error| OrchestrationError::Hotplug(error.to_string()))
    }

    fn child_kind(&self) -> String {
        self.unit.kind().to_string()
    }

    fn live_unit_kinds(&self) -> BTreeMap<String, usize> {
        let mut kinds = BTreeMap::new();
        *kinds.entry(self.unit.kind().to_string()).or_insert(0) += 1;
        kinds
    }
}
