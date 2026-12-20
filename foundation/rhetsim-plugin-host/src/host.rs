//! Host environment and ABI callbacks exposed to plugins.

use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::irq::IrqLine;
use rhetsim_core::sync::MutexExt;
use rhetsim_kit::Clock;
use rhetsim_plugin_abi::*;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Mutex};

pub(super) unsafe extern "C" fn host_log(level: u32, message: RhStr) {
    // SAFETY: the plugin passes a borrowed string view valid for the
    // callback duration; the copy owns the result.
    let text = unsafe { message.to_string_lossy() };
    match level {
        RH_LOG_ERROR => tracing::error!(target: "rhetsim.plugin", "{text}"),
        RH_LOG_WARN => tracing::warn!(target: "rhetsim.plugin", "{text}"),
        RH_LOG_INFO => tracing::info!(target: "rhetsim.plugin", "{text}"),
        RH_LOG_DEBUG => tracing::debug!(target: "rhetsim.plugin", "{text}"),
        _ => tracing::trace!(target: "rhetsim.plugin", "{text}"),
    }
}

pub(super) struct HostState {
    pub(super) mem_bus: Option<Arc<MemBus>>,
    pub(super) irq_lines: Vec<Option<IrqLine>>,
}

pub(super) struct HostEnv {
    pub(super) api: RhHostUnitV1,
    kind: String,
    unit: String,
    clock: Clock,
    /// Security world the host unit was realized in; enforced on DMA.
    world: rhetsim_kit::security::SecurityWorld,
    trace_sink: Option<Arc<dyn rhetsim_kit::TraceSink>>,
    pub(super) state: Mutex<HostState>,
}

impl HostEnv {
    pub(super) fn new(
        kind: &'static str,
        unit: &str,
        clock: Clock,
        world: rhetsim_kit::security::SecurityWorld,
        trace_sink: Option<Arc<dyn rhetsim_kit::TraceSink>>,
        irq_ports: usize,
    ) -> Box<Self> {
        let mut env = Box::new(Self {
            api: RhHostUnitV1 {
                struct_size: size_of::<RhHostUnitV1>() as u32,
                abi_major: RH_PLUGIN_ABI_MAJOR,
                abi_minor: RH_PLUGIN_ABI_MINOR,
                userdata: std::ptr::null_mut(),
                now_ns: host_now_ns,
                trace_emit: host_trace_emit,
                dma_read: host_dma_read,
                dma_write: host_dma_write,
                irq_set: host_irq_set,
            },
            kind: kind.to_string(),
            unit: unit.to_string(),
            clock,
            world,
            trace_sink,
            state: Mutex::new(HostState {
                mem_bus: None,
                irq_lines: vec![None; irq_ports],
            }),
        });
        env.api.userdata = (&mut *env as *mut HostEnv) as *mut c_void;
        env
    }
}

/// Recover the [`HostEnv`] handed to a plugin callback.
///
/// # Safety
///
/// `userdata` must be the opaque pointer the host passed to the plugin's
/// `create` call and must still be alive (the host owns it for the plugin
/// lifetime).
unsafe fn env_from_raw<'a>(userdata: *mut c_void) -> Option<&'a HostEnv> {
    if userdata.is_null() {
        None
    } else {
        // SAFETY: the caller guarantees `userdata` is the live host-owned
        // `HostEnv` pointer passed to the plugin.
        Some(unsafe { &*(userdata as *const HostEnv) })
    }
}

fn set_error(error: *mut RhErrorV1, code: i32, message: &str) -> i32 {
    if !error.is_null() {
        // SAFETY: the host ABI passes a null or live host-owned error buffer.
        unsafe {
            (*error).set(code, message);
        }
    }
    code
}

unsafe extern "C" fn host_now_ns(userdata: *mut c_void) -> u64 {
    // SAFETY: `userdata` is the host environment pointer passed at create.
    unsafe { env_from_raw(userdata) }
        .map(|env| env.clock.now_ns())
        .unwrap_or(0)
}

unsafe extern "C" fn host_trace_emit(userdata: *mut c_void, category: RhStr, message: RhStr) {
    // SAFETY: `userdata` is the host environment pointer passed at create.
    let Some(env) = (unsafe { env_from_raw(userdata) }) else {
        return;
    };
    // SAFETY: the host provides valid `RhStr` views for this callback.
    let category = unsafe { category.to_string_lossy() };
    // SAFETY: same valid host-provided string view as `category`.
    let message = unsafe { message.to_string_lossy() };
    if let Some(sink) = &env.trace_sink {
        sink.emit(rhetsim_kit::TraceEvent {
            target: env.kind.clone(),
            unit: Some(env.unit.clone()),
            category,
            message,
        });
    } else {
        tracing::trace!(
            target: "rhetsim.plugin",
            kind = %env.kind,
            category = %category,
            "{message}"
        );
    }
}

unsafe extern "C" fn host_dma_read(
    userdata: *mut c_void,
    addr: u64,
    buf: *mut u8,
    len: usize,
    error: *mut RhErrorV1,
) -> i32 {
    // SAFETY: `userdata` is the host environment pointer passed at create.
    let Some(env) = (unsafe { env_from_raw(userdata) }) else {
        return set_error(error, RH_ERR_INVALID_ARG, "null host userdata");
    };
    if len > 0 && buf.is_null() {
        return set_error(error, RH_ERR_INVALID_ARG, "null DMA read buffer");
    }
    let Some(bus) = env.state.lock_or_recover().mem_bus.clone() else {
        return set_error(
            error,
            RH_ERR_DMA,
            "DMA is not available (no memory bus bound to this unit)",
        );
    };
    match bus.read_bytes(addr, len, 0, env.world) {
        Ok(bytes) => {
            if len > 0 {
                // SAFETY: `buf` is non-null and writable for `len` bytes per
                // the host callback contract; `bytes` owns its allocation.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, len);
                }
            }
            RH_OK
        }
        Err(failure) => set_error(error, RH_ERR_DMA, &failure.to_string()),
    }
}

unsafe extern "C" fn host_dma_write(
    userdata: *mut c_void,
    addr: u64,
    data: *const u8,
    len: usize,
    error: *mut RhErrorV1,
) -> i32 {
    // SAFETY: `userdata` is the host environment pointer passed at create.
    let Some(env) = (unsafe { env_from_raw(userdata) }) else {
        return set_error(error, RH_ERR_INVALID_ARG, "null host userdata");
    };
    if len > 0 && data.is_null() {
        return set_error(error, RH_ERR_INVALID_ARG, "null DMA write data");
    }
    let Some(bus) = env.state.lock_or_recover().mem_bus.clone() else {
        return set_error(
            error,
            RH_ERR_DMA,
            "DMA is not available (no memory bus bound to this unit)",
        );
    };
    let bytes = if len == 0 {
        &[][..]
    } else {
        // SAFETY: `data` is non-null and readable for `len` bytes per the
        // host callback contract.
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    match bus.write_bytes(addr, bytes, 0, env.world) {
        Ok(()) => RH_OK,
        Err(failure) => set_error(error, RH_ERR_DMA, &failure.to_string()),
    }
}

unsafe extern "C" fn host_irq_set(
    userdata: *mut c_void,
    line_index: u32,
    level: u32,
    error: *mut RhErrorV1,
) -> i32 {
    // SAFETY: `userdata` is the host environment pointer passed at create.
    let Some(env) = (unsafe { env_from_raw(userdata) }) else {
        return set_error(error, RH_ERR_INVALID_ARG, "null host userdata");
    };
    let line = {
        let state = env.state.lock_or_recover();
        match state.irq_lines.get(line_index as usize) {
            Some(line) => line.clone(),
            None => {
                return set_error(
                    error,
                    RH_ERR_INVALID_ARG,
                    &format!("IRQ line {line_index} is out of range"),
                );
            }
        }
    };
    let Some(line) = line else {
        // Unconnected lines behave like an unbound IrqOutput handle.
        return RH_OK;
    };
    let result = if level != 0 {
        line.raise()
    } else {
        line.lower()
    };
    match result {
        Ok(()) => RH_OK,
        Err(failure) => set_error(error, RH_ERR_IRQ, &failure.to_string()),
    }
}
