//! QEMU fw_cfg device unit and class.

use super::*;

/// fw_cfg unit configuration.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_fw_cfg_config")]
pub struct FwCfgConfig {
    /// x86 machine-core host unit id.
    #[serde(default = "default_host")]
    pub host: String,
}

fn validate_fw_cfg_config(config: &FwCfgConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("fw_cfg requires a non-empty host".to_string());
    }
    Ok(())
}

pub(crate) struct FwCfgPort {
    pub(crate) fw_cfg: Arc<Mutex<FwCfg>>,
}

impl IoPortDevice for FwCfgPort {
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool {
        let mut fw_cfg = self.fw_cfg.lock_or_recover();
        fw_cfg.read(port, data)
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        let mut fw_cfg = self.fw_cfg.lock_or_recover();
        fw_cfg.write(port, data)
    }
}

pub struct FwCfgUnit {
    id: UnitId,
    host_id: String,
    fw_cfg: Arc<Mutex<FwCfg>>,
    services: SharedServices,
}

impl Unit for FwCfgUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        FW_CFG_KIND
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx) -> RhetResult<()> {
        let host = resolve_host(&self.services, &self.host_id)?;
        host.set_fw_cfg(Arc::clone(&self.fw_cfg));
        host.attach_pio(
            crate::fwcfg::SELECTOR_PORT,
            crate::fwcfg::IO_PORT_SIZE,
            Arc::new(FwCfgPort {
                fw_cfg: Arc::clone(&self.fw_cfg),
            }),
        )
    }
}

rhetsim_kit::unit::unit_capabilities! {
    FwCfgUnit {
    }
}

pub(super) fn build_fw_cfg_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(FW_CFG_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<FwCfgUnit>()
        .roles(&[ComponentRole::MmioDevice])
        .config::<FwCfgConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<FwCfgConfig>()?;
            Ok(Box::new(FwCfgUnit {
                id: ctx.id.clone(),
                host_id: config.host,
                fw_cfg: Arc::new(Mutex::new(FwCfg::new())),
                services: ctx.services.clone(),
            }))
        })
        .build()
}
