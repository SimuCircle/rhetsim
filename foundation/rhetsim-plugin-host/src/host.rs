//! Host environment and ABI callbacks exposed to plugins.

use rhetsim_core::dma_port::DmaPortGuestMem;
use rhetsim_core::irq::IrqLine;
use rhetsim_core::mem::GuestMem;
use rhetsim_core::sync::MutexExt;
use rhetsim_kit::Clock;
use rhetsim_plugin_abi::*;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Mutex, OnceLock, Weak};

static LIVE_ENVS: OnceLock<Mutex<BTreeMap<usize, Weak<HostEnv>>>> = OnceLock::new();

fn live_envs() -> &'static Mutex<BTreeMap<usize, Weak<HostEnv>>> {
    LIVE_ENVS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

#[derive(Clone, Copy)]
struct ErrorContext {
    error: usize,
    message: usize,
    capacity: usize,
}

const EMPTY_ERROR_CONTEXT: ErrorContext = ErrorContext {
    error: 0,
    message: 0,
    capacity: 0,
};

thread_local! {
    /// Error buffer owned by the host for the plugin callback currently on
    /// this thread. Host callbacks write through `err` only when both the
    /// `RhErrorV1` pointer and its message view match the values captured when
    /// the host installed the buffer; plugin-supplied fields are never trusted.
    static CURRENT_HOST_ERROR: Cell<ErrorContext> = const { Cell::new(EMPTY_ERROR_CONTEXT) };
}

/// Scopes the host-owned error buffer pointer for host callbacks invoked by
/// the plugin callback currently on this thread.
pub(super) struct ErrorContextGuard {
    previous: ErrorContext,
}

impl Drop for ErrorContextGuard {
    fn drop(&mut self) {
        CURRENT_HOST_ERROR.with(|cell| cell.set(self.previous));
    }
}

pub(super) fn enter_error_context(error: *mut RhErrorV1) -> ErrorContextGuard {
    let current = if error.is_null() {
        EMPTY_ERROR_CONTEXT
    } else {
        // SAFETY: the host owns the local `RhErrorV1` installed for the
        // current callback and keeps it alive for the guard's lifetime.
        let error = unsafe { &*error };
        ErrorContext {
            error: error as *const RhErrorV1 as usize,
            message: error.message as usize,
            capacity: error.message_capacity,
        }
    };
    let previous = CURRENT_HOST_ERROR.with(|cell| cell.replace(current));
    ErrorContextGuard { previous }
}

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
    pub(super) dma_mem: Option<DmaPortGuestMem>,
    pub(super) irq_lines: Vec<Option<IrqLine>>,
}

pub(super) struct HostEnv {
    pub(super) api: RhHostUnitV1,
    kind: String,
    unit: String,
    clock: Clock,
    /// Whether the class declared `DMA_INITIATOR`; non-DMA classes are
    /// rejected by the host DMA callbacks.
    dma_initiator: bool,
    trace_sink: Option<Arc<dyn rhetsim_kit::TraceSink>>,
    pub(super) state: Mutex<HostState>,
}

// SAFETY: HostEnv is shared only through the live registry and Arc; its
// mutable state is Mutex-protected, and the immutable API/clock/trace fields
// are thread-safe for synchronized host callbacks.
unsafe impl Send for HostEnv {}
// SAFETY: shared callbacks access only synchronized state or immutable data.
unsafe impl Sync for HostEnv {}

impl HostEnv {
    pub(super) fn new(
        kind: &'static str,
        unit: &str,
        clock: Clock,
        trace_sink: Option<Arc<dyn rhetsim_kit::TraceSink>>,
        irq_ports: usize,
        dma_initiator: bool,
    ) -> Arc<Self> {
        let mut env = Arc::new(Self {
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
            dma_initiator,
            trace_sink,
            state: Mutex::new(HostState {
                dma_mem: None,
                irq_lines: vec![None; irq_ports],
            }),
        });
        let pointer = Arc::as_ptr(&env) as *mut c_void;
        Arc::get_mut(&mut env)
            .expect("new host environment is uniquely owned")
            .api
            .userdata = pointer;
        live_envs()
            .lock_or_recover()
            .insert(pointer as usize, Arc::downgrade(&env));
        env
    }
}

impl Drop for HostEnv {
    fn drop(&mut self) {
        let key = self as *const HostEnv as usize;
        live_envs().lock_or_recover().remove(&key);
    }
}

/// Look up the live [`HostEnv`] by the opaque pointer handed to the plugin.
///
/// The pointer is compared against the registry of live host environments
/// instead of being dereferenced; forged or already-destroyed pointers return
/// `None`.
fn lookup_env(userdata: *mut c_void) -> Option<Arc<HostEnv>> {
    if userdata.is_null() {
        return None;
    }
    let key = userdata as usize;
    let mut live = live_envs().lock_or_recover();
    let env = match live.get(&key) {
        Some(weak) => weak.upgrade(),
        None => None,
    };
    if env.is_none() {
        live.remove(&key);
    }
    env
}

fn set_error(error: *mut RhErrorV1, code: i32, message: &str) -> i32 {
    let current = CURRENT_HOST_ERROR.with(|cell| cell.get());
    if !error.is_null() && error as usize == current.error {
        // SAFETY: `current` names the host-owned error buffer installed by
        // `enter_error_context` for this callback; it is a valid `RhErrorV1`
        // with a bounded host buffer. Message pointer/capacity must still match
        // the host-owned values because the plugin may have rewritten them.
        unsafe {
            let error = &mut *error;
            error.code = code;
            error.message_length = 0;
            if current.message != 0
                && error.message as usize == current.message
                && error.message_capacity == current.capacity
                && current.capacity > 0
                && current.capacity <= RH_MAX_ERROR_BYTES
            {
                let copy = message.len().min(current.capacity);
                std::ptr::copy_nonoverlapping(message.as_ptr(), current.message as *mut u8, copy);
                error.message_length = copy;
            }
        }
    }
    code
}

unsafe extern "C" fn host_now_ns(userdata: *mut c_void) -> u64 {
    lookup_env(userdata)
        .map(|env| env.clock.now_ns())
        .unwrap_or(0)
}

unsafe extern "C" fn host_trace_emit(userdata: *mut c_void, category: RhStr, message: RhStr) {
    let Some(env) = lookup_env(userdata) else {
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
    let Some(env) = lookup_env(userdata) else {
        return set_error(error, RH_ERR_INVALID_ARG, "invalid host userdata");
    };
    if !env.dma_initiator {
        return set_error(
            error,
            RH_ERR_NOT_SUPPORTED,
            "DMA is not available: class did not declare RH_ROLE_DMA_INITIATOR",
        );
    }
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
    let Some(memory) = env.state.lock_or_recover().dma_mem.clone() else {
        return set_error(
            error,
            RH_ERR_DMA,
            "DMA is not available (no DMA memory bound to this unit)",
        );
    };
    match memory.read_guest(addr, len) {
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
    let Some(env) = lookup_env(userdata) else {
        return set_error(error, RH_ERR_INVALID_ARG, "invalid host userdata");
    };
    if !env.dma_initiator {
        return set_error(
            error,
            RH_ERR_NOT_SUPPORTED,
            "DMA is not available: class did not declare RH_ROLE_DMA_INITIATOR",
        );
    }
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
    let Some(memory) = env.state.lock_or_recover().dma_mem.clone() else {
        return set_error(
            error,
            RH_ERR_DMA,
            "DMA is not available (no DMA memory bound to this unit)",
        );
    };
    let bytes = if len == 0 {
        &[][..]
    } else {
        // SAFETY: `data` is non-null, range-checked, length-bounded and
        // readable for `len` bytes per the host callback contract.
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    match memory.write_guest(addr, bytes) {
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
    let Some(env) = lookup_env(userdata) else {
        return set_error(error, RH_ERR_INVALID_ARG, "invalid host userdata");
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
        return set_error(
            error,
            RH_ERR_IRQ,
            &format!("IRQ line {line_index} is not connected"),
        );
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
