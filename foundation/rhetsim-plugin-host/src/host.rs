//! Host environment and ABI callbacks exposed to plugins.

use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::irq::IrqLine;
use rhetsim_core::sync::MutexExt;
use rhetsim_kit::Clock;
use rhetsim_plugin_abi::*;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Mutex};

fn bounded_text(raw: RhStr) -> Option<String> {
    if raw.len > RH_MAX_TEXT_BYTES || (raw.len > 0 && raw.data.is_null()) {
        return None;
    }
    if raw.len == 0 {
        return Some(String::new());
    }
    // SAFETY: the view is non-null and bounded to the ABI text limit; the
    // plugin keeps the bytes readable for the callback duration.
    Some(unsafe { raw.to_string_lossy() })
}

pub(super) unsafe extern "C" fn host_log(level: u32, message: RhStr) {
    let Some(text) = bounded_text(message) else {
        tracing::warn!(
            target: "rhetsim.plugin",
            "ignored plugin log callback with an invalid text view"
        );
        return;
    };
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
        // SAFETY: the plugin supplies a null or live error out-buffer; only
        // write message bytes when its capacity is ABI-bounded.
        unsafe {
            let error = &mut *error;
            error.code = code;
            error.message_length = 0;
            if !error.message.is_null()
                && error.message_capacity > 0
                && error.message_capacity <= RH_MAX_ERROR_BYTES
            {
                let copy = message.len().min(error.message_capacity);
                std::ptr::copy_nonoverlapping(message.as_ptr(), error.message as *mut u8, copy);
                error.message_length = copy;
            }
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
    let (Some(category), Some(message)) = (bounded_text(category), bounded_text(message)) else {
        return;
    };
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
    if len > RH_MAX_DMA_BYTES {
        return set_error(
            error,
            RH_ERR_INVALID_ARG,
            "DMA read length exceeds the ABI limit",
        );
    }
    if len > 0 && buf.is_null() {
        return set_error(error, RH_ERR_INVALID_ARG, "null DMA read buffer");
    }
    if len > 0 && (buf as usize).checked_add(len).is_none() {
        return set_error(error, RH_ERR_INVALID_ARG, "DMA read buffer range overflows");
    }
    if addr.checked_add(len as u64).is_none() {
        return set_error(error, RH_ERR_ADDRESS, "DMA read address overflows");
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
            if bytes.len() < len {
                return set_error(error, RH_ERR_DMA, "DMA read returned a short buffer");
            }
            if len > 0 {
                // SAFETY: `buf` is non-null, range-checked and writable for
                // `len` bytes per the host callback contract; `bytes` owns its
                // allocation and has at least `len` bytes.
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
    if len > RH_MAX_DMA_BYTES {
        return set_error(
            error,
            RH_ERR_INVALID_ARG,
            "DMA write length exceeds the ABI limit",
        );
    }
    if len > 0 && data.is_null() {
        return set_error(error, RH_ERR_INVALID_ARG, "null DMA write data");
    }
    if len > 0 && (data as usize).checked_add(len).is_none() {
        return set_error(error, RH_ERR_INVALID_ARG, "DMA write data range overflows");
    }
    if addr.checked_add(len as u64).is_none() {
        return set_error(error, RH_ERR_ADDRESS, "DMA write address overflows");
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
        // SAFETY: `data` is non-null, range-checked, length-bounded and
        // readable for `len` bytes per the host callback contract.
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
