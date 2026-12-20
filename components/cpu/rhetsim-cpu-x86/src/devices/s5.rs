//! ACPI S5 poweroff device unit and class.

use super::*;

/// ACPI S5 PM1_CNT poweroff unit configuration.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_s5_config")]
pub struct S5Config {
    /// x86 machine-core host unit id.
    #[serde(default = "default_host")]
    pub host: String,
    /// PM1_CNT port (default 0x604).
    #[serde(default = "default_s5_port")]
    pub port: u16,
}

fn default_s5_port() -> u16 {
    0x604
}

fn validate_s5_config(config: &S5Config) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("S5 requires a non-empty host".to_string());
    }
    if config.port > 0xfffc {
        return Err("S5 port leaves no room for PM1_CNT".to_string());
    }
    Ok(())
}

pub(crate) struct S5Port {
    pub(crate) port: u16,
    pub(crate) state: Arc<KvmSharedState>,
    pub(crate) exit: Arc<DeviceExitSink>,
}

impl IoPortDevice for S5Port {
    fn pio_read(&self, _port: u16, _data: &mut [u8]) -> bool {
        false
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        if port != self.port {
            return false;
        }
        let mut bytes = [0u8; 4];
        let len = data.len().min(4);
        bytes[..len].copy_from_slice(&data[..len]);
        let value = u32::from_le_bytes(bytes);
        if std::env::var_os("RHETSIM_X86_DEBUG").is_some() {
            eprintln!("pm write port={port:#x} value={value:#x}");
        }
        if value & (1 << 13) != 0 && (value >> 10) & 0x7 == 0 {
            if std::env::var_os("RHETSIM_X86_DEBUG").is_some() {
                eprintln!("x86 guest shutdown requested via port {port:#x}");
            }
            self.state.request_power(PioPowerAction::PowerOff);
            self.exit.request(ExitKind::PowerOff);
        }
        true
    }
}

pub struct S5Unit {
    id: UnitId,
    host_id: String,
    port: u16,
    services: SharedServices,
    exit: Arc<DeviceExitSink>,
}

impl Unit for S5Unit {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        S5_KIND
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }
    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        let host = resolve_host(&self.services, &self.host_id)?;
        host.attach_pio(
            self.port,
            4,
            Arc::new(S5Port {
                port: self.port,
                state: host.shared_state(),
                exit: Arc::clone(&self.exit),
            }),
        )
    }
    fn reset(&mut self) -> OmniResult<()> {
        self.exit.clear();
        Ok(())
    }
    fn shutdown_sink(&self) -> Option<Arc<dyn ShutdownSink>> {
        Some(Arc::clone(&self.exit) as Arc<dyn ShutdownSink>)
    }
}

pub(super) fn build_s5_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(S5_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
        .roles(&[ComponentRole::MmioDevice, ComponentRole::ShutdownSink])
        .config::<S5Config>()
        .unit_factory(|ctx| {
            let config = ctx.config::<S5Config>()?;
            Ok(Box::new(S5Unit {
                id: ctx.id.clone(),
                host_id: config.host,
                port: config.port,
                services: ctx.services.clone(),
                exit: Arc::new(DeviceExitSink::default()),
            }))
        })
        .build()
}
