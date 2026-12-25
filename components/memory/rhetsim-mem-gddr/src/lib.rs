//! GDDR memory component — Vec<u8> backed, implements Unit + MemTarget.
//! Adds channel count and bandwidth parameters for future timing simulation.

use rhetsim_kit::behavior::{ComponentBehavior, MemoryBehavior};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::{validate_access_size, MemAccessSize, MemTarget};
use rhetsim_kit::sync::RwLockExt;
use rhetsim_kit::unit::{unit_capabilities, Unit, UnitId};
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use std::sync::RwLock;

/// Validate a guest `offset` plus `nbytes` against a backing buffer length.
fn checked_range(offset: u64, nbytes: usize, len: usize) -> Option<(usize, usize)> {
    let start = usize::try_from(offset).ok()?;
    let end = start.checked_add(nbytes)?;
    (end <= len).then_some((start, end))
}

pub struct Gddr {
    id: UnitId,
    base: u64,
    data: RwLock<Vec<u8>>,
    channels: u32,
    bandwidth_gbps: u32,
}

impl Gddr {
    pub fn new(id: &str, size: usize) -> Self {
        Self {
            id: UnitId::new(id),
            base: 0,
            data: RwLock::new(vec![0u8; size]),
            channels: 8,
            bandwidth_gbps: 448,
        }
    }

    pub fn with_base(id: &str, size: usize, base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            data: RwLock::new(vec![0u8; size]),
            channels: 8,
            bandwidth_gbps: 448,
        }
    }

    /// Store experimental GDDR channel/bandwidth declarations.
    ///
    /// These parameters are not applied to the MemTarget access path yet.
    pub fn with_timing(mut self, channels: u32, bandwidth_gbps: u32) -> Self {
        self.channels = channels;
        self.bandwidth_gbps = bandwidth_gbps;
        self
    }

    pub fn channels(&self) -> u32 {
        self.channels
    }
    pub fn bandwidth_gbps(&self) -> u32 {
        self.bandwidth_gbps
    }
}

impl Unit for Gddr {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-mem-gddr"
    }

    fn reset(&mut self) -> RhetResult<()> {
        let mut data = self.data.write_or_recover();
        data.fill(0);
        Ok(())
    }
}

unit_capabilities! {
    Gddr {
        mem_target: |this| {
            Some(this)
        },
    }
}

impl MemTarget for Gddr {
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

/// Component class metadata and memory factory for GDDR.
pub fn gddr_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-mem-gddr", ComponentCategory::Memory)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(ComponentBehavior::new().with_memory(MemoryBehavior {}))
        .unit_caps::<Gddr>()
        .roles(&[ComponentRole::Memory])
        .unit_factory(|ctx| {
            let size_bytes = rhetsim_kit::behavior::memory_size_from_config(ctx.config)
                .unwrap_or(64 * 1024 * 1024);
            rhetsim_kit::behavior::validate_memory_size(size_bytes)
                .map_err(RhetError::InvalidConfig)?;
            let size = usize::try_from(size_bytes).map_err(|_| {
                RhetError::InvalidConfig(format!("GDDR size {size_bytes} does not fit host usize"))
            })?;
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            Ok(Box::new(Gddr::with_base(ctx.id.as_str(), size, base)))
        })
        .build()
}

rhetsim_kit::register_component!(gddr_class, GDDR_CLASS_REGISTRATION);
