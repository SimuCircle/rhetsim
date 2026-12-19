//! x86 machine devices as real generator/ComponentClass units.
//!
//! The KVM machine core exposes a PIO bus and host attach service; every
//! legacy x86 device (COM1, CMOS/RTC, PM timer, SMI, S5, reset, fw_cfg, KVM
//! kernel service and the PCI host bridge) is a manifest-declared unit.

use crate::fwcfg::FwCfg;
use crate::kvm::KvmHostServices;
use crate::uart::Serial8250;
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::host::{ConsoleIo, ExitKind, ExitRequest, ShutdownSink};
use rhetsim_kit::pio::{IoPortDevice, PioHost, PioPowerAction};
use rhetsim_kit::rhetsim_core::irq::IrqSink;
use rhetsim_kit::service::SharedServices;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_kit::wake::WakeHook;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use rhetsim_pci::PciHost;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

pub const KVM_SERVICE_KIND: &str = "rhetsim-x86-kvm-service";
pub const COM1_KIND: &str = "rhetsim-x86-com1";
pub const CMOS_KIND: &str = "rhetsim-x86-cmos";
pub const PM_TIMER_KIND: &str = "rhetsim-x86-pm-timer";
pub const SMI_KIND: &str = "rhetsim-x86-smi";
pub const S5_KIND: &str = "rhetsim-x86-s5";
pub const RESET_KIND: &str = "rhetsim-x86-reset";
pub const FW_CFG_KIND: &str = "rhetsim-x86-fw-cfg";

const KVM_SERVICE_CONFIG_PREFIX: &str = "kvm.service:";

fn default_host() -> String {
    "cpu0".to_string()
}

fn kvm_host_service_key(host_id: &str) -> String {
    format!("kvm.host:{host_id}")
}

/// Host-bound service published by the x86 machine core for device units.
#[derive(Clone)]
pub(crate) struct KvmHostService(pub Arc<KvmHostServices>);

/// Marker configuration published by the KVM service unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KvmServiceConfig {
    pub irqchip: bool,
    pub pit: bool,
}

impl Default for KvmServiceConfig {
    fn default() -> Self {
        Self {
            irqchip: true,
            pit: true,
        }
    }
}

/// Resolve the x86 machine host service from `services`.
pub(crate) fn resolve_host(
    services: &SharedServices,
    host_id: &str,
) -> OmniResult<Arc<KvmHostServices>> {
    services
        .get_typed::<KvmHostService>(&kvm_host_service_key(host_id))
        .map(|service| Arc::clone(&service.0))
        .ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "x86 device requires machine host '{host_id}' exposing KVM attach services"
            ))
        })
}

/// Shared state for PM timer / SMI / S5 / reset / power requests.
pub(crate) struct KvmSharedState {
    acpi_enabled: AtomicBool,
    pm_start: Mutex<Instant>,
    power_request: Mutex<Option<PioPowerAction>>,
}

impl KvmSharedState {
    pub(crate) fn new() -> Self {
        Self {
            acpi_enabled: AtomicBool::new(false),
            pm_start: Mutex::new(Instant::now()),
            power_request: Mutex::new(None),
        }
    }

    pub(crate) fn reset(&self) {
        self.acpi_enabled.store(false, Ordering::Relaxed);
        {
            let mut start = self.pm_start.lock_or_recover();
            *start = Instant::now();
        }
        {
            let mut request = self.power_request.lock_or_recover();
            *request = None;
        }
    }

    pub(crate) fn acpi_enabled(&self) -> bool {
        self.acpi_enabled.load(Ordering::Relaxed)
    }

    pub(crate) fn set_acpi_enabled(&self, enabled: bool) {
        self.acpi_enabled.store(enabled, Ordering::Relaxed);
    }

    pub(crate) fn pm_ticks(&self) -> u32 {
        let elapsed = self.pm_start.lock_or_recover().elapsed();
        (elapsed.as_nanos().saturating_mul(3_579_545) / 1_000_000_000) as u32
    }

    pub(crate) fn request_power(&self, action: PioPowerAction) {
        {
            let mut request = self.power_request.lock_or_recover();
            *request = Some(action);
        }
    }

    pub(crate) fn take_power_request(&self) -> Option<PioPowerAction> {
        self.power_request.lock_or_recover().take()
    }
}

/// Pending generic exit request exposed by a legacy x86 power/reset device.
#[derive(Default)]
struct DeviceExitSink {
    request: Mutex<Option<ExitRequest>>,
}

impl DeviceExitSink {
    fn request(&self, kind: ExitKind) {
        let mut slot = self.request.lock_or_recover();
        if slot.is_none() {
            *slot = Some(ExitRequest { kind, code: None });
        }
    }

    fn clear(&self) {
        *self.request.lock_or_recover() = None;
    }
}

impl ShutdownSink for DeviceExitSink {
    fn take_exit_request(&self) -> Option<ExitRequest> {
        self.request.lock_or_recover().take()
    }
}

/// Minimal PC CMOS/RTC model (ports 0x70/0x71).
pub(crate) struct Cmos {
    index: u8,
    data: [u8; 256],
}

impl Cmos {
    pub(crate) fn new(memory_size: usize) -> Self {
        let mut data = [0u8; 256];
        data[0x0a] = 0x26;
        data[0x0b] = 0x02;
        let above_16m = memory_size.saturating_sub(0x0100_0000);
        let units = ((above_16m >> 16) & 0xffff) as u16;
        data[0x34] = units as u8;
        data[0x35] = (units >> 8) as u8;
        Self { index: 0, data }
    }

    fn write_index(&mut self, value: u8) {
        self.index = value;
    }

    fn read_data(&self) -> u8 {
        self.data[self.index as usize]
    }

    fn write_data(&mut self, value: u8) {
        self.data[self.index as usize] = value;
    }
}

/// COM1 16550 UART (PIO ports base..base+8).
struct Com1Port {
    base: u16,
    uart: Arc<Mutex<Serial8250>>,
    irq: u32,
    host: Weak<KvmHostServices>,
}

impl Com1Port {
    fn pulse_if_asserted(&self, asserted: bool) {
        if !asserted {
            return;
        }
        let Some(host) = self.host.upgrade() else {
            return;
        };
        if !host.irqchip() {
            return;
        }
        let _ = PioHost::set_irq_line(&*host, self.irq, true);
        let _ = PioHost::set_irq_line(&*host, self.irq, false);
    }
}

impl IoPortDevice for Com1Port {
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool {
        let offset = port.wrapping_sub(self.base);
        if offset > 7 {
            return false;
        }
        let asserted = {
            let mut uart = self.uart.lock_or_recover();
            for byte in data.iter_mut() {
                *byte = uart.read(offset as u8);
            }
            uart.irq_asserted()
        };
        self.pulse_if_asserted(asserted);
        true
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        let offset = port.wrapping_sub(self.base);
        if offset > 7 {
            return false;
        }
        let asserted = {
            let mut uart = self.uart.lock_or_recover();
            for &byte in data {
                uart.write(offset as u8, byte);
            }
            uart.irq_asserted()
        };
        self.pulse_if_asserted(asserted);
        true
    }
}

/// Host console view over the COM1 UART.
struct Com1Console {
    uart: Arc<Mutex<Serial8250>>,
    irq: u32,
    host: Mutex<Weak<KvmHostServices>>,
}

impl ConsoleIo for Com1Console {
    fn take_output(&self) -> Vec<u8> {
        let mut uart = self.uart.lock_or_recover();
        uart.take_output()
    }

    fn push_input(&self, data: &[u8]) {
        let asserted = {
            let mut uart = self.uart.lock_or_recover();
            for &byte in data {
                uart.push_rx(byte);
            }
            uart.irq_asserted()
        };
        if asserted {
            let host = self.host.lock_or_recover().upgrade();
            if let Some(host) = host {
                if host.irqchip() && self.irq != 0 {
                    let _ = PioHost::set_irq_line(&*host, self.irq, true);
                }
            }
        }
    }

    fn has_input(&self) -> bool {
        self.uart.lock_or_recover().has_input()
    }

    fn set_console(&self, _enable: bool) {}

    fn set_wake_hook(&self, _hook: Option<WakeHook>) {}
}

/// COM1 16550 serial port unit configuration.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_com1_config")]
pub struct Com1Config {
    /// x86 machine-core host unit id.
    #[serde(default = "default_host")]
    pub host: String,
    /// Base I/O port (default 0x3f8).
    #[serde(default = "default_com1_base")]
    pub base: u16,
    /// ISA IRQ line (default 4).
    #[serde(default = "default_com1_irq")]
    pub irq: u32,
}

fn default_com1_base() -> u16 {
    0x3f8
}

fn default_com1_irq() -> u32 {
    4
}

fn validate_com1_config(config: &Com1Config) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("COM1 requires a non-empty host".to_string());
    }
    if config.base > 0xfff8 {
        return Err(format!(
            "COM1 base {:#x} leaves no room for eight registers",
            config.base
        ));
    }
    Ok(())
}

pub struct Com1Unit {
    id: UnitId,
    host_id: String,
    base: u16,
    irq: u32,
    uart: Arc<Mutex<Serial8250>>,
    console: Arc<Com1Console>,
    services: SharedServices,
}

impl Com1Unit {
    fn new(id: &str, config: &Com1Config, services: SharedServices) -> Self {
        let uart = Arc::new(Mutex::new(Serial8250::new()));
        let console = Arc::new(Com1Console {
            uart: Arc::clone(&uart),
            irq: config.irq,
            host: Mutex::new(Weak::new()),
        });
        Self {
            id: UnitId::new(id),
            host_id: config.host.clone(),
            base: config.base,
            irq: config.irq,
            uart,
            console,
            services,
        }
    }
}

impl Unit for Com1Unit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        COM1_KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }

    fn console_io(&self) -> Option<Arc<dyn ConsoleIo>> {
        Some(Arc::clone(&self.console) as Arc<dyn ConsoleIo>)
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        let host = resolve_host(&self.services, &self.host_id)?;
        host.set_console_uart(Arc::clone(&self.uart));
        {
            let mut slot = self.console.host.lock_or_recover();
            *slot = Arc::downgrade(&host);
        }
        let host_ref = Arc::downgrade(&host);
        host.attach_pio(
            self.base,
            8,
            Arc::new(Com1Port {
                base: self.base,
                uart: Arc::clone(&self.uart),
                irq: self.irq,
                host: host_ref,
            }),
        )
    }

    fn reset(&mut self) -> OmniResult<()> {
        {
            let mut uart = self.uart.lock_or_recover();
            uart.reset();
        }
        Ok(())
    }
}

/// CMOS/RTC unit configuration.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_cmos_config")]
pub struct CmosConfig {
    /// x86 machine-core host unit id.
    #[serde(default = "default_host")]
    pub host: String,
    /// Base I/O port for index/data registers (default 0x70).
    #[serde(default = "default_cmos_base")]
    pub base: u16,
    /// Optional guest memory size override; defaults to the domain boot memory.
    #[serde(default)]
    pub memory_size: Option<u64>,
}

fn default_cmos_base() -> u16 {
    0x70
}

fn validate_cmos_config(config: &CmosConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("CMOS requires a non-empty host".to_string());
    }
    if config.base == 0xffff {
        return Err("CMOS base must leave two ports".to_string());
    }
    Ok(())
}

struct CmosPort {
    base: u16,
    cmos: Arc<Mutex<Cmos>>,
}

impl IoPortDevice for CmosPort {
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool {
        let offset = port.wrapping_sub(self.base);
        if offset > 1 {
            return false;
        }
        let cmos = self.cmos.lock_or_recover();
        let value = if offset == 0 {
            cmos.index
        } else {
            cmos.read_data()
        };
        data.fill(value);
        true
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        let offset = port.wrapping_sub(self.base);
        if offset > 1 {
            return false;
        }
        let Some(&value) = data.first() else {
            return true;
        };
        let mut cmos = self.cmos.lock_or_recover();
        if offset == 0 {
            cmos.write_index(value);
        } else {
            cmos.write_data(value);
        }
        true
    }
}

pub struct CmosUnit {
    id: UnitId,
    host_id: String,
    base: u16,
    cmos: Arc<Mutex<Cmos>>,
    services: SharedServices,
}

impl Unit for CmosUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        CMOS_KIND
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }
    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        let host = resolve_host(&self.services, &self.host_id)?;
        host.attach_pio(
            self.base,
            2,
            Arc::new(CmosPort {
                base: self.base,
                cmos: Arc::clone(&self.cmos),
            }),
        )
    }
}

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

struct PmTimerPort {
    base: u16,
    state: Arc<KvmSharedState>,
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

struct SmiPort {
    base: u16,
    state: Arc<KvmSharedState>,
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

struct S5Port {
    port: u16,
    state: Arc<KvmSharedState>,
    exit: Arc<DeviceExitSink>,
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

struct ResetPort {
    port: u16,
    keyboard_port: Option<u16>,
    state: Arc<KvmSharedState>,
    exit: Arc<DeviceExitSink>,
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

struct FwCfgPort {
    fw_cfg: Arc<Mutex<FwCfg>>,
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
    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }
    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        let host = resolve_host(&self.services, &self.host_id)?;
        host.set_fw_cfg(Arc::clone(&self.fw_cfg));
        host.attach_pio(
            0x510,
            2,
            Arc::new(FwCfgPort {
                fw_cfg: Arc::clone(&self.fw_cfg),
            }),
        )
    }
}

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

fn build_com1_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(COM1_KIND, ComponentCategory::Char)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
        .roles(&[ComponentRole::MmioDevice, ComponentRole::Console])
        .config::<Com1Config>()
        .unit_factory(|ctx| {
            let config = ctx.config::<Com1Config>()?;
            Ok(Box::new(Com1Unit::new(
                ctx.id.as_str(),
                &config,
                ctx.services.clone(),
            )))
        })
        .build()
}

fn build_cmos_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(CMOS_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
        .roles(&[ComponentRole::MmioDevice])
        .config::<CmosConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<CmosConfig>()?;
            let memory_size = config
                .memory_size
                .or_else(|| {
                    ctx.boot
                        .and_then(|boot| boot.desc.memory)
                        .map(|memory| memory.size)
                })
                .unwrap_or(64 * 1024 * 1024);
            Ok(Box::new(CmosUnit {
                id: ctx.id.clone(),
                host_id: config.host,
                base: config.base,
                cmos: Arc::new(Mutex::new(Cmos::new(memory_size as usize))),
                services: ctx.services.clone(),
            }))
        })
        .build()
}

fn build_pm_timer_class() -> Result<ComponentClass, ComponentError> {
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

fn build_smi_class() -> Result<ComponentClass, ComponentError> {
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

fn build_s5_class() -> Result<ComponentClass, ComponentError> {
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

fn build_reset_class() -> Result<ComponentClass, ComponentError> {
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

fn build_fw_cfg_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(FW_CFG_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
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

fn build_kvm_service_class() -> Result<ComponentClass, ComponentError> {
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

rhetsim_kit::register_component!(build_com1_class, X86_COM1_CLASS_REGISTRATION);
rhetsim_kit::register_component!(build_cmos_class, X86_CMOS_CLASS_REGISTRATION);
rhetsim_kit::register_component!(build_pm_timer_class, X86_PM_TIMER_CLASS_REGISTRATION);
rhetsim_kit::register_component!(build_smi_class, X86_SMI_CLASS_REGISTRATION);
rhetsim_kit::register_component!(build_s5_class, X86_S5_CLASS_REGISTRATION);
rhetsim_kit::register_component!(build_reset_class, X86_RESET_CLASS_REGISTRATION);
rhetsim_kit::register_component!(build_fw_cfg_class, X86_FW_CFG_CLASS_REGISTRATION);
rhetsim_kit::register_component!(build_kvm_service_class, X86_KVM_SERVICE_CLASS_REGISTRATION);

/// Read the KVM service configuration published for `host_id`.
pub(crate) fn service_config(services: &SharedServices, host_id: &str) -> Option<KvmServiceConfig> {
    services
        .get_typed::<KvmServiceConfig>(&format!("{KVM_SERVICE_CONFIG_PREFIX}{host_id}"))
        .map(|config| *config)
}

/// Legacy CF8/CFC PCI config decoder used by standalone KvmCpu instances.
struct LegacyPciPort {
    host: Arc<Mutex<PciHost>>,
}

impl IoPortDevice for LegacyPciPort {
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool {
        let mut host = self.host.lock_or_recover();
        host.io_read(port, data)
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        if port == 0xcf9 && data.len() == 1 {
            return false;
        }
        let mut host = self.host.lock_or_recover();
        host.io_write(port, data)
    }
}

/// Attach the default legacy device set for standalone `KvmCpu` constructors.
///
/// Platform manifests never call this: they realize the explicit x86 machine
/// device units instead.
pub(crate) fn install_standalone_devices(host: &Arc<KvmHostServices>, memory_size: usize) {
    let host_ref = host.as_ref();
    let uart = Arc::new(Mutex::new(Serial8250::new()));
    host.set_console_uart(Arc::clone(&uart));
    let _ = host_ref.attach_pio(
        0x3f8,
        8,
        Arc::new(Com1Port {
            base: 0x3f8,
            uart,
            irq: 4,
            host: Arc::downgrade(host),
        }),
    );
    let cmos = Arc::new(Mutex::new(Cmos::new(memory_size)));
    let _ = host_ref.attach_pio(0x70, 2, Arc::new(CmosPort { base: 0x70, cmos }));
    let state = host.shared_state();
    let _ = host_ref.attach_pio(
        0x600,
        0x10,
        Arc::new(PmTimerPort {
            base: 0x600,
            state: Arc::clone(&state),
        }),
    );
    let _ = host_ref.attach_pio(
        0xb2,
        1,
        Arc::new(SmiPort {
            base: 0xb2,
            state: Arc::clone(&state),
        }),
    );
    let _ = host_ref.attach_pio(
        0x604,
        4,
        Arc::new(S5Port {
            port: 0x604,
            state: Arc::clone(&state),
            exit: Arc::new(DeviceExitSink::default()),
        }),
    );
    let reset = Arc::new(ResetPort {
        port: 0xcf9,
        keyboard_port: Some(0x64),
        state,
        exit: Arc::new(DeviceExitSink::default()),
    });
    let _ = host_ref.attach_pio(0xcf9, 1, Arc::clone(&reset) as Arc<dyn IoPortDevice>);
    let _ = host_ref.attach_pio(0x64, 1, reset);
    let fw_cfg = Arc::new(Mutex::new(FwCfg::new()));
    host.set_fw_cfg(Arc::clone(&fw_cfg));
    let _ = host_ref.attach_pio(0x510, 2, Arc::new(FwCfgPort { fw_cfg }));
    let _ = host_ref.attach_pio(
        0xcf8,
        8,
        Arc::new(LegacyPciPort {
            host: Arc::clone(&host.pci),
        }),
    );
}
