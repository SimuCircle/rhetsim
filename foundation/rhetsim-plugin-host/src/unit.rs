//! Plugin unit wrapper bridging the host Unit/MemTarget contracts to plugin ops.

use super::error::{catch_panic, take_error};
use super::host::{enter_error_context, HostEnv};
use super::library::PluginLibrary;
use rhetsim_core::dma_port::DmaPortGuestMem;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::irq::{IrqKind, IrqSourceDesc};
use rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_plugin_abi::*;
use std::ffi::c_void;
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
pub(super) struct UnitOps {
    pub(super) create: unsafe extern "C" fn(
        id: RhStr,
        config_json: RhStr,
        host: *const RhHostUnitV1,
        err: *mut RhErrorV1,
    ) -> *mut c_void,
    pub(super) destroy: unsafe extern "C" fn(unit: *mut c_void),
    pub(super) validate_config:
        Option<unsafe extern "C" fn(config_json: RhStr, err: *mut RhErrorV1) -> i32>,
    pub(super) realize: Option<unsafe extern "C" fn(unit: *mut c_void, err: *mut RhErrorV1) -> i32>,
    pub(super) reset: Option<unsafe extern "C" fn(unit: *mut c_void, err: *mut RhErrorV1) -> i32>,
    pub(super) mmio_read: Option<
        unsafe extern "C" fn(
            unit: *mut c_void,
            offset: u64,
            size: u32,
            value_out: *mut u64,
            err: *mut RhErrorV1,
        ) -> i32,
    >,
    pub(super) mmio_write: Option<
        unsafe extern "C" fn(
            unit: *mut c_void,
            offset: u64,
            size: u32,
            value: u64,
            err: *mut RhErrorV1,
        ) -> i32,
    >,
    pub(super) mmio_size: Option<unsafe extern "C" fn(unit: *mut c_void) -> u64>,
}

impl UnitOps {
    pub(super) fn from_abi(ops: &RhUnitOpsV1) -> Option<Self> {
        Some(Self {
            create: ops.create?,
            destroy: ops.destroy?,
            validate_config: ops.validate_config,
            realize: ops.realize,
            reset: ops.reset,
            mmio_read: ops.mmio_read,
            mmio_write: ops.mmio_write,
            mmio_size: ops.mmio_size,
        })
    }
}

fn irq_descs(ports: &[String]) -> Vec<IrqSourceDesc> {
    ports
        .iter()
        .map(|name| IrqSourceDesc {
            name: name.clone(),
            kind: IrqKind::LevelSensitive,
        })
        .collect()
}

struct PluginUnit {
    id: UnitId,
    kind: &'static str,
    handle: *mut c_void,
    ops: UnitOps,
    env: Arc<HostEnv>,
    irq_descs: Vec<IrqSourceDesc>,
    caps: UnitCaps,
    dma_initiator: bool,
    _library: Arc<PluginLibrary>,
}

// The ABI requires plugins to declare THREAD_SAFE or HOST_LOCKED; the host
// serializes MMIO through the Unit mutex and host callbacks are synchronized.
// SAFETY: plugin handles are created and used under the Unit mutex; the
// concurrency declaration guarantees plugin-side synchronization.
unsafe impl Send for PluginUnit {}
// SAFETY: see the Send impl above; host callbacks are synchronized.
unsafe impl Sync for PluginUnit {}

impl Drop for PluginUnit {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `handle` was returned by the plugin's `create` callback
            // and is destroyed exactly once here.
            if let Err(message) = catch_panic(|| unsafe { (self.ops.destroy)(self.handle) }) {
                tracing::warn!(
                    target: "rhetsim.plugin",
                    unit = %self.id,
                    "plugin destroy panicked: {message}"
                );
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

pub(super) fn create_plugin_unit(
    ctx: &rhetsim_kit::ComponentBuildCtx<'_>,
    kind: &'static str,
    ops: UnitOps,
    irq_ports: Vec<String>,
    caps: UnitCaps,
    dma_initiator: bool,
    library: Arc<PluginLibrary>,
) -> RhetResult<Box<dyn Unit>> {
    let clock = ctx.clock();
    let irq_descs = irq_descs(&irq_ports);
    let env = HostEnv::new(
        kind,
        ctx.id.as_str(),
        clock,
        ctx.trace_sink.clone(),
        irq_descs.len(),
        dma_initiator,
    );
    let config_json = if ctx.config.is_null() {
        "{}".to_string()
    } else {
        serde_json::to_string(ctx.config)
            .map_err(|error| RhetError::InvalidConfig(format!("serialize config: {error}")))?
    };
    let id_text = ctx.id.as_str().to_string();
    let mut bytes = [0u8; 512];
    let mut error = RhErrorV1::with_buffer(&mut bytes);
    // SAFETY: the ABI table and `env` stay alive for the call; `id_text` and
    // `config_json` are valid for the duration and `error` is a local buffer.
    let error_ptr = &mut error as *mut RhErrorV1;
    let handle = match catch_panic(|| {
        let _guard = enter_error_context(error_ptr);
        // SAFETY: the ABI table and `env` stay alive for the call; `id_text`
        // and `config_json` are valid for the duration and `error_ptr` is the
        // host-owned local error buffer.
        unsafe {
            (ops.create)(
                RhStr::from_str(&id_text),
                RhStr::from_str(&config_json),
                &env.api,
                error_ptr,
            )
        }
    }) {
        Ok(handle) => handle,
        Err(payload) => {
            error.set(RH_ERR_PANIC, &payload);
            std::ptr::null_mut()
        }
    };
    let code = if error.code != 0 { error.code } else { RH_OK };
    if handle.is_null() || code != RH_OK {
        if !handle.is_null() {
            // Defensive cleanup: a failing create must not leak a handle it
            // partially allocated before returning an error status.
            if let Err(message) = catch_panic(|| unsafe { (ops.destroy)(handle) }) {
                tracing::warn!(
                    target: "rhetsim.plugin",
                    unit = %ctx.id,
                    "plugin destroy after failed create panicked: {message}"
                );
            }
        }
        let message = take_error(&error, &bytes, "plugin create returned null");
        let message = if code == RH_ERR_PANIC {
            format!("plugin panicked: {message}")
        } else {
            message
        };
        return Err(if code == RH_ERR_INVALID_CONFIG {
            RhetError::InvalidConfig(format!(
                "unit '{}' (plugin kind '{kind}'): {message}",
                ctx.id
            ))
        } else {
            RhetError::RealizeFailed(format!(
                "unit '{}' (plugin kind '{kind}') create failed: {message}",
                ctx.id
            ))
        });
    }
    Ok(Box::new(PluginUnit {
        id: ctx.id.clone(),
        kind,
        handle,
        ops,
        env,
        irq_descs,
        caps,
        dma_initiator,
        _library: library,
    }))
}

fn map_plugin_status(code: i32, message: String, offset: Option<u64>) -> RhetError {
    match code {
        RH_ERR_NOT_SUPPORTED => RhetError::NotSupported("plugin operation"),
        RH_ERR_INVALID_CONFIG => RhetError::InvalidConfig(message),
        RH_ERR_INVALID_ARG => RhetError::InvalidConfig(message),
        RH_ERR_ADDRESS => RhetError::AddressNotMapped(offset.unwrap_or(0)),
        RH_ERR_IRQ => RhetError::IrqNotFound(message),
        RH_ERR_BUSY => RhetError::Busy(message),
        RH_ERR_INVALID_STATE => RhetError::InvalidState(message),
        RH_ERR_PANIC => RhetError::Internal(format!("plugin panicked: {message}")),
        _ => RhetError::Internal(format!("plugin error {code}: {message}")),
    }
}

fn call_plugin_status(
    context: &str,
    offset: Option<u64>,
    call: impl FnOnce(*mut RhErrorV1) -> i32,
) -> RhetResult<()> {
    let mut bytes = [0u8; 512];
    let mut error = RhErrorV1::with_buffer(&mut bytes);
    let error_ptr = &mut error as *mut RhErrorV1;
    let status = match catch_panic(|| {
        let _guard = enter_error_context(error_ptr);
        call(error_ptr)
    }) {
        Ok(status) => status,
        Err(payload) => {
            error.set(RH_ERR_PANIC, &payload);
            RH_ERR_PANIC
        }
    };
    let code = if error.code != 0 { error.code } else { status };
    if code == RH_OK {
        Ok(())
    } else {
        let message = format!(
            "{context}: {}",
            take_error(&error, &bytes, &format!("plugin error code {code}"))
        );
        Err(map_plugin_status(code, message, offset))
    }
}

impl Unit for PluginUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        self.kind
    }

    fn realize(&mut self, ctx: &mut RealizeCtx<'_>) -> RhetResult<()> {
        let mut irq_lines = Vec::with_capacity(self.irq_descs.len());
        for desc in &self.irq_descs {
            let line = ctx
                .irq_router
                .get_line(&self.id, &desc.name)
                .map_err(|error| {
                    RhetError::IrqNotFound(format!(
                        "unit '{}' IRQ port '{}': {error}",
                        self.id, desc.name
                    ))
                })?;
            irq_lines.push(Some(line));
        }
        let dma_mem = if self.dma_initiator {
            let port_id = format!("{}.dma", self.id);
            if let Some(lookup) = ctx
                .dma_ports
                .as_ref()
                .filter(|lookup| lookup.has_port(&port_id))
            {
                Some(DmaPortGuestMem::new(Arc::clone(lookup), port_id, ctx.world))
            } else if ctx
                .dma_ports
                .as_ref()
                .is_some_and(|lookup| lookup.has_ports())
                || ctx
                    .translation_domains
                    .as_ref()
                    .is_some_and(|lookup| lookup.has_translation_domains())
            {
                return Err(RhetError::InvalidConfig(format!(
                    "unit '{}' (plugin kind '{}'): DMA_INITIATOR requires boundary DMA port '{}' when the platform declares DMA ports or translation domains",
                    self.id, self.kind, port_id
                )));
            } else {
                ctx.mem_bus
                    .clone()
                    .map(|bus| DmaPortGuestMem::from_mem_bus(bus, ctx.world))
            }
        } else {
            None
        };
        {
            let mut state = self.env.state.lock_or_recover();
            state.dma_mem = dma_mem;
            state.irq_lines = irq_lines;
        }
        if let Some(realize) = self.ops.realize {
            let handle = self.handle;
            call_plugin_status(&format!("unit '{}' realize", self.id), None, |error| {
                // SAFETY: `handle` is the live plugin unit handle and `error`
                // is a local host error buffer.
                unsafe { realize(handle, error) }
            })?;
        }
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        if let Some(reset) = self.ops.reset {
            let handle = self.handle;
            call_plugin_status(&format!("unit '{}' reset", self.id), None, |error| {
                // SAFETY: `handle` is the live plugin unit handle and `error`
                // is a local host error buffer.
                unsafe { reset(handle, error) }
            })?;
        }
        Ok(())
    }
}

rhetsim_core::unit_capabilities! {
    PluginUnit {
        mem_target: |this| {
            this.caps
                .contains(UnitCaps::ADDRESSABLE)
                .then_some(this as &dyn MemTarget)
        },
        irq_source_descs: |this| {
            this.caps
                .contains(UnitCaps::IRQ_SOURCE)
                .then_some(&this.irq_descs[..])
        },
    }
}

impl MemTarget for PluginUnit {
    fn target_id(&self) -> u32 {
        0x504c_5547
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        match self.ops.mmio_size {
            // SAFETY: `self.handle` is the live plugin unit handle.
            Some(size) => match catch_panic(|| unsafe { size(self.handle) }) {
                Ok(value) => value,
                Err(message) => {
                    tracing::warn!(
                        target: "rhetsim.plugin",
                        unit = %self.id,
                        "plugin mmio_size panicked: {message}"
                    );
                    0
                }
            },
            None => 0,
        }
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let Some(read) = self.ops.mmio_read else {
            return Err(RhetError::NotSupported("plugin MMIO read"));
        };
        let width = access_bytes(size)?;
        let handle = self.handle;
        let mut value = 0u64;
        call_plugin_status(
            &format!("unit '{}' MMIO read 0x{offset:x}", self.id),
            Some(offset),
            |error| {
                // SAFETY: `handle` is live and `value`/`error` are local
                // writable buffers.
                unsafe { read(handle, offset, width, &mut value, error) }
            },
        )?;
        Ok(value)
    }

    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        let Some(write) = self.ops.mmio_write else {
            return Err(RhetError::NotSupported("plugin MMIO write"));
        };
        let width = access_bytes(size)?;
        let handle = self.handle;
        call_plugin_status(
            &format!("unit '{}' MMIO write 0x{offset:x}", self.id),
            Some(offset),
            |error| {
                // SAFETY: `handle` is live and `error` is a local writable
                // buffer.
                unsafe { write(handle, offset, width, value, error) }
            },
        )
    }
}

fn access_bytes(size: MemAccessSize) -> RhetResult<u32> {
    match size {
        MemAccessSize::U8 => Ok(1),
        MemAccessSize::U16 => Ok(2),
        MemAccessSize::U32 => Ok(4),
        MemAccessSize::U64 => Ok(8),
        MemAccessSize::U128 => Err(RhetError::InvalidAccessSize(16)),
    }
}
