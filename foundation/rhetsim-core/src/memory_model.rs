//! Memory-consistency model and fence primitives.
//!
//! This is a bus/device-level contract, not a full CPU microarchitecture
//! model. It defines the ordering assumptions that DMA, IRQ and accelerator
//! paths must preserve and provides a small store-buffer model for litmus
//! tests.

/// CPU memory-consistency model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemoryModel {
    /// x86 TSO: load-load, load-store and store-store are ordered; store-load
    /// may reorder.
    #[default]
    Tso,
    /// RISC-V RVWMO: weak ordering; fences establish order.
    Rvwmo,
}

impl MemoryModel {
    /// Stable name used in manifests and reports.
    pub fn name(self) -> &'static str {
        match self {
            Self::Tso => "tso",
            Self::Rvwmo => "rvwmo",
        }
    }
}

/// Fence class between two access groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FenceKind {
    /// Loads before later loads.
    LoadLoad,
    /// Loads before later stores.
    LoadStore,
    /// Stores before later loads.
    StoreLoad,
    /// Stores before later stores.
    StoreStore,
    /// All prior accesses before all later accesses.
    Full,
}

impl FenceKind {
    /// Stable name used in reports.
    pub fn name(self) -> &'static str {
        match self {
            Self::LoadLoad => "load_load",
            Self::LoadStore => "load_store",
            Self::StoreLoad => "store_load",
            Self::StoreStore => "store_store",
            Self::Full => "full",
        }
    }

    /// Whether this fence orders stores before later stores.
    pub fn orders_stores(self) -> bool {
        matches!(self, Self::StoreStore | Self::Full)
    }
}
