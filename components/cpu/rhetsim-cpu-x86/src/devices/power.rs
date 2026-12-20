//! Legacy x86 ACPI power, SMI and reset device units and classes.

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
