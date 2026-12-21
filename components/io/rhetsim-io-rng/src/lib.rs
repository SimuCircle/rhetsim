//! K230 true random number generator (`canaan,k230-rng`).
//!
//! The vendor driver (`drivers/char/hw_random/k230-rng.c`) reads only the
//! 32-bit data register at offset `0x2a0` of the `trng@91213000` window. The
//! model answers with a deterministic xorshift64* sequence, so the guest sees
//! fresh data on every read while boot remains reproducible.

use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{unit_capabilities, Unit, UnitId};
use std::sync::Mutex;

/// Data register read by `k230_rng_read()`.
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
pub const TRNG_DATA_OFFSET: u64 = 0x2A0;
/// MMIO window. The DTB declares 0x2ac bytes; the unit maps a full page.
pub const RNG_WINDOW_SIZE: u64 = 0x1000;

/// A memory-mapped K230 TRNG.
pub struct Rng {
    id: UnitId,
    base: u64,
    state: Mutex<u64>,
}

impl Rng {
    pub fn new(id: &str, base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            state: Mutex::new(0x9E37_79B9_7F4A_7C15),
        }
    }

    fn next_u32(&self) -> u32 {
        let mut state = self.state.lock_or_recover();
        let mut x = *state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *state = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    }
}

impl Unit for Rng {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-io-rng"
    }
}

unit_capabilities! {
    Rng {
        mem_target: |this| {
            Some(this)
        },
    }
}

impl MemTarget for Rng {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        RNG_WINDOW_SIZE
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        if offset == TRNG_DATA_OFFSET {
            let value = self.next_u32() as u64;
            let width = size as usize;
            Ok(if width >= 4 {
                value
            } else {
                value & ((1u64 << (8 * width)) - 1)
            })
        } else {
            // PUF control/status registers are not modeled.
            Ok(0)
        }
    }

    fn write(&self, _offset: u64, _size: MemAccessSize, _value: u64) -> RhetResult<()> {
        Ok(())
    }
}

/// Typed manifest configuration for the K230 TRNG.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct RngConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
}

/// Component class metadata and factory for the K230 TRNG.
pub fn rng_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-rng", ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<Rng>()
        .roles(&[ComponentRole::MmioDevice])
        .fidelities(&[rhetsim_kit::backend::timing::FidelityLevel::Functional])
        .models(&[rhetsim_kit::class::ModelDesc::new(
            "functional",
            rhetsim_kit::backend::timing::FidelityLevel::Functional,
        )])
        .config::<RngConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<RngConfig>()?;
            let base = config.base.unwrap_or(0x9121_3000);
            Ok(Box::new(Rng::new(ctx.id.as_str(), base)))
        })
        .build()
}

rhetsim_kit::register_component!(rng_class, RNG_CLASS_REGISTRATION);
