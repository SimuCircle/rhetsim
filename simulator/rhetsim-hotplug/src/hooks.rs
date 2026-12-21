//! Slot realize environment, child factory, and endpoint hook helpers.

use super::model::SlotTemplateSpec;
use rhetsim_core::bus::irq_bus::IrqRouter;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::slot::SlotSpec;
use rhetsim_core::unit::{SlotBinding, Unit, UnitPowerState};
use std::collections::BTreeMap;

/// Environment passed to child realize/hook calls.
pub struct SlotRealizeEnv<'a> {
    /// Deterministic IRQ router visible to the child realize pass.
    pub irq_router: &'a mut IrqRouter,
    /// Unit registry visible to the child realize pass.
    pub registry: &'a UnitRegistry,
    /// Type-erased container resource host (for PCIe, the root complex).
    pub host: Option<&'a mut dyn std::any::Any>,
    /// Domain -> security world lookup for hotplugged units.
    pub world_map: BTreeMap<String, SecurityWorld>,
}

pub(super) fn slot_binding(spec: &SlotSpec) -> SlotBinding {
    SlotBinding {
        bdf: spec.bdf.map(|bdf| (bdf.bus, bdf.device, bdf.function)),
        intx: spec.intx,
        window: spec.window.map(|window| (window.base, window.size)),
        guest_requests: spec.guest_requests,
    }
}

pub(super) fn attach_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), String> {
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>()
        {
            endpoint
                .attach(host, &binding)
                .map_err(|error| format!("slot '{}' attach: {error}", spec.id))?;
        }
    }
    Ok(())
}

pub(super) fn detach_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), String> {
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>()
        {
            endpoint
                .detach(host, &binding)
                .map_err(|error| format!("slot '{}' detach: {error}", spec.id))?;
        }
    }
    Ok(())
}

pub(super) fn power_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    on: bool,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), String> {
    let state = if on {
        UnitPowerState::On
    } else {
        UnitPowerState::Off
    };
    child
        .set_power(state)
        .map_err(|error| format!("slot '{}' power {}: {error}", spec.id, state.name()))?;
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>()
        {
            if let Err(error) = endpoint.set_power(host, &binding, on) {
                let rollback = if on {
                    UnitPowerState::Off
                } else {
                    UnitPowerState::On
                };
                let _ = child.set_power(rollback);
                return Err(format!(
                    "slot '{}' power {}: {error}",
                    spec.id,
                    state.name()
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn attention_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    asserted: bool,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), String> {
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>()
        {
            endpoint
                .set_attention(host, &binding, asserted)
                .map_err(|error| format!("slot '{}' attention: {error}", spec.id))?;
        }
    }
    Ok(())
}

/// Build one child unit for a slot/template.
pub type SlotChildFactory =
    Box<dyn Fn(&SlotSpec, &SlotTemplateSpec) -> Result<Box<dyn Unit>, String> + Send + Sync>;
