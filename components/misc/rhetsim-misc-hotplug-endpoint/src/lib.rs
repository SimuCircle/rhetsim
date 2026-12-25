//! Minimal hot-pluggable endpoint fixture (A7.3a).
//!
//! This component is the deterministic test endpoint for the slot lifecycle
//! framework. Its `quiesce` config selects whether unplug can complete
//! immediately, stays pending until timeout/force, or reports busy.

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::pci::PciSlotHost;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{
    unit_capabilities, HostPoll, MemTargetCapability, QuiesceStatus, SlotEndpoint, Unit, UnitId,
    UnitPowerState,
};
use rhetsim_kit::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ModelDesc, ModelGuarantees,
};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Manifest kind of the hotplug endpoint fixture.
pub const KIND: &str = "rhetsim-misc-hotplug-endpoint";

/// Quiesce behavior used to exercise hotplug timeout/force paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuiesceMode {
    /// Ready to detach immediately.
    #[default]
    Ready,
    /// Quiesce remains pending until the controller timeout/force.
    Pending,
    /// Quiesce reports busy until the controller timeout/force.
    Busy,
}

/// Typed configuration for the endpoint fixture.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct HotplugEndpointConfig {
    /// Quiesce behavior reported to the hotplug controller.
    #[serde(default)]
    pub quiesce: QuiesceMode,
}

/// Minimal hotpluggable test endpoint.
pub struct HotplugEndpoint {
    id: UnitId,
    config: HotplugEndpointConfig,
}

impl Unit for HotplugEndpoint {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        KIND
    }

    fn quiesce(&mut self) -> QuiesceStatus {
        match self.config.quiesce {
            QuiesceMode::Ready => QuiesceStatus::Ready,
            QuiesceMode::Pending => QuiesceStatus::Pending,
            QuiesceMode::Busy => QuiesceStatus::Busy,
        }
    }

    fn set_power(&mut self, _state: UnitPowerState) -> rhetsim_kit::error::RhetResult<()> {
        Ok(())
    }

    fn shutdown(&mut self) -> rhetsim_kit::error::RhetResult<()> {
        Ok(())
    }
}

impl SlotEndpoint for HotplugEndpoint {
    fn attach(
        &mut self,
        _host: &mut dyn PciSlotHost,
        _binding: &rhetsim_kit::unit::SlotBinding,
    ) -> rhetsim_kit::error::RhetResult<()> {
        Ok(())
    }

    fn detach(
        &mut self,
        _host: &mut dyn PciSlotHost,
        _binding: &rhetsim_kit::unit::SlotBinding,
    ) -> rhetsim_kit::error::RhetResult<()> {
        Ok(())
    }

    fn set_power(
        &mut self,
        _host: &mut dyn PciSlotHost,
        _binding: &rhetsim_kit::unit::SlotBinding,
        _on: bool,
    ) -> rhetsim_kit::error::RhetResult<()> {
        Ok(())
    }
}

unit_capabilities! {
    HotplugEndpoint {
        slot_endpoint: |this| {
            Some(this)
        },
    }
}

/// Component class metadata and factory for the hotplug endpoint fixture.
pub fn hotplug_endpoint_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(KIND, ComponentCategory::Misc)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<HotplugEndpoint>()
        .roles(&[ComponentRole::MmioDevice])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)
            .guarantees(ModelGuarantees::FUNCTIONAL)])
        .config::<HotplugEndpointConfig>()
        .unit_factory(|ctx| {
            let config: HotplugEndpointConfig = ctx.config()?;
            Ok(Box::new(HotplugEndpoint {
                id: ctx.id.clone(),
                config,
            }))
        })
        .build()
}

rhetsim_kit::register_component!(hotplug_endpoint_class, HOTPLUG_ENDPOINT_CLASS_REGISTRATION);

/// Manifest kind of the H2 ready-producer fixture.
pub const READY_KIND: &str = "rhetsim-misc-hotplug-ready";

fn default_ready_value() -> u64 {
    1
}

/// Configuration of the H2 ready-producer fixture unit.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct HotplugReadyConfig {
    /// Number of host polls before writing the ready value (0 writes on the
    /// first poll).
    #[serde(default)]
    pub after_polls: u32,
    /// Channel DATA0 value written when ready.
    #[serde(default = "default_ready_value")]
    pub value: u64,
}

impl Default for HotplugReadyConfig {
    fn default() -> Self {
        Self {
            after_polls: 0,
            value: default_ready_value(),
        }
    }
}

type SharedUnit = Arc<Mutex<Box<dyn Unit>>>;

/// Deterministic fixture unit that writes a Channel DATA0 register after a
/// number of platform polls, exercising H2 ready gates.
pub struct HotplugReadyUnit {
    id: UnitId,
    config: HotplugReadyConfig,
    view: Mutex<Option<SharedUnit>>,
    polls: AtomicU32,
}

impl Unit for HotplugReadyUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        READY_KIND
    }

    fn realize(
        &mut self,
        ctx: &mut rhetsim_kit::unit::RealizeCtx,
    ) -> rhetsim_kit::error::RhetResult<()> {
        let mut view = None;
        for id in ctx.registry.all_ids() {
            if id == self.id {
                continue;
            }
            let Some(unit) = ctx.registry.get(&id) else {
                continue;
            };
            let kind = unit.lock_or_recover().kind();
            if kind == "rhetsim-boundary-channel-view" {
                view = Some(unit);
                break;
            }
        }
        *self.view.lock_or_recover() = view;
        Ok(())
    }
}

impl HostPoll for HotplugReadyUnit {
    fn poll_host(&self) {
        let polls = self.polls.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        if polls <= self.config.after_polls {
            return;
        }
        let Some(view) = self.view.lock_or_recover().clone() else {
            return;
        };
        let guard = view.lock_or_recover();
        if let Some(target) = guard.capability::<MemTargetCapability>() {
            let _ = target.write(0, MemAccessSize::U32, self.config.value);
        }
    }

    fn needs_host_poll(&self) -> bool {
        true
    }
}

unit_capabilities! {
    HotplugReadyUnit {
        host_poll: |this| {
            Some(this)
        },
    }
}

/// Component class for the H2 ready-producer fixture.
pub fn hotplug_ready_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(READY_KIND, ComponentCategory::Misc)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<HotplugReadyUnit>()
        .roles(&[])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)
            .guarantees(ModelGuarantees::FUNCTIONAL)])
        .config::<HotplugReadyConfig>()
        .unit_factory(|ctx| {
            let config: HotplugReadyConfig = ctx.config()?;
            Ok(Box::new(HotplugReadyUnit {
                id: ctx.id.clone(),
                config,
                view: Mutex::new(None),
                polls: AtomicU32::new(0),
            }))
        })
        .build()
}

rhetsim_kit::register_component!(hotplug_ready_class, HOTPLUG_READY_CLASS_REGISTRATION);
