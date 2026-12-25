//! DMA client handle for component authors.
//!
//! Wraps the unit's initiator memory bus so components do not reach into
//! `RealizeCtx` directly and DMA accesses carry the correct initiator id
//! (IOMMU/checker visibility).

use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::error::RhetResult;
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::RealizeCtx;
use std::sync::Arc;

/// Bounded DMA access to the component's memory bus.
#[derive(Clone)]
pub struct DmaClient {
    bus: Arc<MemBus>,
    initiator: u32,
    world: SecurityWorld,
}

impl DmaClient {
    /// Build a client for one initiator in one world.
    pub fn new(bus: Arc<MemBus>, initiator: u32, world: SecurityWorld) -> Self {
        Self {
            bus,
            initiator,
            world,
        }
    }

    /// Build a client from a realize context, when the unit has a bus.
    pub fn from_ctx(ctx: &RealizeCtx<'_>, initiator: u32) -> Option<Self> {
        ctx.mem_bus
            .clone()
            .map(|bus| Self::new(bus, initiator, ctx.world))
    }

    /// Initiator id used for accesses.
    pub fn initiator(&self) -> u32 {
        self.initiator
    }

    /// Security world enforced on accesses.
    pub fn world(&self) -> SecurityWorld {
        self.world
    }

    /// Read `len` bytes.
    pub fn read_bytes(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        self.bus.read_bytes(addr, len, self.initiator, self.world)
    }

    /// Write `data` bytes.
    pub fn write_bytes(&self, addr: u64, data: &[u8]) -> RhetResult<()> {
        self.bus.write_bytes(addr, data, self.initiator, self.world)
    }

    /// Read one little-endian u32.
    pub fn read_u32(&self, addr: u64) -> RhetResult<u32> {
        self.bus
            .dma_read(addr, MemAccessSize::U32, self.initiator, self.world)
            .map(|value| value as u32)
    }

    /// Write one little-endian u32.
    pub fn write_u32(&self, addr: u64, value: u32) -> RhetResult<()> {
        self.bus.dma_write(
            addr,
            MemAccessSize::U32,
            u64::from(value),
            self.initiator,
            self.world,
        )
    }
}
