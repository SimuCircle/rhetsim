//! SiFive test finisher for the QEMU `virt` machine.
//!
//! QEMU's virt board exposes a test finisher at `0x100000`. The DTB describes
//! it as a `syscon` device with `syscon-poweroff` (`0x5555`) and
//! `syscon-reboot` (`0x7777`) consumers; OpenSBI's generic platform binds
//! those nodes and implements SBI system reset through them, which is how
//! Linux performs poweroff and reboot. The simulator observes the write here
//! and stops or restarts the machine.

pub mod system_desc;

use rhetsim_kit::error::RhetResult;
use rhetsim_kit::host::{ExitKind, ExitRequest, ShutdownSink};
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::unit::{unit_capabilities, Unit, UnitId};
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

/// Finisher address on the QEMU `virt` machine.
pub const SIFIVE_TEST_BASE: u64 = 0x10_0000;
/// Finisher MMIO window size.
pub const SIFIVE_TEST_SIZE: u64 = 0x1000;

pub const FINISHER_FAIL: u32 = 0x3333;
pub const FINISHER_PASS: u32 = 0x5555;
pub const FINISHER_RESET: u32 = 0x7777;

const REQUEST_NONE: u8 = 0;
const REQUEST_POWEROFF: u8 = 1;
const REQUEST_FAILURE: u8 = 2;
const REQUEST_RESET: u8 = 3;

/// SiFive test finisher.
pub struct SiFiveTest {
    request: AtomicU8,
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
        }
    }

    /// Clear the pending terminal request (used on reboot).
    pub fn reset_state(&self) {
        self.request.store(REQUEST_NONE, Ordering::Release);
    }

    /// Peek at the pending request without consuming it.
    pub fn request(&self) -> Option<ExitRequest> {
        Self::decode(self.request.load(Ordering::Acquire))
    }

    /// Consume the pending request.
    pub fn take_exit_request(&self) -> Option<ExitRequest> {
        Self::decode(self.request.swap(REQUEST_NONE, Ordering::AcqRel))
    }

    fn decode(code: u8) -> Option<ExitRequest> {
        let kind = match code {
            REQUEST_POWEROFF => ExitKind::PowerOff,
            REQUEST_FAILURE => ExitKind::Failure,
            REQUEST_RESET => ExitKind::Reset,
            _ => return None,
        };
        Some(ExitRequest { kind, code: None })
    }

    fn request_code(&self, code: u8) {
        // Keep the first request; a later write cannot override it.
        let _ =
            self.request
                .compare_exchange(REQUEST_NONE, code, Ordering::AcqRel, Ordering::Relaxed);
    }
}

impl ShutdownSink for SiFiveTest {
    fn take_exit_request(&self) -> Option<ExitRequest> {
        SiFiveTest::take_exit_request(self)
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

    fn read(&self, _offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
        Ok(0)
    }

    fn write(&self, offset: u64, _size: MemAccessSize, value: u64) -> RhetResult<()> {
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

    fn reset(&mut self) -> RhetResult<()> {
        self.inner.reset_state();
        Ok(())
    }
}

unit_capabilities! {
    SiFiveTestUnit {
        mem_target: |this| {
            Some(this.inner.as_ref())
        },
        shutdown_sink: |this| {
            Some(Arc::clone(&this.inner) as Arc<dyn ShutdownSink>)
        },
    }
}

/// Typed manifest configuration for the SiFive test finisher.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct SifiveTestConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
}

/// Component class metadata and factory for the SiFive test finisher.
pub fn sifive_test_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-misc-sifive-test", ComponentCategory::Misc)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(
            rhetsim_kit::behavior::ComponentBehavior::new().with_system_description(
                rhetsim_kit::system_desc::SystemDescriptionBehavior {
                    formats: system_desc::behavior_formats(),
                    interrupt_spec: None,
                },
            ),
        )
        .unit_caps::<SiFiveTestUnit>()
        .roles(&[
            ComponentRole::MmioDevice,
            ComponentRole::SystemDescriber,
            ComponentRole::ShutdownSink,
        ])
        .fidelities(&[rhetsim_kit::backend::timing::FidelityLevel::Functional])
        .models(&[rhetsim_kit::class::ModelDesc::new(
            "functional",
            rhetsim_kit::backend::timing::FidelityLevel::Functional,
        )])
        .config::<SifiveTestConfig>()
        .system_describer(system_desc::describer)
        .unit_factory(|ctx| {
            let _config = ctx.config::<SifiveTestConfig>()?;
            Ok(Box::new(SiFiveTestUnit::new(
                ctx.id.as_str(),
                Arc::new(SiFiveTest::new()),
            )))
        })
        .build()
}

rhetsim_kit::register_component!(sifive_test_class, SIFIVE_TEST_CLASS_REGISTRATION);
