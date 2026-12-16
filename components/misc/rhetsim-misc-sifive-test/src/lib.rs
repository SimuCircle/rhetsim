//! SiFive test finisher for the QEMU `virt` machine.
//!
//! QEMU's virt board exposes a test finisher at `0x100000`. The DTB describes
//! it as a `syscon` device with `syscon-poweroff` (`0x5555`) and
//! `syscon-reboot` (`0x7777`) consumers; OpenSBI's generic platform binds
//! those nodes and implements SBI system reset through them, which is how
//! Linux performs poweroff and reboot. The simulator observes the write here
//! and stops or restarts the machine.

use rhetsim_component::rhetsim_core::error::OmniResult;
use rhetsim_component::rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_component::rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_component::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

/// Finisher address on the QEMU `virt` machine.
pub const SIFIVE_TEST_BASE: u64 = 0x10_0000;
/// Finisher MMIO window size.
pub const SIFIVE_TEST_SIZE: u64 = 0x1000;

const FINISHER_FAIL: u32 = 0x3333;
const FINISHER_PASS: u32 = 0x5555;
const FINISHER_RESET: u32 = 0x7777;

const REQUEST_NONE: u8 = 0;
const REQUEST_POWEROFF: u8 = 1;
const REQUEST_FAILURE: u8 = 2;
const REQUEST_RESET: u8 = 3;

/// A terminal request written by the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetRequest {
    /// `0x5555`: shut down successfully.
    PowerOff,
    /// `0x3333`: report failure.
    Failure,
    /// `0x7777`: reset the machine.
    Reset,
}

/// SiFive test finisher.
pub struct SiFiveTest {
    request: AtomicU8,
    stop: Mutex<Option<Arc<AtomicBool>>>,
}

impl Default for SiFiveTest {
    fn default() -> Self {
        Self::new()
    }
}

impl SiFiveTest {
    pub fn new() -> Self {
        Self {
            request: AtomicU8::new(REQUEST_NONE),
            stop: Mutex::new(None),
        }
    }

    /// Build a finisher that also raises `stop` on a terminal write, so both
    /// the sequential and MTTCG run loops can terminate promptly.
    pub fn with_stop(stop: Arc<AtomicBool>) -> Self {
        let test = Self::new();
        test.set_stop(stop);
        test
    }

    /// Install or clear the per-boot stop flag.
    pub fn set_stop(&self, stop: Arc<AtomicBool>) {
        *self.stop.lock().unwrap_or_else(|e| e.into_inner()) = Some(stop);
    }

    /// Clear the pending terminal request (used on reboot).
    pub fn reset_state(&self) {
        self.request.store(REQUEST_NONE, Ordering::Release);
    }

    /// Peek at the pending request without consuming it.
    pub fn request(&self) -> Option<ResetRequest> {
        Self::decode(self.request.load(Ordering::Acquire))
    }

    /// Consume the pending request.
    pub fn take_request(&self) -> Option<ResetRequest> {
        Self::decode(self.request.swap(REQUEST_NONE, Ordering::AcqRel))
    }

    fn decode(code: u8) -> Option<ResetRequest> {
        match code {
            REQUEST_POWEROFF => Some(ResetRequest::PowerOff),
            REQUEST_FAILURE => Some(ResetRequest::Failure),
            REQUEST_RESET => Some(ResetRequest::Reset),
            _ => None,
        }
    }

    fn request_code(&self, code: u8) {
        // Keep the first request; a later write cannot override it.
        let _ =
            self.request
                .compare_exchange(REQUEST_NONE, code, Ordering::AcqRel, Ordering::Relaxed);
        if let Some(stop) = self.stop.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            stop.store(true, Ordering::Release);
        }
    }
}

impl MemTarget for SiFiveTest {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        SIFIVE_TEST_SIZE
    }

    fn read(&self, _offset: u64, _size: MemAccessSize) -> OmniResult<u64> {
        Ok(0)
    }

    fn write(&self, offset: u64, _size: MemAccessSize, value: u64) -> OmniResult<()> {
        if offset == 0 {
            match value as u32 {
                FINISHER_FAIL => self.request_code(REQUEST_FAILURE),
                FINISHER_PASS => self.request_code(REQUEST_POWEROFF),
                FINISHER_RESET => self.request_code(REQUEST_RESET),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_finisher_values() {
        for (value, expected) in [
            (FINISHER_PASS, ResetRequest::PowerOff),
            (FINISHER_FAIL, ResetRequest::Failure),
            (FINISHER_RESET, ResetRequest::Reset),
        ] {
            let test = SiFiveTest::new();
            test.write(0, MemAccessSize::U32, value as u64).unwrap();
            assert_eq!(test.request(), Some(expected));
            assert_eq!(test.take_request(), Some(expected));
            assert_eq!(test.request(), None);
        }
    }

    #[test]
    fn keeps_the_first_request() {
        let test = SiFiveTest::new();
        test.write(0, MemAccessSize::U32, FINISHER_RESET as u64)
            .unwrap();
        test.write(0, MemAccessSize::U32, FINISHER_PASS as u64)
            .unwrap();
        assert_eq!(test.take_request(), Some(ResetRequest::Reset));
    }

    #[test]
    fn ignores_unknown_and_offset_writes() {
        let test = SiFiveTest::new();
        test.write(0, MemAccessSize::U32, 0x1234).unwrap();
        test.write(4, MemAccessSize::U32, FINISHER_PASS as u64)
            .unwrap();
        assert_eq!(test.request(), None);
    }

    #[test]
    fn raises_the_stop_flag() {
        let stop = Arc::new(AtomicBool::new(false));
        let test = SiFiveTest::with_stop(stop.clone());
        test.write(0, MemAccessSize::U32, FINISHER_PASS as u64)
            .unwrap();
        assert!(stop.load(Ordering::Acquire));
    }

    #[test]
    fn reads_as_zero() {
        let test = SiFiveTest::new();
        assert_eq!(test.read(0, MemAccessSize::U32).unwrap(), 0);
        assert_eq!(test.size(), SIFIVE_TEST_SIZE);
    }
}

/// Catalog-built SiFive test finisher unit.
pub struct SiFiveTestUnit {
    id: UnitId,
    inner: Arc<SiFiveTest>,
}

impl SiFiveTestUnit {
    /// Wrap a shared finisher under the unit id from the manifest.
    pub fn new(id: impl Into<String>, inner: Arc<SiFiveTest>) -> Self {
        Self {
            id: UnitId::new(id),
            inner,
        }
    }

    /// Shared finisher handle.
    pub fn inner(&self) -> Arc<SiFiveTest> {
        Arc::clone(&self.inner)
    }
}

impl Unit for SiFiveTestUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-misc-sifive-test"
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self.inner.as_ref())
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.inner.reset_state();
        Ok(())
    }

    fn shared_handle(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        Some(Arc::clone(&self.inner) as Arc<dyn Any + Send + Sync>)
    }
}

/// Component class metadata and factory for the SiFive test finisher.
pub fn sifive_test_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-misc-sifive-test", ComponentCategory::Misc)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE)
        .roles(&[ComponentRole::MmioDevice])
        .unit_factory(|ctx| {
            Ok(Box::new(SiFiveTestUnit::new(
                ctx.id.as_str(),
                Arc::new(SiFiveTest::new()),
            )))
        })
        .build()
}

rhetsim_component::register_component!(sifive_test_class, SIFIVE_TEST_CLASS_REGISTRATION);
