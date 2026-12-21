//! SRAM memory component — Vec<u8> backed, implements Unit + MemTarget.

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::behavior::{ComponentBehavior, MemoryBehavior};
use rhetsim_kit::class::{
    BuiltMemory, ComponentCategory, ComponentClass, ComponentError, ConfidenceLevel, ModelDesc,
    ModelEvidence, ModelGuarantees,
};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::host::HostMemory;
use rhetsim_kit::mem::{validate_access_size, DirectMemory, MemAccessSize, MemTarget};
use rhetsim_kit::sync::RwLockExt;
use rhetsim_kit::unit::{unit_capabilities, Unit, UnitId};
use std::sync::{Arc, RwLock};

/// Validate a guest `offset` plus `nbytes` against a backing buffer length.
fn checked_range(offset: u64, nbytes: usize, len: usize) -> Option<(usize, usize)> {
    let start = usize::try_from(offset).ok()?;
    let end = start.checked_add(nbytes)?;
    (end <= len).then_some((start, end))
}

pub struct Sram {
    id: UnitId,
    base: u64,
    data: RwLock<Vec<u8>>,
}

impl Sram {
    pub fn new(id: &str, size: usize) -> Self {
        Self {
            id: UnitId::new(id),
            base: 0,
            data: RwLock::new(vec![0u8; size]),
        }
    }

    pub fn with_base(id: &str, size: usize, base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            data: RwLock::new(vec![0u8; size]),
        }
    }
}

impl Unit for Sram {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-mem-sram"
    }

    fn reset(&mut self) -> RhetResult<()> {
        let mut data = self.data.write_or_recover();
        data.fill(0);
        Ok(())
    }
}

unit_capabilities! {
    Sram {
        mem_target: |this| {
            Some(this)
        },
    }
}

impl MemTarget for Sram {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.data.read_or_recover().len() as u64
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        validate_access_size(size)?;
        let data = self.data.read_or_recover();
        let Some((off, _)) = checked_range(offset, size as usize, data.len()) else {
            return Err(RhetError::AddressNotMapped(
                self.base.saturating_add(offset),
            ));
        };
        let val = match size {
            MemAccessSize::U8 => data[off] as u64,
            MemAccessSize::U16 => {
                let mut buf = [0u8; 2];
                buf.copy_from_slice(&data[off..off + 2]);
                u16::from_le_bytes(buf) as u64
            }
            MemAccessSize::U32 => {
                let mut buf = [0u8; 4];
                buf.copy_from_slice(&data[off..off + 4]);
                u32::from_le_bytes(buf) as u64
            }
            MemAccessSize::U64 => {
                let mut buf = [0u8; 8];
                buf.copy_from_slice(&data[off..off + 8]);
                u64::from_le_bytes(buf)
            }
            MemAccessSize::U128 => unreachable!("128-bit access rejected before read"),
        };
        Ok(val)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        validate_access_size(size)?;
        let mut data = self.data.write_or_recover();
        let Some((off, _)) = checked_range(offset, size as usize, data.len()) else {
            return Err(RhetError::AddressNotMapped(
                self.base.saturating_add(offset),
            ));
        };
        match size {
            MemAccessSize::U8 => data[off] = val as u8,
            MemAccessSize::U16 => data[off..off + 2].copy_from_slice(&(val as u16).to_le_bytes()),
            MemAccessSize::U32 => data[off..off + 4].copy_from_slice(&(val as u32).to_le_bytes()),
            MemAccessSize::U64 => data[off..off + 8].copy_from_slice(&val.to_le_bytes()),
            MemAccessSize::U128 => unreachable!("128-bit access rejected before write"),
        }
        Ok(())
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        let data = self.data.read_or_recover();
        let Some((off, end)) = checked_range(offset, buf.len(), data.len()) else {
            return Err(RhetError::AddressNotMapped(
                self.base.saturating_add(offset),
            ));
        };
        buf.copy_from_slice(&data[off..end]);
        Ok(())
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> RhetResult<()> {
        let mut data = self.data.write_or_recover();
        let Some((off, end)) = checked_range(offset, buf.len(), data.len()) else {
            return Err(RhetError::AddressNotMapped(
                self.base.saturating_add(offset),
            ));
        };
        data[off..end].copy_from_slice(buf);
        Ok(())
    }
}

/// Component configuration for SRAM.
impl HostMemory for Sram {
    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        MemTarget::size(self)
    }

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> RhetResult<()> {
        self.read_bulk(offset, out)
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> RhetResult<()> {
        self.write_bulk(offset, data)
    }

    fn host_info(&self) -> (*mut u8, u64, u64) {
        let data = self.data.read_or_recover();
        (data.as_ptr() as *mut u8, self.base, data.len() as u64)
    }

    fn enable_mttcg_raw(&self) -> Option<DirectMemory> {
        None
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_sram_config")]
pub struct SramConfig {
    /// Size in bytes.
    #[serde(default)]
    pub size: Option<u64>,
    /// Size in KiB; used when `size` is absent.
    #[serde(default)]
    pub size_kb: Option<u64>,
    /// Guest physical base address.
    #[serde(default)]
    pub base: Option<u64>,
}

fn validate_sram_config(config: &SramConfig) -> Result<(), String> {
    if config.size == Some(0) || config.size_kb == Some(0) {
        return Err("SRAM size must be non-zero".to_string());
    }
    Ok(())
}

/// Component class metadata and memory factory for SRAM.
pub fn sram_class() -> Result<ComponentClass, ComponentError> {
    const FIDELITIES: &[FidelityLevel] = &[FidelityLevel::Functional, FidelityLevel::Analytical];
    ComponentClass::builder("rhetsim-mem-sram", ComponentCategory::Memory)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(ComponentBehavior::new().with_memory(MemoryBehavior {}))
        .unit_caps::<Sram>()
        .roles(&[rhetsim_kit::ComponentRole::Memory])
        .fidelities(FIDELITIES)
        .models(&[
            ModelDesc::new("functional", FidelityLevel::Functional)
                .guarantees(ModelGuarantees::FUNCTIONAL),
            ModelDesc::new("analytical", FidelityLevel::Analytical)
                .guarantees(ModelGuarantees::ACCOUNTING)
                .evidence(
                    ModelEvidence::analytical(
                        "SRAM resource accounting profile; default latency/bandwidth parameters are architectural assumptions shared with MemoryTiming, not measurements",
                    )
                    .reference(
                        "components/memory/rhetsim-mem-sram/src/lib.rs and foundation/rhetsim-core/src/mem.rs (MemoryTiming)",
                    )
                    .confidence(ConfidenceLevel::Low, None),
                ),
        ])
        .config::<SramConfig>()
        .memory_factory(|ctx| {
            let config = ctx.config::<SramConfig>()?;
            let size = config
                .size
                .unwrap_or_else(|| config.size_kb.unwrap_or(64) * 1024)
                as usize;
            let base = config.base.unwrap_or(0);
            let sram = Arc::new(Sram::with_base(ctx.id.as_str(), size, base));
            let target: Arc<dyn MemTarget> = sram.clone();
            let host: Arc<dyn HostMemory> = sram;
            Ok(BuiltMemory {
                target,
                host: Some(host),
            })
        })
        .build()
}

rhetsim_kit::register_component!(sram_class, SRAM_CLASS_REGISTRATION);
