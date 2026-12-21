//! Process signal handling for graceful interactive monitor shutdown.

use std::sync::atomic::{AtomicI32, Ordering};

static SHUTDOWN_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn handle_shutdown_signal(signal: libc::c_int) {
    // Async-signal-safe: only an atomic store.
    SHUTDOWN_SIGNAL.store(signal, Ordering::SeqCst);
}

/// Install SIGINT/SIGTERM handlers that latch a graceful shutdown request.
pub(crate) fn install_shutdown_handlers() {
    let handler = handle_shutdown_signal as *const () as libc::sighandler_t;
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: `action` is zero-initialized and fully populated before
        // sigaction; the handler is async-signal-safe.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handler;
            libc::sigemptyset(&mut action.sa_mask);
            action.sa_flags = 0;
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

/// Clear any previously latched shutdown signal.
pub(crate) fn reset_shutdown_signal() {
    SHUTDOWN_SIGNAL.store(0, Ordering::SeqCst);
}

/// Consume a latched shutdown signal, if one arrived.
pub(crate) fn take_shutdown_signal() -> Option<i32> {
    let signal = SHUTDOWN_SIGNAL.swap(0, Ordering::SeqCst);
    (signal != 0).then_some(signal)
}
