//! Minimal hot-pluggable endpoint fixture (A7.3a).
//!
//! This component is the deterministic test endpoint for the slot lifecycle
//! framework. Its `quiesce` config selects whether unplug can complete
//! immediately, stays pending until timeout/force, or reports busy.

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::unit::{unit_capabilities, QuiesceStatus, Unit, UnitId, UnitPowerState};
use rhetsim_kit::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ModelDesc, ModelGuarantees,
};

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

unit_capabilities! {
    HotplugEndpoint {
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
