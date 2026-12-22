//! Boundary-owned DMA port contract (A5).
//!
//! The runtime implementation lives in `rhetsim-kit`; this module holds
//! the core-visible lookup so `RealizeCtx` can expose ports to components
//! without a component dependency in `rhetsim-core`.

use crate::bus::mem_bus::MemBus;
use crate::error::{RhetError, RhetResult};
use crate::host::HostMemory;
use crate::mem::GuestMem;
use crate::security::SecurityWorld;
use std::sync::Arc;

/// Global single-request DMA byte limit, aligned with the plugin ABI
/// `RH_MAX_DMA_BYTES` (64 MiB). DMA port and bus byte-range helpers reject
/// larger requests before allocating or translating the whole range.
pub const MAX_DMA_BYTES: usize = 64 << 20;

/// Internal chunk size used when validating/copying a bounded DMA range.
pub const DMA_CHUNK_BYTES: usize = 1 << 20;

pub(crate) fn check_dma_len(kind: &str, len: usize) -> RhetResult<()> {
    if len > MAX_DMA_BYTES {
        return Err(RhetError::InvalidConfig(format!(
            "DMA {kind} length {len} exceeds the {MAX_DMA_BYTES}-byte cap"
        )));
    }
    Ok(())
}

/// Why a DMA port access could not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DmaFault {
    /// No translation covers the IOVA.
    Translation(u64),
    /// The translation exists but does not permit the access.
    Permission,
    /// The target bus could not serve the access.
    Target,
    /// The port has no target bus bound yet.
    NotReady,
    /// The port was reset and is disabled.
    Reset,
    /// No port is registered under this id.
    UnknownPort(String),
    /// The port does not support the request.
    NotSupported,
}

impl std::fmt::Display for DmaFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Translation(iova) => write!(f, "translation fault at {iova:#x}"),
            Self::Permission => f.write_str("permission denied"),
            Self::Target => f.write_str("target fault"),
            Self::NotReady => f.write_str("port has no target bus"),
            Self::Reset => f.write_str("port is reset"),
            Self::UnknownPort(id) => write!(f, "unknown DMA port '{id}'"),
            Self::NotSupported => f.write_str("request is not supported"),
        }
    }
}

impl std::error::Error for DmaFault {}

/// Lookup and access for boundary-owned DMA ports.
pub trait DmaPortLookup: Send + Sync {
    /// Read `len` bytes at `iova`, returning the data and the translated PA.
    fn dma_read(
        &self,
        port: &str,
        iova: u64,
        len: usize,
        world: SecurityWorld,
    ) -> Result<(Vec<u8>, u64), DmaFault>;

    /// Write `data` at `iova`, returning the translated PA.
    fn dma_write(
        &self,
        port: &str,
        iova: u64,
        data: &[u8],
        world: SecurityWorld,
    ) -> Result<u64, DmaFault>;

    /// Reset a port's translation state and disable it.
    fn dma_reset(&self, port: &str) -> Result<(), DmaFault>;

    /// Rebind the requester stream of `port` at runtime.
    ///
    /// Host adapters use this when the guest-visible requester id (for
    /// example a VIOT endpoint id) is derived from the runtime PCI BDF.
    fn dma_set_stream(&self, _port: &str, _stream: u32) -> Result<(), DmaFault> {
        Err(DmaFault::NotSupported)
    }

    /// Whether a DMA port registered under `port` exists.
    ///
    /// Implementations without registry introspection keep the default
    /// `false`; callers must treat `false` as fail-closed when deciding
    /// whether a unit can bind a boundary DMA port.
    fn has_port(&self, _port: &str) -> bool {
        false
    }

    /// Whether this lookup owns any registered DMA port.
    fn has_ports(&self) -> bool {
        false
    }
}

/// `GuestMem` view over a boundary-owned DMA port.
///
/// Device models keep using the `GuestMem` trait, while every access is routed
/// through [`DmaPortLookup`] (translation, security and target checks). Direct
/// constructors build an identity view for hosts that own raw memory and are
/// not attached to a manifest DMA port.
#[derive(Clone)]
pub struct DmaPortGuestMem {
    backing: Backing,
}

#[derive(Clone)]
enum Backing {
    Port {
        lookup: Arc<dyn DmaPortLookup>,
        port: String,
        world: SecurityWorld,
    },
    Guest(Arc<dyn GuestMem>),
    Host(Arc<dyn HostMemory>),
    Bus {
        bus: Arc<MemBus>,
        world: SecurityWorld,
    },
    Unavailable,
}

impl std::fmt::Debug for DmaPortGuestMem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmaPortGuestMem")
            .field("port", &self.port_id())
            .finish()
    }
}

impl PartialEq for DmaPortGuestMem {
    fn eq(&self, other: &Self) -> bool {
        match (&self.backing, &other.backing) {
            (
                Backing::Port {
                    lookup: a,
                    port: pa,
                    world: wa,
                },
                Backing::Port {
                    lookup: b,
                    port: pb,
                    world: wb,
                },
            ) => Arc::ptr_eq(a, b) && pa == pb && wa == wb,
            (Backing::Guest(a), Backing::Guest(b)) => Arc::ptr_eq(a, b),
            (Backing::Host(a), Backing::Host(b)) => Arc::ptr_eq(a, b),
            (Backing::Bus { bus: a, .. }, Backing::Bus { bus: b, .. }) => Arc::ptr_eq(a, b),
            (Backing::Unavailable, Backing::Unavailable) => true,
            _ => false,
        }
    }
}

impl Eq for DmaPortGuestMem {}

impl DmaPortGuestMem {
    /// Bind a guest-memory view to the boundary DMA port `port`.
    pub fn new(
        lookup: Arc<dyn DmaPortLookup>,
        port: impl Into<String>,
        world: SecurityWorld,
    ) -> Self {
        Self {
            backing: Backing::Port {
                lookup,
                port: port.into(),
                world,
            },
        }
    }

    /// Resolve a boundary DMA port from a realize context.
    pub fn from_ctx(ctx: &crate::unit::RealizeCtx<'_>, port: impl Into<String>) -> Option<Self> {
        ctx.dma_ports
            .as_ref()
            .map(|lookup| Self::new(Arc::clone(lookup), port, SecurityWorld::Normal))
    }

    /// Identity view over a guest-memory object (host/test adapter helper).
    pub fn from_guest_mem(mem: Arc<dyn GuestMem>) -> Self {
        Self {
            backing: Backing::Guest(mem),
        }
    }

    /// Identity view over a host-memory object (KVM/local host adapter helper).
    pub fn from_host_memory(memory: Arc<dyn HostMemory>) -> Self {
        Self {
            backing: Backing::Host(memory),
        }
    }

    /// Identity view over a domain memory bus (in-domain transport helper),
    /// enforced as `world` by the bus.
    pub fn from_mem_bus(bus: Arc<MemBus>, world: SecurityWorld) -> Self {
        Self {
            backing: Backing::Bus { bus, world },
        }
    }

    /// Placeholder view with no backing memory (slot factories built before
    /// a memory bus is injected).
    pub fn empty() -> Self {
        Self {
            backing: Backing::Unavailable,
        }
    }

    /// Boundary port id (or `"direct"` / `"host"` for identity views).
    pub fn port_id(&self) -> &str {
        match &self.backing {
            Backing::Port { port, .. } => port,
            Backing::Guest(_) => "direct",
            Backing::Host(_) => "host",
            Backing::Bus { .. } => "bus",
            Backing::Unavailable => "none",
        }
    }

    /// Security world used for boundary accesses.
    pub fn world(&self) -> SecurityWorld {
        match &self.backing {
            Backing::Port { world, .. } => *world,
            Backing::Bus { world, .. } => *world,
            _ => SecurityWorld::Normal,
        }
    }

    /// Rebind the underlying boundary port's requester stream.
    pub fn set_stream(&self, stream: u32) -> Result<(), DmaFault> {
        match &self.backing {
            Backing::Port { lookup, port, .. } => lookup.dma_set_stream(port, stream),
            _ => Err(DmaFault::NotSupported),
        }
    }
}

fn port_fault(fault: DmaFault, addr: u64) -> RhetError {
    match fault {
        DmaFault::Translation(iova) => RhetError::AddressNotMapped(iova),
        DmaFault::Permission => {
            RhetError::PermissionDenied(format!("DMA access denied at {addr:#x}"))
        }
        DmaFault::Target | DmaFault::NotReady | DmaFault::Reset => {
            RhetError::InvalidState(fault.to_string())
        }
        DmaFault::UnknownPort(_) | DmaFault::NotSupported => {
            RhetError::InvalidConfig(fault.to_string())
        }
    }
}

impl GuestMem for DmaPortGuestMem {
    fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        check_dma_len("read", len)?;
        match &self.backing {
            Backing::Port {
                lookup,
                port,
                world,
            } => lookup
                .dma_read(port, addr, len, *world)
                .map(|(data, _)| data)
                .map_err(|fault| port_fault(fault, addr)),
            Backing::Guest(mem) => mem.read_guest(addr, len),
            Backing::Host(memory) => {
                let base = memory.base();
                let size = memory.size();
                let end = addr
                    .checked_add(len as u64)
                    .ok_or(RhetError::AddressNotMapped(addr))?;
                if addr < base || end > base.saturating_add(size) {
                    return Err(RhetError::AddressNotMapped(addr));
                }
                let mut out = Vec::with_capacity(len);
                let mut done = 0usize;
                while done < len {
                    let chunk = (len - done).min(DMA_CHUNK_BYTES);
                    let start = out.len();
                    out.resize(start + chunk, 0);
                    memory.read_bytes(addr - base + done as u64, &mut out[start..])?;
                    done += chunk;
                }
                Ok(out)
            }
            Backing::Bus { bus, world } => bus.read_bytes(addr, len, 0, *world),
            Backing::Unavailable => Err(RhetError::AddressNotMapped(addr)),
        }
    }

    fn write_guest(&self, addr: u64, data: &[u8]) -> RhetResult<()> {
        check_dma_len("write", data.len())?;
        match &self.backing {
            Backing::Port {
                lookup,
                port,
                world,
            } => lookup
                .dma_write(port, addr, data, *world)
                .map(|_| ())
                .map_err(|fault| port_fault(fault, addr)),
            Backing::Guest(mem) => mem.write_guest(addr, data),
            Backing::Host(memory) => {
                let base = memory.base();
                let size = memory.size();
                let end = addr
                    .checked_add(data.len() as u64)
                    .ok_or(RhetError::AddressNotMapped(addr))?;
                if addr < base || end > base.saturating_add(size) {
                    return Err(RhetError::AddressNotMapped(addr));
                }
                let mut done = 0usize;
                while done < data.len() {
                    let chunk = (data.len() - done).min(DMA_CHUNK_BYTES);
                    memory.write_bytes(addr - base + done as u64, &data[done..done + chunk])?;
                    done += chunk;
                }
                Ok(())
            }
            Backing::Bus { bus, world } => bus.write_bytes(addr, data, 0, *world),
            Backing::Unavailable => Err(RhetError::AddressNotMapped(addr)),
        }
    }
}
