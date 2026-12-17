//! Boundary-owned DMA port contract (A5).
//!
//! Components consume DMA through the cloneable [`DmaPortClient`] handle and
//! the value types in this module; the platform-owned [`DmaPort`] runtime and
//! its registry live in `rhetsim-realizer`.

use crate::boundary::BoundarySideId;
use crate::registry::DomainPath;
use rhetsim_core::dma_port::{DmaFault, DmaPortGuestMem, DmaPortLookup};
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::{RealizeCtx, UnitId};
use std::sync::Arc;

/// Direction of one DMA access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaDirection {
    /// Memory to requester.
    Read,
    /// Requester to memory.
    Write,
}

/// Requester identity of a DMA port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmaRequester {
    /// Boundary side that issues the accesses.
    pub side: BoundarySideId,
    /// Domain of that side.
    pub domain: DomainPath,
    /// Device unit when the side names one.
    pub unit: Option<UnitId>,
    /// Requester/stream id used for translation and visibility.
    pub stream: u32,
}

/// One DMA access request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmaRequest {
    /// IOVA (or PA for identity ports).
    pub iova: u64,
    /// Access length in bytes.
    pub len: u64,
    /// Access direction.
    pub direction: DmaDirection,
    /// Issuing security world.
    pub world: SecurityWorld,
    /// Caller tag echoed in the completion.
    pub tag: u64,
}

impl DmaRequest {
    /// Build a request with tag zero and the normal world.
    pub fn new(iova: u64, len: u64, direction: DmaDirection) -> Self {
        Self {
            iova,
            len,
            direction,
            world: SecurityWorld::Normal,
            tag: 0,
        }
    }
}

/// Outcome of a DMA access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaStatus {
    /// Access completed.
    Ok,
    /// No translation covers the IOVA.
    TranslationFault,
    /// The translation or security attributes deny the access.
    PermissionDenied,
    /// The target bus could not serve the access.
    TargetFault,
    /// The port has no target bus bound yet.
    NotReady,
    /// The port was reset and is disabled.
    Reset,
    /// The request cannot be represented by this port.
    NotSupported,
}

/// Completion of one DMA access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmaCompletion {
    /// Access outcome.
    pub status: DmaStatus,
    /// Bytes transferred.
    pub bytes: u64,
    /// Translated physical address (zero on translation faults).
    pub pa: u64,
    /// Requester identity.
    pub requester: DmaRequester,
    /// Caller tag, echoed.
    pub tag: u64,
}

/// Accumulated port counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DmaPortStats {
    /// Successful reads.
    pub reads: u64,
    /// Successful writes.
    pub writes: u64,
    /// Failed accesses.
    pub faults: u64,
    /// Bytes transferred by successful accesses.
    pub bytes: u64,
}

/// Cloneable component-side handle for one boundary-owned DMA port.
#[derive(Clone)]
pub struct DmaPortClient {
    lookup: Arc<dyn DmaPortLookup>,
    id: String,
}

impl DmaPortClient {
    /// Create a client for `id` over `lookup`.
    pub fn new(lookup: Arc<dyn DmaPortLookup>, id: impl Into<String>) -> Self {
        Self {
            lookup,
            id: id.into(),
        }
    }

    /// Resolve a client from a realize context, if it exposes DMA ports.
    pub fn from_ctx(ctx: &RealizeCtx<'_>, id: impl Into<String>) -> Option<Self> {
        ctx.dma_ports
            .as_ref()
            .map(|lookup| Self::new(Arc::clone(lookup), id))
    }

    /// Port id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Guest-memory view routed through this DMA port.
    pub fn guest_mem(&self) -> DmaPortGuestMem {
        DmaPortGuestMem::new(
            Arc::clone(&self.lookup),
            self.id.clone(),
            SecurityWorld::Normal,
        )
    }

    /// Rebind this port's requester stream/endpoint id.
    pub fn set_stream(&self, stream: u32) -> Result<(), DmaFault> {
        self.lookup.dma_set_stream(&self.id, stream)
    }

    /// Read `len` bytes at `iova`.
    pub fn read_bytes(
        &self,
        iova: u64,
        len: usize,
        world: SecurityWorld,
    ) -> Result<Vec<u8>, DmaFault> {
        self.lookup
            .dma_read(&self.id, iova, len, world)
            .map(|(data, _)| data)
    }

    /// Write `data` at `iova`, returning the translated PA.
    pub fn write_bytes(
        &self,
        iova: u64,
        data: &[u8],
        world: SecurityWorld,
    ) -> Result<u64, DmaFault> {
        self.lookup.dma_write(&self.id, iova, data, world)
    }

    /// Read one little-endian u32.
    pub fn read_u32(&self, iova: u64, world: SecurityWorld) -> Result<u32, DmaFault> {
        let data = self.read_bytes(iova, 4, world)?;
        Ok(u32::from_le_bytes(
            data.as_slice().try_into().expect("4-byte read"),
        ))
    }

    /// Write one little-endian u32.
    pub fn write_u32(&self, iova: u64, value: u32, world: SecurityWorld) -> Result<(), DmaFault> {
        self.write_bytes(iova, &value.to_le_bytes(), world)
            .map(|_| ())
    }

    /// Reset the port and invalidate its translation stream.
    pub fn reset(&self) -> Result<(), DmaFault> {
        self.lookup.dma_reset(&self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_core::security::SecurityWorld;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    struct MockLookup(AtomicU64);

    impl DmaPortLookup for MockLookup {
        fn dma_read(
            &self,
            port: &str,
            iova: u64,
            len: usize,
            _world: SecurityWorld,
        ) -> Result<(Vec<u8>, u64), DmaFault> {
            self.0.fetch_add(1, Ordering::SeqCst);
            assert_eq!(port, "dev0.dma0");
            Ok((vec![0u8; len], iova))
        }

        fn dma_write(
            &self,
            port: &str,
            iova: u64,
            data: &[u8],
            _world: SecurityWorld,
        ) -> Result<u64, DmaFault> {
            self.0.fetch_add(1, Ordering::SeqCst);
            assert_eq!(port, "dev0.dma0");
            assert_eq!(data.len(), 4);
            Ok(iova)
        }

        fn dma_reset(&self, port: &str) -> Result<(), DmaFault> {
            self.0.fetch_add(1, Ordering::SeqCst);
            assert_eq!(port, "dev0.dma0");
            Ok(())
        }
    }

    #[test]
    fn client_forwards_to_the_lookup() {
        let lookup: Arc<dyn DmaPortLookup> = Arc::new(MockLookup(AtomicU64::new(0)));
        let client = DmaPortClient::new(lookup, "dev0.dma0");
        assert_eq!(client.id(), "dev0.dma0");
        let data = client
            .read_bytes(0x1000, 8, SecurityWorld::Normal)
            .expect("read");
        assert_eq!(data.len(), 8);
        let pa = client
            .write_bytes(0x2000, &[1, 2, 3, 4], SecurityWorld::Normal)
            .expect("write");
        assert_eq!(pa, 0x2000);
        assert_eq!(
            client.read_u32(0x3000, SecurityWorld::Normal).expect("u32"),
            0
        );
        client
            .write_u32(0x4000, 7, SecurityWorld::Normal)
            .expect("u32 write");
        client.reset().expect("reset");
    }
}
