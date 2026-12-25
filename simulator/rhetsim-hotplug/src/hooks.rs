//! Slot realize environment, child factory, and endpoint hook helpers.

use super::container::HotplugContainer;
use super::model::SlotTemplateSpec;
use rhetsim_core::bus::irq_bus::IrqRouter;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::error::OrchestrationError;
use rhetsim_core::pci::PciSlotHost;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::slot::SlotSpec;
use rhetsim_core::unit::{SlotBinding, Unit, UnitPowerState};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Environment passed to child realize/hook calls.
pub struct SlotRealizeEnv<'a> {
    /// Deterministic IRQ router visible to the child realize pass.
    pub irq_router: &'a mut IrqRouter,
    /// Unit registry visible to the child realize pass.
    pub registry: &'a UnitRegistry,
    /// Typed PCI slot host (for PCIe, the root complex).
    pub host: Option<&'a mut dyn PciSlotHost>,
    /// Slot id -> domain memory bus used for child DMA.
    pub slot_buses: BTreeMap<String, Arc<MemBus>>,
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

pub(super) fn prepare_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
) -> Result<(), OrchestrationError> {
    let binding = slot_binding(spec);
    if let Some(endpoint) = child.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>() {
        endpoint.prepare_slot(&binding).map_err(|error| {
            OrchestrationError::Hotplug(format!("slot '{}' prepare: {error}", spec.id))
        })?;
    }
    Ok(())
}

pub(super) fn attach_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), OrchestrationError> {
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>()
        {
            endpoint.attach(host, &binding).map_err(|error| {
                OrchestrationError::Hotplug(format!("slot '{}' attach: {error}", spec.id))
            })?;
        }
    }
    Ok(())
}

pub(super) fn detach_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), OrchestrationError> {
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>()
        {
            endpoint.detach(host, &binding).map_err(|error| {
                OrchestrationError::Hotplug(format!("slot '{}' detach: {error}", spec.id))
            })?;
        }
    }
    Ok(())
}

pub(super) fn power_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    on: bool,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), OrchestrationError> {
    let state = if on {
        UnitPowerState::On
    } else {
        UnitPowerState::Off
    };
    child.set_power(state).map_err(|error| {
        OrchestrationError::Hotplug(format!(
            "slot '{}' power {}: {error}",
            spec.id,
            state.name()
        ))
    })?;
    let binding = slot_binding(spec);
    let endpoint_result = if let Some(host) = env.host.as_deref_mut() {
        match child.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>() {
            Some(endpoint) => endpoint.set_power(host, &binding, on),
            None => Ok(()),
        }
    } else {
        Ok(())
    };
    if let Err(error) = endpoint_result {
        let rollback = if on {
            UnitPowerState::Off
        } else {
            UnitPowerState::On
        };
        let _ = child.set_power(rollback);
        if let Some(host) = env.host.as_deref_mut() {
            if let Some(endpoint) =
                child.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>()
            {
                let _ = endpoint.set_power(host, &binding, !on);
            }
        }
        return Err(OrchestrationError::Hotplug(format!(
            "slot '{}' power {}: {error}",
            spec.id,
            state.name()
        )));
    }
    Ok(())
}

pub(super) fn attention_child(
    child: &mut dyn Unit,
    spec: &SlotSpec,
    asserted: bool,
    env: &mut SlotRealizeEnv<'_>,
) -> Result<(), OrchestrationError> {
    let binding = slot_binding(spec);
    if let Some(host) = env.host.as_deref_mut() {
        if let Some(endpoint) = child.capability_mut::<rhetsim_core::unit::SlotEndpointCapability>()
        {
            endpoint
                .set_attention(host, &binding, asserted)
                .map_err(|error| {
                    OrchestrationError::Hotplug(format!("slot '{}' attention: {error}", spec.id))
                })?;
        }
    }
    Ok(())
}

/// Build one child container for a slot/template.
pub type SlotChildFactory = Box<
    dyn Fn(&SlotSpec, &SlotTemplateSpec) -> Result<Box<dyn HotplugContainer>, OrchestrationError>
        + Send
        + Sync,
>;
