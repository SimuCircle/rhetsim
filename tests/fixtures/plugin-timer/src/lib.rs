//! Timer fixture for A7.1 static/dynamic parity.
//!
//! The same [`TimerModel`] state machine is wrapped twice:
//! - [`static_timer_class`] builds a built-in-style `ComponentClass` using the
//!   Component API (`Clock`, `IrqOutput`, `Unit`, `MemTarget`);
//! - the crate's `cdylib` exports the ABI v1 plugin entry backed by the same
//!   model and the host callbacks from `rhetsim-plugin`.

use rhetsim_plugin::abi::*;
use rhetsim_plugin::{
    export_plugin_entry, guard_create, guard_destroy, guard_status, guard_unit_status,
    guard_unit_value, HostUnit, PluginError, PluginResult,
};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Mutex};

/// Timer control register offset.
pub const TIMER_CTRL: u64 = 0x00;
/// Timer status register offset.
pub const TIMER_STATUS: u64 = 0x04;
/// Timer count register offset.
pub const TIMER_COUNT: u64 = 0x08;
/// Timer period register offset.
pub const TIMER_PERIOD: u64 = 0x0c;
/// Timer MMIO window size.
pub const TIMER_MMIO_SIZE: u64 = 0x100;
/// Default period in nanoseconds.
pub const DEFAULT_PERIOD_NS: u64 = 1000;
/// Component kind shared by the static and dynamic wrappers.
pub const TIMER_KIND: &str = "fixture-plugin-timer";

const CONFIG_SCHEMA: &str = r#"{"$schema":"http://json-schema.org/draft-07/schema#","title":"TimerConfig","type":"object","properties":{"period_ns":{"type":"integer","default":1000}},"additionalProperties":false}"#;
const PROFILES_JSON: &str =
    r#"[{"name":"timer-v1","aliases":["periodic"],"summary":"fixture timer profile"}]"#;

/// Shared timer register model.
#[derive(Debug, Clone)]
pub struct TimerModel {
    enabled: bool,
    deadline_ns: u64,
    ctrl: u64,
    period: u64,
}

impl TimerModel {
    /// Create a disabled timer with `period_ns`.
    pub fn new(period_ns: u64) -> Self {
        Self {
            enabled: false,
            deadline_ns: 0,
            ctrl: 0,
            period: period_ns,
        }
    }

    /// Reset to the template defaults (disabled, period 1000 ns).
    pub fn reset(&mut self) {
        *self = Self::new(DEFAULT_PERIOD_NS);
    }

    /// MMIO window size.
    pub fn mmio_size(&self) -> u64 {
        TIMER_MMIO_SIZE
    }

    /// Whether the timer is enabled and past its deadline.
    pub fn expired(&self, now_ns: u64) -> bool {
        self.enabled && now_ns >= self.deadline_ns
    }

    /// Read a timer register.
    pub fn read(&mut self, offset: u64, size: u32, now_ns: u64) -> Result<u64, String> {
        let value = match offset {
            TIMER_CTRL => self.ctrl,
            TIMER_STATUS => u64::from(self.expired(now_ns)),
            TIMER_COUNT => {
                if self.enabled {
                    now_ns.saturating_sub(self.deadline_ns.saturating_sub(self.period))
                } else {
                    0
                }
            }
            TIMER_PERIOD => self.period,
            _ => 0,
        };
        mask_value(value, size)
    }

    /// Write a timer register.
    pub fn write(&mut self, offset: u64, size: u32, value: u64, now_ns: u64) -> Result<(), String> {
        let value = mask_value(value, size)?;
        match offset {
            TIMER_CTRL => {
                self.ctrl = value;
                let enabled = value & 1 != 0;
                self.enabled = enabled;
                self.deadline_ns = now_ns.saturating_add(self.period);
            }
            TIMER_PERIOD => {
                self.period = value;
            }
            TIMER_STATUS | TIMER_COUNT => {}
            _ => {}
        }
        Ok(())
    }
}

fn mask_value(value: u64, size: u32) -> Result<u64, String> {
    match size {
        1 => Ok(value & 0xff),
        2 => Ok(value & 0xffff),
        4 => Ok(value & 0xffff_ffff),
        8 => Ok(value),
        other => Err(format!("unsupported access size {other}")),
    }
}

/// Timer configuration shared by static and dynamic wrappers.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct TimerConfig {
    /// Default period in nanoseconds.
    #[serde(default = "default_period")]
    pub period_ns: u64,
}

fn default_period() -> u64 {
    DEFAULT_PERIOD_NS
}

fn parse_config(json: &str) -> PluginResult<TimerConfig> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| PluginError::invalid_config(format!("invalid config JSON: {error}")))?;
    parse_config_value(&value)
}

fn parse_config_value(value: &serde_json::Value) -> PluginResult<TimerConfig> {
    if value.is_null() {
        return Ok(TimerConfig {
            period_ns: default_period(),
        });
    }
    let Some(object) = value.as_object() else {
        return Err(PluginError::invalid_config("config must be a JSON object"));
    };
    for key in object.keys() {
        if key != "period_ns" {
            return Err(PluginError::invalid_config(format!(
                "unknown field '{key}'"
            )));
        }
    }
    let period_ns = match object.get("period_ns") {
        None => default_period(),
        Some(value) => value
            .as_u64()
            .ok_or_else(|| PluginError::invalid_config("period_ns must be an unsigned integer"))?,
    };
    Ok(TimerConfig { period_ns })
}

// ── Static Component API wrapper ───────────────────────────────────────

use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::prelude::*;
use rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem;
use rhetsim_kit::rhetsim_core::irq::IrqKind;
use rhetsim_kit::{ComponentClass, ProfileDescriptor, Trace};

struct StaticTimerUnit {
    id: UnitId,
    model: Mutex<TimerModel>,
    clock: Clock,
    irq: IrqOutput,
}

impl StaticTimerUnit {
    fn sync_irq(&self, model: &TimerModel) {
        let asserted = model.expired(self.clock.now_ns());
        let _ = self.irq.set(asserted);
    }
}

impl Unit for StaticTimerUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        TIMER_KIND
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        if let Some(irq) = IrqOutput::resolve(ctx.irq_router, &self.id, "irq") {
            self.irq = irq;
        }
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        let mut model = self
            .model
            .lock()
            .map_err(|_| RhetError::Internal("timer model lock poisoned".to_string()))?;
        model.reset();
        self.sync_irq(&model);
        let _ = self.irq.lower();
        Ok(())
    }
}

rhetsim_kit::unit::unit_capabilities! {
    StaticTimerUnit {
        mem_target: |this| {
            Some(this)
        },
        irq_source_descs: |_this| Some({
            static DESCS: std::sync::OnceLock<Vec<IrqSourceDesc>> = std::sync::OnceLock::new();
            DESCS.get_or_init(|| {
                vec![IrqSourceDesc {
                    name: "irq".to_string(),
                    kind: IrqKind::LevelSensitive,
                }]
            })
        }),
    }
}

impl MemTarget for StaticTimerUnit {
    fn target_id(&self) -> u32 {
        0x5449_4d45
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        self.model
            .lock()
            .map(|model| model.mmio_size())
            .unwrap_or(0)
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let bytes = size_bytes(size)?;
        let mut model = self
            .model
            .lock()
            .map_err(|_| RhetError::Internal("timer model lock poisoned".to_string()))?;
        let value = model
            .read(offset, bytes, self.clock.now_ns())
            .map_err(RhetError::InvalidConfig)?;
        self.sync_irq(&model);
        Ok(value)
    }

    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        let bytes = size_bytes(size)?;
        let mut model = self
            .model
            .lock()
            .map_err(|_| RhetError::Internal("timer model lock poisoned".to_string()))?;
        model
            .write(offset, bytes, value, self.clock.now_ns())
            .map_err(RhetError::InvalidConfig)?;
        self.sync_irq(&model);
        Ok(())
    }
}

fn size_bytes(size: MemAccessSize) -> RhetResult<u32> {
    match size {
        MemAccessSize::U8 => Ok(1),
        MemAccessSize::U16 => Ok(2),
        MemAccessSize::U32 => Ok(4),
        MemAccessSize::U64 => Ok(8),
        MemAccessSize::U128 => Err(RhetError::InvalidAccessSize(16)),
    }
}

/// Build the static Component API class backed by [`TimerModel`].
pub fn static_timer_class() -> Result<ComponentClass, rhetsim_kit::ComponentError> {
    ComponentClass::builder(TIMER_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .explicit_caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
        .roles(&[ComponentRole::MmioDevice, ComponentRole::IrqSource])
        .profiles(&[ProfileDescriptor::new(
            "timer-v1",
            &["periodic"],
            "fixture timer profile",
        )])
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)])
        .config::<TimerConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<TimerConfig>()?;
            Ok(Box::new(StaticTimerUnit {
                id: ctx.id.clone(),
                model: Mutex::new(TimerModel::new(config.period_ns)),
                clock: ctx.clock(),
                irq: IrqOutput::default(),
            }))
        })
        .build()
}

// ── Static DMA wrapper (parity with the dynamic DMA fixture) ────────────

#[derive(Debug, Clone, Copy, Default)]
struct StaticDmaState {
    src: u64,
    dst: u64,
    len: u32,
    status: u32,
}

struct StaticDmaUnit {
    id: UnitId,
    state: Mutex<StaticDmaState>,
    dma_mem: Option<DmaPortGuestMem>,
    trace: Trace,
}

impl StaticDmaUnit {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, StaticDmaState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn run_copy(&self) {
        let (src, dst, len) = {
            let state = self.lock_state();
            (state.src, state.dst, state.len)
        };
        let result = match self.dma_mem.as_ref() {
            Some(memory) => memory
                .read_guest(src, len as usize)
                .and_then(|data| memory.write_guest(dst, &data)),
            None => Err(RhetError::InvalidState(
                "DMA is not available (no DMA memory bound to this unit)".to_string(),
            )),
        };
        let mut state = self.lock_state();
        match result {
            Ok(()) => {
                state.status = 1;
                self.trace.event("dma", "copy completed");
            }
            Err(error) => {
                state.status = 3;
                self.trace.event("dma", format!("copy failed: {error}"));
            }
        }
    }
}

impl Unit for StaticDmaUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        DMA_KIND
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        let dma_mem = if ctx
            .dma_ports
            .as_ref()
            .is_some_and(|lookup| lookup.has_ports())
            || ctx
                .translation_domains
                .as_ref()
                .is_some_and(|lookup| lookup.has_translation_domains())
        {
            let port_id = format!("{}.dma", self.id);
            let lookup = ctx
                .dma_ports
                .as_ref()
                .filter(|lookup| lookup.has_port(&port_id))
                .ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "unit '{}' (kind '{}'): DMA_INITIATOR requires boundary DMA port '{}' when the platform declares DMA ports or translation domains",
                        self.id, DMA_KIND, port_id
                    ))
                })?;
            Some(DmaPortGuestMem::new(Arc::clone(lookup), port_id, ctx.world))
        } else {
            ctx.mem_bus
                .clone()
                .map(|bus| DmaPortGuestMem::from_mem_bus(bus, ctx.world))
        };
        self.dma_mem = dma_mem;
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        *self.lock_state() = StaticDmaState::default();
        Ok(())
    }
}

rhetsim_kit::unit::unit_capabilities! {
    StaticDmaUnit {
        mem_target: |this| {
            Some(this)
        },
    }
}

impl MemTarget for StaticDmaUnit {
    fn target_id(&self) -> u32 {
        0x444d_4153
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        0x100
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let state = self.lock_state();
        let value = match offset {
            DMA_SRC => state.src,
            DMA_DST => state.dst,
            DMA_LEN => u64::from(state.len),
            DMA_STATUS => u64::from(state.status),
            DMA_GO => 0,
            _ => 0,
        };
        let size = size_bytes(size)?;
        mask_value(value, size).map_err(RhetError::InvalidConfig)
    }

    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        let size = size_bytes(size)?;
        let value = mask_value(value, size).map_err(RhetError::InvalidConfig)?;
        let execute = offset == DMA_GO && value & 1 != 0;
        {
            let mut state = self.lock_state();
            match offset {
                DMA_SRC => state.src = value,
                DMA_DST => state.dst = value,
                DMA_LEN => {
                    if value > 65_536 {
                        return Err(RhetError::InvalidConfig("DMA length too large".into()));
                    }
                    state.len = value as u32;
                }
                _ => {}
            }
        }
        if execute {
            self.run_copy();
        }
        Ok(())
    }
}

/// Build the static Component API class mirroring the dynamic DMA fixture.
pub fn static_dma_class() -> Result<ComponentClass, rhetsim_kit::ComponentError> {
    ComponentClass::builder(DMA_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .explicit_caps(UnitCaps::ADDRESSABLE)
        .roles(&[ComponentRole::MmioDevice, ComponentRole::DmaInitiator])
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)])
        .config_validator(|value| {
            if value.is_null() {
                return Ok(());
            }
            match value.as_object() {
                Some(object) if object.is_empty() => Ok(()),
                Some(_) => Err("DMA fixture config has no fields".to_string()),
                None => Err("config must be a JSON object".to_string()),
            }
        })
        .unit_factory(|ctx| {
            Ok(Box::new(StaticDmaUnit {
                id: ctx.id.clone(),
                state: Mutex::new(StaticDmaState::default()),
                dma_mem: None,
                trace: ctx.trace(DMA_KIND),
            }))
        })
        .build()
}

// ── Dynamic ABI v1 wrapper ──────────────────────────────────────────────

struct PluginTimerUnit {
    model: TimerModel,
    host: HostUnit,
    last_irq: bool,
}

impl PluginTimerUnit {
    fn sync_irq(&mut self) -> PluginResult<()> {
        let asserted = self.model.expired(self.host.now_ns());
        if asserted != self.last_irq {
            self.host.irq_set(0, asserted)?;
            self.last_irq = asserted;
        }
        Ok(())
    }
}

unsafe extern "C" fn plugin_create(
    _id: RhStr,
    config_json: RhStr,
    host: *const RhHostUnitV1,
    err: *mut RhErrorV1,
) -> *mut c_void {
    unsafe {
        guard_create(err, || {
            let host = HostUnit::from_raw(host)?;
            let text = config_json.to_str().map_err(|error| {
                PluginError::invalid_config(format!("config is not UTF-8: {error}"))
            })?;
            let config = parse_config(&text)?;
            let unit = Box::new(PluginTimerUnit {
                model: TimerModel::new(config.period_ns),
                host,
                last_irq: false,
            });
            Ok(Box::into_raw(unit) as *mut c_void)
        })
    }
}

unsafe extern "C" fn plugin_destroy(unit: *mut c_void) {
    guard_destroy(|| {
        if !unit.is_null() {
            unsafe {
                drop(Box::from_raw(unit as *mut PluginTimerUnit));
            }
        }
    });
}

unsafe extern "C" fn plugin_validate_config(config_json: RhStr, err: *mut RhErrorV1) -> i32 {
    unsafe {
        guard_status(err, || {
            let text = config_json.to_str().map_err(|error| {
                PluginError::invalid_config(format!("config is not UTF-8: {error}"))
            })?;
            parse_config(&text).map(|_| ())
        })
    }
}

unsafe extern "C" fn plugin_realize(unit: *mut c_void, err: *mut RhErrorV1) -> i32 {
    unsafe {
        guard_unit_status::<PluginTimerUnit>(unit, err, |state| {
            state.last_irq = state.model.expired(state.host.now_ns());
            state.host.irq_set(0, state.last_irq)
        })
    }
}

unsafe extern "C" fn plugin_reset(unit: *mut c_void, err: *mut RhErrorV1) -> i32 {
    unsafe {
        guard_unit_status::<PluginTimerUnit>(unit, err, |state| {
            state.model.reset();
            state.last_irq = false;
            state.host.irq_set(0, false)
        })
    }
}

unsafe extern "C" fn plugin_mmio_read(
    unit: *mut c_void,
    offset: u64,
    size: u32,
    value_out: *mut u64,
    err: *mut RhErrorV1,
) -> i32 {
    unsafe {
        guard_unit_value::<PluginTimerUnit>(unit, err, value_out, |state| {
            let now = state.host.now_ns();
            let value = state
                .model
                .read(offset, size, now)
                .map_err(PluginError::invalid_arg)?;
            state.sync_irq()?;
            Ok(value)
        })
    }
}

unsafe extern "C" fn plugin_mmio_write(
    unit: *mut c_void,
    offset: u64,
    size: u32,
    value: u64,
    err: *mut RhErrorV1,
) -> i32 {
    unsafe {
        guard_unit_status::<PluginTimerUnit>(unit, err, |state| {
            let now = state.host.now_ns();
            state
                .model
                .write(offset, size, value, now)
                .map_err(PluginError::invalid_arg)?;
            state.sync_irq()
        })
    }
}

unsafe extern "C" fn plugin_mmio_size(unit: *mut c_void) -> u64 {
    if unit.is_null() {
        return 0;
    }
    unsafe { (*(unit as *const PluginTimerUnit)).model.mmio_size() }
}

// ── DMA fixture class ───────────────────────────────────────────────────

/// DMA fixture component kind.
pub const DMA_KIND: &str = "fixture-plugin-dma";
const DMA_SCHEMA: &str = r#"{"$schema":"http://json-schema.org/draft-07/schema#","type":"object","properties":{},"additionalProperties":false}"#;
const DMA_SRC: u64 = 0x00;
const DMA_DST: u64 = 0x08;
const DMA_LEN: u64 = 0x10;
const DMA_GO: u64 = 0x14;
const DMA_STATUS: u64 = 0x18;

struct DmaUnit {
    host: HostUnit,
    src: u64,
    dst: u64,
    len: u32,
    status: u32,
}

fn parse_empty_config(json: &str) -> PluginResult<()> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| PluginError::invalid_config(format!("invalid config JSON: {error}")))?;
    if value.is_null() {
        return Ok(());
    }
    let Some(object) = value.as_object() else {
        return Err(PluginError::invalid_config("config must be a JSON object"));
    };
    if !object.is_empty() {
        return Err(PluginError::invalid_config(
            "DMA fixture config has no fields",
        ));
    }
    Ok(())
}

unsafe extern "C" fn dma_create(
    _id: RhStr,
    config_json: RhStr,
    host: *const RhHostUnitV1,
    err: *mut RhErrorV1,
) -> *mut c_void {
    unsafe {
        guard_create(err, || {
            let host = HostUnit::from_raw(host)?;
            let text = config_json.to_str().map_err(|error| {
                PluginError::invalid_config(format!("config is not UTF-8: {error}"))
            })?;
            parse_empty_config(&text)?;
            let unit = Box::new(DmaUnit {
                host,
                src: 0,
                dst: 0,
                len: 0,
                status: 0,
            });
            Ok(Box::into_raw(unit) as *mut c_void)
        })
    }
}

unsafe extern "C" fn dma_destroy(unit: *mut c_void) {
    guard_destroy(|| {
        if !unit.is_null() {
            unsafe {
                drop(Box::from_raw(unit as *mut DmaUnit));
            }
        }
    });
}

unsafe extern "C" fn dma_validate_config(config_json: RhStr, err: *mut RhErrorV1) -> i32 {
    unsafe {
        guard_status(err, || {
            let text = config_json.to_str().map_err(|error| {
                PluginError::invalid_config(format!("config is not UTF-8: {error}"))
            })?;
            parse_empty_config(&text)
        })
    }
}

unsafe extern "C" fn dma_reset(unit: *mut c_void, err: *mut RhErrorV1) -> i32 {
    unsafe {
        guard_unit_status::<DmaUnit>(unit, err, |state| {
            state.src = 0;
            state.dst = 0;
            state.len = 0;
            state.status = 0;
            Ok(())
        })
    }
}

unsafe extern "C" fn dma_mmio_read(
    unit: *mut c_void,
    offset: u64,
    size: u32,
    value_out: *mut u64,
    err: *mut RhErrorV1,
) -> i32 {
    unsafe {
        guard_unit_value::<DmaUnit>(unit, err, value_out, |state| {
            let value = match offset {
                DMA_SRC => state.src,
                DMA_DST => state.dst,
                DMA_LEN => u64::from(state.len),
                DMA_STATUS => u64::from(state.status),
                DMA_GO => 0,
                _ => 0,
            };
            mask_value(value, size).map_err(PluginError::invalid_arg)
        })
    }
}

unsafe extern "C" fn dma_mmio_write(
    unit: *mut c_void,
    offset: u64,
    size: u32,
    value: u64,
    err: *mut RhErrorV1,
) -> i32 {
    unsafe {
        guard_unit_status::<DmaUnit>(unit, err, |state| {
            let value = mask_value(value, size).map_err(PluginError::invalid_arg)?;
            match offset {
                DMA_SRC => state.src = value,
                DMA_DST => state.dst = value,
                DMA_LEN => {
                    if value > 65_536 {
                        return Err(PluginError::invalid_arg("DMA length too large"));
                    }
                    state.len = value as u32;
                }
                DMA_GO => {
                    let mut buf = vec![0u8; state.len as usize];
                    match state
                        .host
                        .dma_read(state.src, &mut buf)
                        .and_then(|()| state.host.dma_write(state.dst, &buf))
                    {
                        Ok(()) => {
                            state.status = 1;
                            state.host.trace("dma", "copy completed");
                        }
                        Err(error) => {
                            state.status = 3;
                            state
                                .host
                                .trace("dma", &format!("copy failed: {}", error.message));
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        })
    }
}

unsafe extern "C" fn dma_mmio_size(_unit: *mut c_void) -> u64 {
    0x100
}

static DMA_OPS: RhUnitOpsV1 = RhUnitOpsV1 {
    struct_size: size_of::<RhUnitOpsV1>() as u32,
    create: Some(dma_create),
    destroy: Some(dma_destroy),
    validate_config: Some(dma_validate_config),
    realize: None,
    reset: Some(dma_reset),
    mmio_read: Some(dma_mmio_read),
    mmio_write: Some(dma_mmio_write),
    mmio_size: Some(dma_mmio_size),
};

static DMA_CLASS: RhClassDescV1 = RhClassDescV1 {
    struct_size: size_of::<RhClassDescV1>() as u32,
    abi_major: RH_PLUGIN_ABI_MAJOR,
    abi_minor: RH_PLUGIN_ABI_MINOR,
    kind: RhStr::from_str(DMA_KIND),
    version: RhStr::from_str(env!("CARGO_PKG_VERSION")),
    category: RH_CATEGORY_IO,
    roles: RH_ROLE_MMIO_DEVICE | RH_ROLE_DMA_INITIATOR,
    caps: RH_CAP_ADDRESSABLE,
    fidelities: RH_FIDELITY_FUNCTIONAL,
    singleton: 0,
    concurrency: RH_CONCURRENCY_HOST_LOCKED,
    config_schema: RhStr::from_str(DMA_SCHEMA),
    irq_ports: RhStr::empty(),
    ops: &DMA_OPS,
    profiles: RhStr::empty(),
};

static PLUGIN_OPS: RhUnitOpsV1 = RhUnitOpsV1 {
    struct_size: size_of::<RhUnitOpsV1>() as u32,
    create: Some(plugin_create),
    destroy: Some(plugin_destroy),
    validate_config: Some(plugin_validate_config),
    realize: Some(plugin_realize),
    reset: Some(plugin_reset),
    mmio_read: Some(plugin_mmio_read),
    mmio_write: Some(plugin_mmio_write),
    mmio_size: Some(plugin_mmio_size),
};

static PLUGIN_CLASS: RhClassDescV1 = RhClassDescV1 {
    struct_size: size_of::<RhClassDescV1>() as u32,
    abi_major: RH_PLUGIN_ABI_MAJOR,
    abi_minor: RH_PLUGIN_ABI_MINOR,
    kind: RhStr::from_str(TIMER_KIND),
    version: RhStr::from_str(env!("CARGO_PKG_VERSION")),
    category: RH_CATEGORY_IO,
    roles: RH_ROLE_MMIO_DEVICE | RH_ROLE_IRQ_SOURCE,
    caps: RH_CAP_ADDRESSABLE | RH_CAP_IRQ_SOURCE,
    fidelities: RH_FIDELITY_FUNCTIONAL,
    singleton: 0,
    concurrency: RH_CONCURRENCY_HOST_LOCKED,
    config_schema: RhStr::from_str(CONFIG_SCHEMA),
    irq_ports: RhStr::from_str("irq"),
    ops: &PLUGIN_OPS,
    profiles: RhStr::from_str(PROFILES_JSON),
};

static PLUGIN_CLASSES: [RhClassDescV1; 2] = [PLUGIN_CLASS, DMA_CLASS];

static PLUGIN: RhPluginV1 = RhPluginV1 {
    struct_size: size_of::<RhPluginV1>() as u32,
    abi_major: RH_PLUGIN_ABI_MAJOR,
    abi_minor: RH_PLUGIN_ABI_MINOR,
    name: RhStr::from_str("fixture-plugin-timer"),
    version: RhStr::from_str(env!("CARGO_PKG_VERSION")),
    class_count: 2,
    classes: PLUGIN_CLASSES.as_ptr(),
};

fn plugin_entry(_host: &RhHostApiV1) -> PluginResult<*const RhPluginV1> {
    Ok(&PLUGIN)
}

export_plugin_entry!(plugin_entry);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_timer_expires_and_resets() {
        let mut model = TimerModel::new(100);
        assert_eq!(model.read(TIMER_STATUS, 4, 50).unwrap(), 0);
        model.write(TIMER_CTRL, 4, 1, 0).unwrap();
        assert_eq!(model.read(TIMER_STATUS, 4, 100).unwrap(), 1);
        assert_eq!(model.read(TIMER_COUNT, 4, 150).unwrap(), 150);
        model.reset();
        assert_eq!(model.read(TIMER_STATUS, 4, 1000).unwrap(), 0);
    }

    #[test]
    fn config_rejects_unknown_fields() {
        assert!(parse_config("{}").is_ok());
        assert!(parse_config(r#"{"period_ns": 42}"#).is_ok());
        assert!(parse_config(r#"{"unknown": 1}"#).is_err());
        assert!(parse_config(r#"{"period_ns": "x"}"#).is_err());
    }
}
