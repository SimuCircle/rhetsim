//! ACPI PM timer device unit and class.

use super::*;

/// PM timer / PM1 block unit configuration.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_pm_timer_config")]
pub struct PmTimerConfig {
    /// x86 machine-core host unit id.
    #[serde(default = "default_host")]
    pub host: String,
    /// Base I/O port of the 16-byte PM block (default 0x600).
    #[serde(default = "default_pm_base")]
    pub base: u16,
}

fn default_pm_base() -> u16 {
    0x600
}

fn validate_pm_timer_config(config: &PmTimerConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("PM timer requires a non-empty host".to_string());
    }
    if config.base > 0xfff0 {
        return Err("PM timer base leaves no room for the 16-port PM block".to_string());
    }
    Ok(())
}

pub(crate) struct PmTimerPort {
    pub(crate) base: u16,
    pub(crate) state: Arc<KvmSharedState>,
}

impl IoPortDevice for PmTimerPort {
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool {
        let offset = port.wrapping_sub(self.base);
        if offset >= 0x10 {
            return false;
        }
        let value = match offset {
            0 => 0,
            4 => u32::from(self.state.acpi_enabled()),
            8 => self.state.pm_ticks(),
            _ => 0,
        };
        if std::env::var_os("RHETSIM_X86_DEBUG").is_some() {
            eprintln!(
                "pm read port={port:#x} value={value:#x} enabled={}",
                self.state.acpi_enabled()
            );
        }
        let bytes = value.to_le_bytes();
        for (index, byte) in data.iter_mut().enumerate() {
            *byte = bytes.get(index).copied().unwrap_or(0);
        }
        true
    }

    fn pio_write(&self, _port: u16, _data: &[u8]) -> bool {
        false
    }
}

pub struct PmTimerUnit {
    id: UnitId,
    host_id: String,
    base: u16,
    services: SharedServices,
}

impl Unit for PmTimerUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        PM_TIMER_KIND
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }
    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        let host = resolve_host(&self.services, &self.host_id)?;
        host.attach_pio(
            self.base,
            0x10,
            Arc::new(PmTimerPort {
                base: self.base,
                state: host.shared_state(),
            }),
        )
    }
}

pub(super) fn build_pm_timer_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(PM_TIMER_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
        .roles(&[ComponentRole::MmioDevice])
        .config::<PmTimerConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<PmTimerConfig>()?;
            Ok(Box::new(PmTimerUnit {
                id: ctx.id.clone(),
                host_id: config.host,
                base: config.base,
                services: ctx.services.clone(),
            }))
        })
        .build()
}
