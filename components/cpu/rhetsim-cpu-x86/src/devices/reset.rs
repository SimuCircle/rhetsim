//! ACPI reset/kbd reset device unit and class.

use super::*;

/// Reset control unit configuration.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_reset_config")]
pub struct ResetConfig {
    /// x86 machine-core host unit id.
    #[serde(default = "default_host")]
    pub host: String,
    /// FADT reset port (default 0xcf9).
    #[serde(default = "default_reset_port")]
    pub port: u16,
    /// Legacy keyboard-controller reset port (default 0x64).
    #[serde(default = "default_keyboard_port")]
    pub keyboard_port: Option<u16>,
}

fn default_reset_port() -> u16 {
    0xcf9
}

fn default_keyboard_port() -> Option<u16> {
    Some(0x64)
}

fn validate_reset_config(config: &ResetConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("reset device requires a non-empty host".to_string());
    }
    Ok(())
}

pub(crate) struct ResetPort {
    pub(crate) port: u16,
    pub(crate) keyboard_port: Option<u16>,
    pub(crate) state: Arc<KvmSharedState>,
    pub(crate) exit: Arc<DeviceExitSink>,
}

impl ResetPort {
    fn trigger(&self, port: u16) {
        if std::env::var_os("RHETSIM_X86_DEBUG").is_some() {
            eprintln!("x86 guest reset requested via port {port:#x}");
        }
        self.state.request_power(PioPowerAction::Reset);
        self.exit.request(ExitKind::Reset);
    }
}

impl IoPortDevice for ResetPort {
    fn pio_read(&self, _port: u16, _data: &mut [u8]) -> bool {
        false
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        let value = data.first().copied().unwrap_or(0);
        if port == self.port {
            if value & 0x02 != 0 {
                self.trigger(port);
            }
            return true;
        }
        if Some(port) == self.keyboard_port {
            if value == 0xfe {
                self.trigger(port);
            }
            return true;
        }
        false
    }
}

pub struct ResetUnit {
    id: UnitId,
    host_id: String,
    port: u16,
    keyboard_port: Option<u16>,
    services: SharedServices,
    exit: Arc<DeviceExitSink>,
}

impl Unit for ResetUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        RESET_KIND
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }
    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        let host = resolve_host(&self.services, &self.host_id)?;
        let device = Arc::new(ResetPort {
            port: self.port,
            keyboard_port: self.keyboard_port,
            state: host.shared_state(),
            exit: Arc::clone(&self.exit),
        });
        host.attach_pio(self.port, 1, Arc::clone(&device) as Arc<dyn IoPortDevice>)?;
        if let Some(keyboard) = self.keyboard_port {
            host.attach_pio(keyboard, 1, device)?;
        }
        Ok(())
    }
    fn reset(&mut self) -> OmniResult<()> {
        self.exit.clear();
        Ok(())
    }
    fn shutdown_sink(&self) -> Option<Arc<dyn ShutdownSink>> {
        Some(Arc::clone(&self.exit) as Arc<dyn ShutdownSink>)
    }
}

pub(super) fn build_reset_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(RESET_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
        .roles(&[ComponentRole::MmioDevice, ComponentRole::ShutdownSink])
        .config::<ResetConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<ResetConfig>()?;
            Ok(Box::new(ResetUnit {
                id: ctx.id.clone(),
                host_id: config.host,
                port: config.port,
                keyboard_port: config.keyboard_port,
                services: ctx.services.clone(),
                exit: Arc::new(DeviceExitSink::default()),
            }))
        })
        .build()
}
