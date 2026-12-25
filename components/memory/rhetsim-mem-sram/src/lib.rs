//! SRAM memory component — Vec<u8> backed, implements Unit + MemTarget.

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::behavior::{ComponentBehavior, MemoryBehavior};
use rhetsim_kit::class::{
    ComponentCategory, ComponentClass, ComponentError, ConfidenceLevel, ModelDesc, ModelEvidence,
    ModelGuarantees,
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

struct SramInner {
    base: u64,
    data: RwLock<Vec<u8>>,
}

impl SramInner {
    fn size(&self) -> u64 {
        self.data.read_or_recover().len() as u64
    }

    fn reset(&self) {
        self.data.write_or_recover().fill(0);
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

    fn host_info(&self) -> (*mut u8, u64, u64) {
        let data = self.data.read_or_recover();
        (data.as_ptr() as *mut u8, self.base, data.len() as u64)
    }
}

/// Host-side view over an SRAM unit's storage.
struct SramHost {
    inner: Arc<SramInner>,
}

impl HostMemory for SramHost {
    fn base(&self) -> u64 {
        self.inner.base
    }

    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> RhetResult<()> {
        self.inner.read_bulk(offset, out)
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> RhetResult<()> {
        self.inner.write_bulk(offset, data)
    }

    fn host_info(&self) -> (*mut u8, u64, u64) {
        self.inner.host_info()
    }

    fn enable_mttcg_raw(&self) -> Option<DirectMemory> {
        None
    }
}

pub struct Sram {
    id: UnitId,
    inner: Arc<SramInner>,
    host: Arc<dyn HostMemory>,
}

impl Sram {
    pub fn new(id: &str, size: usize) -> Self {
        Self::with_base(id, size, 0)
    }

    pub fn with_base(id: &str, size: usize, base: u64) -> Self {
        let inner = Arc::new(SramInner {
            base,
            data: RwLock::new(vec![0u8; size]),
        });
        let host = Arc::new(SramHost {
            inner: Arc::clone(&inner),
        });
        Self {
            id: UnitId::new(id),
            inner,
            host,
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
        self.inner.reset();
        Ok(())
    }
}

unit_capabilities! {
    Sram {
        mem_target: |this| {
            Some(this)
        },
        host_memory: |this| {
            Some(this.host.clone())
        },
    }
}

impl MemTarget for Sram {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.inner.base
    }

    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        validate_access_size(size)?;
        let data = self.inner.data.read_or_recover();
        let Some((off, _)) = checked_range(offset, size as usize, data.len()) else {
            return Err(RhetError::AddressNotMapped(
                self.inner.base.saturating_add(offset),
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
        let mut data = self.inner.data.write_or_recover();
        let Some((off, _)) = checked_range(offset, size as usize, data.len()) else {
            return Err(RhetError::AddressNotMapped(
                self.inner.base.saturating_add(offset),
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
        self.inner.read_bulk(offset, buf)
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> RhetResult<()> {
        self.inner.write_bulk(offset, buf)
    }
}

/// Host-memory view of the SRAM unit.
impl HostMemory for Sram {
    fn base(&self) -> u64 {
        self.inner.base
    }

    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> RhetResult<()> {
        self.inner.read_bulk(offset, out)
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> RhetResult<()> {
        self.inner.write_bulk(offset, data)
    }

    fn host_info(&self) -> (*mut u8, u64, u64) {
        self.inner.host_info()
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
                        "SRAM accounting declaration only (not wired into the MemBus access path); default latency/bandwidth parameters are architectural assumptions shared with MemoryTiming, not measurements",
                    )
                    .reference(
                        "components/memory/rhetsim-mem-sram/src/lib.rs and foundation/rhetsim-core/src/mem.rs (MemoryTiming)",
                    )
                    .confidence(ConfidenceLevel::Low, None),
                ),
        ])
        .config::<SramConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<SramConfig>()?;
            let size_bytes = match config.size {
                Some(size) => size,
                None => config
                    .size_kb
                    .unwrap_or(64)
                    .checked_mul(1024)
                    .ok_or_else(|| {
                        RhetError::InvalidConfig("SRAM size_kb overflows bytes".to_string())
                    })?,
            };
            rhetsim_kit::behavior::validate_memory_size(size_bytes)
                .map_err(RhetError::InvalidConfig)?;
            let size = usize::try_from(size_bytes).map_err(|_| {
                RhetError::InvalidConfig(format!(
                    "SRAM size {size_bytes} does not fit host usize"
                ))
            })?;
            let base = config.base.unwrap_or(0);
            Ok(Box::new(Sram::with_base(ctx.id.as_str(), size, base)))
        })
        .build()
}

rhetsim_kit::register_component!(sram_class, SRAM_CLASS_REGISTRATION);
