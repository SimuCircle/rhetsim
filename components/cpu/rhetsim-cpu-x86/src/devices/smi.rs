//! ACPI SMI command port device unit and class.

use super::*;

/// ACPI SMI_CMD unit configuration.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_smi_config")]
pub struct SmiConfig {
    /// x86 machine-core host unit id.
    #[serde(default = "default_host")]
    pub host: String,
    /// SMI command port (default 0xb2).
    #[serde(default = "default_smi_base")]
    pub base: u16,
}

fn default_smi_base() -> u16 {
    0xb2
}

fn validate_smi_config(config: &SmiConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("SMI requires a non-empty host".to_string());
    }
    Ok(())
}

pub(crate) struct SmiPort {
    pub(crate) base: u16,
    pub(crate) state: Arc<KvmSharedState>,
}

impl IoPortDevice for SmiPort {
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool {
        if port != self.base {
            return false;
        }
        data.fill(0);
        true
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        if port != self.base {
            return false;
        }
        if let Some(&value) = data.first() {
            if std::env::var_os("RHETSIM_X86_DEBUG").is_some() {
                eprintln!("pm write port={port:#x} value={value:#x}");
            }
            match value {
                0xf1 => self.state.set_acpi_enabled(true),
                0xf0 => self.state.set_acpi_enabled(false),
                _ => {}
            }
        }
        true
    }
}

pub struct SmiUnit {
    id: UnitId,
    host_id: String,
    base: u16,
    services: SharedServices,
}

impl Unit for SmiUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        SMI_KIND
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }
    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        let host = resolve_host(&self.services, &self.host_id)?;
        host.attach_pio(
            self.base,
            1,
            Arc::new(SmiPort {
                base: self.base,
                state: host.shared_state(),
            }),
        )
    }
}

pub(super) fn build_smi_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(SMI_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
        .roles(&[ComponentRole::MmioDevice])
        .config::<SmiConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<SmiConfig>()?;
            Ok(Box::new(SmiUnit {
                id: ctx.id.clone(),
                host_id: config.host,
                base: config.base,
                services: ctx.services.clone(),
            }))
        })
        .build()
}
