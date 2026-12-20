//! KVM kernel-service device unit and class.

use super::*;

/// KVM in-kernel interrupt/timer service unit configuration.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_kvm_service_config")]
pub struct KvmServiceConfigSpec {
    /// x86 machine-core host unit id.
    #[serde(default = "default_host")]
    pub host: String,
    /// Request the in-kernel PIC/IOAPIC/LAPIC irqchip (default true).
    #[serde(default = "default_true")]
    pub irqchip: bool,
    /// Request the in-kernel PIT (default true).
    #[serde(default = "default_true")]
    pub pit: bool,
}

fn default_true() -> bool {
    true
}

fn validate_kvm_service_config(config: &KvmServiceConfigSpec) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("KVM service requires a non-empty host".to_string());
    }
    Ok(())
}

pub struct KvmServiceUnit {
    id: UnitId,
    host_id: String,
    services: SharedServices,
    host: Option<Arc<KvmHostServices>>,
}

impl Unit for KvmServiceUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        KVM_SERVICE_KIND
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::IRQ_SINK
    }
    fn as_irq_sink(&self) -> Option<Arc<dyn IrqSink>> {
        // IRQ buses are wired before `Unit::realize`, so resolve the machine
        // host service lazily from the services table when needed.
        let host = self
            .host
            .clone()
            .or_else(|| resolve_host(&self.services, &self.host_id).ok())?;
        Some(Arc::clone(&host.irq_sink) as Arc<dyn IrqSink>)
    }
    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        self.host = Some(resolve_host(&self.services, &self.host_id)?);
        Ok(())
    }
}

pub(super) fn build_kvm_service_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(KVM_SERVICE_KIND, ComponentCategory::InterruptController)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::IRQ_SINK)
        .roles(&[ComponentRole::IrqSink])
        .config::<KvmServiceConfigSpec>()
        .unit_factory(|ctx| {
            let config = ctx.config::<KvmServiceConfigSpec>()?;
            let service = KvmServiceConfig {
                irqchip: config.irqchip,
                pit: config.pit,
            };
            ctx.services.replace_typed(
                format!("{KVM_SERVICE_CONFIG_PREFIX}{}", config.host),
                Arc::new(service),
            )?;
            Ok(Box::new(KvmServiceUnit {
                id: ctx.id.clone(),
                host_id: config.host,
                services: ctx.services.clone(),
                host: None,
            }))
        })
        .build()
}
