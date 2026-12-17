//! Minimal hot-pluggable endpoint fixture (A7.3a).
//!
//! This component is the deterministic test endpoint for the slot lifecycle
//! framework. Its `quiesce` config selects whether unplug can complete
//! immediately, stays pending until timeout/force, or reports busy.

use rhetsim_component::rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_component::rhetsim_core::unit::{
    QuiesceStatus, Unit, UnitCaps, UnitId, UnitPowerState,
};
use rhetsim_component::{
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
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_component::ComponentConfig)]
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

    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }

    fn quiesce(&mut self) -> QuiesceStatus {
        match self.config.quiesce {
            QuiesceMode::Ready => QuiesceStatus::Ready,
            QuiesceMode::Pending => QuiesceStatus::Pending,
            QuiesceMode::Busy => QuiesceStatus::Busy,
        }
    }

    fn set_power(
        &mut self,
        _state: UnitPowerState,
    ) -> rhetsim_component::rhetsim_core::error::OmniResult<()> {
        Ok(())
    }

    fn shutdown(&mut self) -> rhetsim_component::rhetsim_core::error::OmniResult<()> {
        Ok(())
    }
}

/// Component class metadata and factory for the hotplug endpoint fixture.
pub fn hotplug_endpoint_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(KIND, ComponentCategory::Misc)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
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

rhetsim_component::register_component!(hotplug_endpoint_class, HOTPLUG_ENDPOINT_CLASS_REGISTRATION);

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_component::rhetsim_core::unit::RealizeCtx;
    use rhetsim_component::ComponentBuildCtx;
    use serde_json::json;

    fn unit(config: serde_json::Value) -> Box<dyn Unit> {
        let class = hotplug_endpoint_class().expect("class");
        assert!(class.validate_config_value(&config).is_ok());
        let id = UnitId::new("slot0");
        let domain = rhetsim_component::registry::DomainPath::root();
        let ctx = ComponentBuildCtx {
            id: &id,
            domain: &domain,
            kind: KIND,
            config: &config,
            backend: Default::default(),
            timing: Default::default(),
            fidelity: FidelityLevel::Functional,
            manifest_dir: std::path::Path::new("."),
            boot: None,
            mem_bus: None,
            function_reset: None,
            clock: None,
            timeline: None,
            trace_sink: None,
            services: Default::default(),
        };
        let rhetsim_component::ComponentFactory::Unit(factory) =
            class.factory_for(FidelityLevel::Functional)
        else {
            panic!("unit factory");
        };
        factory(&ctx).expect("build unit")
    }

    #[test]
    fn quiesce_mode_is_configurable() {
        let mut ready = unit(json!({}));
        let mut irq = rhetsim_component::rhetsim_core::bus::irq_bus::IrqRouter::new();
        let registry = rhetsim_component::rhetsim_core::registry::UnitRegistry::new();
        let mut ctx = RealizeCtx {
            mem_space: None,
            mem_bus: None,
            hart_id: None,
            dma_ports: None,
            translation_domains: None,
            irq_router: &mut irq,
            registry: &registry,
        };
        ready.realize(&mut ctx).expect("realize");
        assert_eq!(ready.quiesce(), QuiesceStatus::Ready);
        let mut pending = unit(json!({"quiesce": "pending"}));
        assert_eq!(pending.quiesce(), QuiesceStatus::Pending);
        let mut busy = unit(json!({"quiesce": "busy"}));
        assert_eq!(busy.quiesce(), QuiesceStatus::Busy);
    }
}
