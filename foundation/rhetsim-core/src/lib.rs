//! rhetsim-core — RhetSim L1+L2 接口定义
//!
//! 零业务依赖（仅允许 std + thiserror + bitflags）。
//! 所有其他 crate 的唯一共同依赖。

pub mod backend;
pub mod boot;
pub mod bus;
pub mod capability;
pub mod checker;
pub mod coherence;
pub mod dataflow;
pub mod diag;
pub mod digest;
pub mod dma_port;
pub mod error;
pub mod function_reset;
pub mod host;
pub mod iommu;
pub mod irq;
pub mod mem;
pub mod mem_handle;
pub mod memory_model;
pub mod metrics;
pub mod network;
pub mod observability;
pub mod pci;
pub mod pio;
pub mod profile;
pub mod qos;
pub mod registry;
pub mod security;
pub mod service;
pub mod slot;
pub mod snapshot;
pub mod sync;
pub mod time;
pub mod unit;
pub mod wake;

/// 常用类型重导出
pub mod prelude {
    pub use crate::backend::execution::ExecutionBackend;
    pub use crate::backend::timing::{TimingKind, TimingModel};
    pub use crate::backend::transaction::{Completion, CompletionStatus, Request, RequestOp};
    pub use crate::boot::MachineCoreControl;
    pub use crate::bus::timing_coordinator::{SharedTimingModel, TimingAdvance, TimingCoordinator};
    pub use crate::capability::{
        HostPoll, SnapshotStore, UnitCapabilities, UnitExt, UnitProperties,
    };
    pub use crate::checker::{Checker, CheckerMode, MemChecker, Violation};
    pub use crate::dataflow::{DataDesc, DataEndpoint, DataOp};
    pub use crate::digest::{sha256_hex, sha256_prefixed};
    pub use crate::dma_port::{DmaFault, DmaPortGuestMem, DmaPortLookup};
    pub use crate::error::{RhetError, RhetResult};
    pub use crate::function_reset::{FunctionResetLookup, FunctionResetSink};
    pub use crate::host::{ConsoleIo, HostMemory};
    pub use crate::iommu::{
        DeviceId, DomainId, Iommu, IommuAccess, IommuPerms, IommuProgram, IrqRemapTable,
        TranslationDomainLookup, TranslationState,
    };
    pub use crate::irq::{IrqLine, IrqLineSource, IrqSink, IrqSource, MsiSender};
    pub use crate::mem::{MemAccessSize, MemAttrs, MemTarget, MemoryTiming};
    pub use crate::memory_model::{FenceKind, MemoryModel};
    pub use crate::metrics::{MetricDesc, MetricKind, MetricSample, MetricUnit, MetricsSource};
    pub use crate::observability::{
        ErrorInjection, ErrorInjector, ObservabilityDeclaration, ObservabilitySupport, Pmu,
        PmuEventDesc, Ras, RasEvent, RasSeverity, TestErrorInjector, TestPmu, TestRas,
    };
    pub use crate::pio::{IoPortDevice, PioBus, PioHost, PioHostHandle, PioPowerAction};
    pub use crate::profile::{
        CompositeReportRequest, CompositeStage, ProfileComposer, ProfileHook,
    };
    pub use crate::qos::{
        DeterministicQos, QosArbitration, QosCompletion, QosModel, QosProfile, QosRequest,
    };
    pub use crate::registry::UnitRegistry;
    pub use crate::service::SharedServices;
    pub use crate::slot::{SlotBdf, SlotPowerState, SlotSpec, SlotWindow};
    pub use crate::snapshot::UnitSnapshot;
    pub use crate::sync::{CondvarExt, MutexExt, RwLockExt};
    pub use crate::time::{
        ClockDomain, EventId, HostTimeBridge, Timeline, TimelineEvent, TimelineHandle,
        TimelineSummary, VirtualClock,
    };
    pub use crate::unit::{
        BootSide, BootStep, QuiesceStatus, RealizeCtx, SlotBinding, SlotEndpoint, Unit, UnitCaps,
        UnitId, UnitPowerState,
    };
}
