//! Host-side access to a guest memory object.
//!
//! Boot code, dumps and MTTCG need operations that are not part of the guest
//! MMIO contract: raw byte copies, host pointer information and the direct
//! memory handle. Keeping this trait in core lets the catalog expose memory
//! components without leaking concrete types into the CLI.

use crate::error::OmniResult;
use crate::mem::DirectMemory;
use crate::wake::WakeHook;

/// Host-side console view of a UART-like component.
pub trait ConsoleIo: Send + Sync {
    /// Drain bytes produced by the guest.
    fn take_output(&self) -> Vec<u8>;
    /// Queue bytes for the guest to read.
    fn push_input(&self, data: &[u8]);
    /// Whether queued input is pending.
    fn has_input(&self) -> bool;
    /// Mirror guest output directly to the process console.
    fn set_console(&self, enable: bool);
    /// Install or clear the MTTCG wake hint.
    fn set_wake_hook(&self, hook: Option<WakeHook>);
}

/// Kind of terminal request raised by a guest-facing shutdown endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitKind {
    /// Guest requested a clean power-off.
    PowerOff,
    /// Guest requested a platform reset/reboot.
    Reset,
    /// Guest reported a terminal failure.
    Failure,
}

/// One terminal request raised by a guest-facing shutdown endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitRequest {
    /// Requested terminal transition.
    pub kind: ExitKind,
    /// Optional guest-provided exit/failure code.
    pub code: Option<u32>,
}

/// Host-side view of a component that accepts guest exit/power/reset requests.
pub trait ShutdownSink: Send + Sync {
    /// Consume the pending terminal request, if any.
    fn take_exit_request(&self) -> Option<ExitRequest>;
}

/// Control interface for a device driven by another peripheral (for example
/// an I2C camera sensor's stream-enable hook).
pub trait StreamControl: Send + Sync {
    /// Enable or disable streaming.
    fn set_streaming(&self, enabled: bool);
}

/// Generic run-limit control exposed by devices that can stop producing work
/// after a requested number of frames/jobs.
pub trait BootLimit: Send + Sync {
    /// Set the limit (0 = unlimited).
    fn set_limit(&self, limit: u64);
}

/// Host-side view of a guest memory backing store.
pub trait HostMemory: Send + Sync {
    /// Guest physical base address.
    fn base(&self) -> u64;
    /// Backing-store size in bytes.
    fn size(&self) -> u64;
    /// Copy `out.len()` bytes at guest offset `offset`.
    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> OmniResult<()>;
    /// Write bytes at guest offset `offset`.
    fn write_bytes(&self, offset: u64, data: &[u8]) -> OmniResult<()>;
    /// Host pointer, guest base and size of the backing store.
    fn host_info(&self) -> (*mut u8, u64, u64);
    /// Enable the MTTCG raw fast path, if the backing store is suitable.
    fn enable_mttcg_raw(&self) -> Option<DirectMemory>;
    /// Clear the backing store to zeroes (used across guest reboots).
    fn clear(&self) -> OmniResult<()> {
        let chunk = 64 * 1024usize;
        let zeros = vec![0u8; chunk.min(self.size() as usize).max(1)];
        let mut offset = 0u64;
        while offset < self.size() {
            let len = u64::from(zeros.len() as u32).min(self.size() - offset) as usize;
            self.write_bytes(offset, &zeros[..len])?;
            offset += len as u64;
        }
        Ok(())
    }
}
