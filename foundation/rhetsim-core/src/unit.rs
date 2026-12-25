//! Unit trait / UnitId / UnitCaps / RealizeCtx — 核心组合接口

use crate::error::RhetResult;
use crate::security::SecurityWorld;
use bitflags::bitflags;
use std::any::Any;
use std::sync::Arc;

/// Unit ID：全局唯一，层次化命名
/// 格式："soc0.arm_ss.core0"、"gpgpu0.sm[3].alu"
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnitId(String);

impl UnitId {
    /// 创建 Unit ID
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
    /// 以字符串形式返回 ID
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 父节点 ID（最后一个 '.' 之前的部分）
    pub fn parent(&self) -> Option<UnitId> {
        self.0.rfind('.').map(|i| UnitId(self.0[..i].to_string()))
    }

    /// 子节点 ID
    pub fn child(&self, name: &str) -> UnitId {
        UnitId(format!("{}.{}", self.0, name))
    }
}

impl std::fmt::Display for UnitId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

bitflags! {
    /// Unit 能力标志
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct UnitCaps: u32 {
        /// 有独立执行逻辑（实现 ExecutionBackend）
        const EXECUTABLE    = 1 << 0;
        /// 可被地址访问（实现 MemTarget）
        const ADDRESSABLE   = 1 << 1;
        /// 可发出中断
        const IRQ_SOURCE    = 1 << 2;
        /// 可接收中断
        const IRQ_SINK      = 1 << 3;
        /// 复合单元（包含子 Unit）
        const COMPOSITE     = 1 << 4;
        /// 支持调试（实现 DebugBackend）
        const DEBUGGABLE    = 1 << 5;
        /// 支持快照
        const SNAPSHOTTABLE = 1 << 6;
        /// 支持事务/完成接口（实现 TransactionEngine）
        const TRANSACTIONAL = 1 << 7;
        /// 参与 SyncBus 时序推进（实现 TimingModel）
        const TIMED = 1 << 8;
        /// Exposes per-hart interrupt lines (implements IrqProvider).
        const IRQ_PROVIDER = 1 << 9;
        /// Supports container-owned hotplug slots (implements SlotEndpoint).
        const SLOT_ENDPOINT = 1 << 10;
    }
}

impl UnitCaps {
    /// Derive capability flags from a unit's registered views.
    pub fn of(unit: &dyn Unit) -> Self {
        crate::capability::UnitCapabilities::capabilities(unit).caps(unit as &dyn Any)
    }
}

/// realize 上下文：注入 Unit 所需的运行时资源
pub struct RealizeCtx<'a> {
    /// 此 Unit 作为 initiator 的 MemBus（DMA/加速器访问客体内存）
    pub mem_bus: Option<Arc<crate::bus::mem_bus::MemBus>>,
    /// Boundary-owned DMA ports, when the platform hosts any.
    pub dma_ports: Option<Arc<dyn crate::dma_port::DmaPortLookup>>,
    /// TranslationDomain boundary programming handles, when the platform hosts any.
    pub translation_domains: Option<Arc<dyn crate::iommu::TranslationDomainLookup>>,
    /// IrqDomain boundary MSI routing handles, when the platform hosts any.
    pub irq_domains: Option<Arc<dyn crate::irq::IrqDomainLookup>>,
    /// 全局中断路由器引用
    pub irq_router: &'a mut crate::bus::irq_bus::IrqRouter,
    /// 全局 Unit 注册表引用
    pub registry: &'a crate::registry::UnitRegistry,
    /// Interrupt providers shared from a device domain (shared-device
    /// execution domains); empty for ordinary domains.
    pub shared_providers: &'a [Arc<dyn crate::irq::IrqProvider>],
    /// Timer sources shared from a device domain (shared-device execution
    /// domains); empty for ordinary domains.
    pub shared_timers: &'a [Arc<dyn crate::irq::TimerSource>],
    /// Executable-unit index inside the domain (0-based); machine cores use
    /// it as the guest hart id. `None` for non-executable units.
    pub hart_id: Option<u32>,
    /// Deterministic per-unit bus initiator id (harts use their guest hart
    /// index; device units receive distinct ids). Used for `visible_to`.
    pub initiator_id: u32,
    /// Security world of the unit, derived from the domain's boundary
    /// declaration (defaults to Normal). CPU units additionally derive the
    /// effective world from their runtime privilege state.
    pub world: crate::security::SecurityWorld,
}

impl<'a> RealizeCtx<'a> {
    /// 创建子 Unit 的 RealizeCtx
    pub fn child_ctx(&mut self, _child_id: &UnitId) -> RealizeCtx<'_> {
        RealizeCtx {
            mem_bus: self.mem_bus.clone(),
            dma_ports: self.dma_ports.clone(),
            translation_domains: self.translation_domains.clone(),
            irq_domains: self.irq_domains.clone(),
            irq_router: self.irq_router,
            hart_id: self.hart_id,
            initiator_id: self.initiator_id,
            registry: self.registry,
            shared_providers: self.shared_providers,
            shared_timers: self.shared_timers,
            world: self.world,
        }
    }

    /// Boundary DMA port as a `GuestMem` view, when the platform hosts ports.
    pub fn dma_guest_mem(
        &self,
        port: impl Into<String>,
    ) -> Option<crate::dma_port::DmaPortGuestMem> {
        self.dma_ports.as_ref().map(|lookup| {
            crate::dma_port::DmaPortGuestMem::new(Arc::clone(lookup), port, SecurityWorld::Normal)
        })
    }

    /// Programming handle for TranslationDomain boundary `id`.
    pub fn translation_domain(&self, id: &str) -> Option<Arc<dyn crate::iommu::IommuProgram>> {
        self.translation_domains
            .as_ref()
            .and_then(|lookup| lookup.translation_domain(id))
    }

    /// MSI sender routed through IrqDomain boundary `id` for `stream`.
    pub fn irq_domain_msi_sender(
        &self,
        id: &str,
        stream: u32,
    ) -> Option<Arc<dyn crate::irq::MsiSender>> {
        self.irq_domains
            .as_ref()
            .and_then(|lookup| lookup.msi_sender(id, stream))
    }
}

/// Boot-sequencer side selector (boundary side A/B).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum BootSide {
    /// Side A (the host/root side of a boundary).
    A,
    /// Side B (the peer/child side of a boundary).
    B,
}

impl BootSide {
    /// Zero-based side index.
    pub fn index(self) -> usize {
        match self {
            Self::A => 0,
            Self::B => 1,
        }
    }

    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }
}

/// One executable boot-sequencer step.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)
)]
pub enum BootStep {
    /// Power on a domain and start its scope.
    PowerOn {
        /// Target domain id.
        domain: String,
    },
    /// Power off a domain and stop its scope.
    PowerOff {
        /// Target domain id.
        domain: String,
    },
    /// Reset a domain back to On.
    Reset {
        /// Target domain id.
        domain: String,
    },
    /// Load the domain's boot assets (the machine must be built).
    LoadFirmware {
        /// Target domain id.
        domain: String,
    },
    /// Run `domain` until its boundary side register reads `value`.
    WaitReady {
        /// Domain whose machine is advanced.
        domain: String,
        /// Channel boundary polled for readiness.
        boundary: String,
        /// Boundary side hosting the register.
        side: BootSide,
        /// Register index (`0` is DATA0).
        register: u8,
        /// Expected register value.
        value: u64,
        /// Retired-step budget before the step times out.
        timeout_steps: u64,
    },
    /// Release a held domain (typically the root/AP).
    Release {
        /// Target domain id.
        domain: String,
    },
    /// Advance virtual time without executing a domain.
    Delay {
        /// Virtual nanoseconds to advance.
        steps: u64,
    },
}

/// Execution phase of an adapter-owned child domain (F1.12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunGatePhase {
    /// Child execution is allowed.
    Running,
    /// Child execution is suspended; state is retained.
    Paused,
    /// Child execution is quiesced; state is retained for an adapter rebuild.
    Quiesced,
}

/// Host-side execution gate of an adapter-owned child domain.
///
/// The adapter keeps ownership of its internal machine; the platform only
/// asks it to stop, resume, quiesce or reset through this contract.
pub trait RunGate: Send + Sync {
    /// Current execution phase.
    fn phase(&self) -> RunGatePhase;
    /// Pause execution while retaining state.
    fn suspend(&self);
    /// Resume execution after `suspend`.
    fn resume(&self);
    /// Quiesce execution while retaining state (adapter Off semantics).
    fn quiesce(&self);
    /// Request a reset epoch; the adapter restarts its child machine.
    fn request_reset(&self);
    /// Monotonic reset epoch, incremented by `request_reset`.
    fn reset_epoch(&self) -> u64;
    /// Completed child execution slices (diagnostics/tests).
    fn exec_slices(&self) -> u64;
}

/// Result of asking a unit to quiesce before hot-unplug.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum QuiesceStatus {
    /// Safe to detach and unrealize.
    Ready,
    /// Quiesce is in progress; retry at the next platform step.
    Pending,
    /// Unit refuses to quiesce (busy); a `force` action may override.
    Busy,
}

impl QuiesceStatus {
    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Pending => "pending",
            Self::Busy => "busy",
        }
    }
}

/// Power state passed to a hot-pluggable unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum UnitPowerState {
    /// Slot power is off.
    #[default]
    Off,
    /// Slot power is on.
    On,
}

impl UnitPowerState {
    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }
}

/// Fixed resources of a manifest-declared hotplug slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotBinding {
    /// Fixed BDF, when the slot is a PCIe slot.
    pub bdf: Option<(u8, u8, u8)>,
    /// Fixed INTx line, when declared.
    pub intx: Option<u32>,
    /// Fixed MMIO window, when declared.
    pub window: Option<(u64, u64)>,
    /// Whether guest-initiated power/attention requests are allowed.
    pub guest_requests: bool,
}

/// Bus-specific resource hook for a container-owned slot child.
///
/// The `host` argument is the typed PCI slot host (for PCIe, the root
/// complex's `PciHost`) exposed through [`crate::pci::PciSlotHost`]. The slot
/// controller calls these hooks at transaction boundaries; implementations
/// attach/detach stable resources and must leave the host unchanged on error.
pub trait SlotEndpoint: Send {
    /// Receive the slot's fixed resources before `Unit::realize`.
    ///
    /// Slot-capable units use this hook to switch from cold-plug realization
    /// (allocating a free BDF) to slot-bound realization (fixed BDF/power).
    fn prepare_slot(&mut self, _binding: &SlotBinding) -> RhetResult<()> {
        Ok(())
    }
    /// Attach the child to the container resources.
    fn attach(
        &mut self,
        host: &mut dyn crate::pci::PciSlotHost,
        binding: &SlotBinding,
    ) -> RhetResult<()>;
    /// Detach the child from the container resources before unrealize/drop.
    fn detach(
        &mut self,
        host: &mut dyn crate::pci::PciSlotHost,
        binding: &SlotBinding,
    ) -> RhetResult<()>;
    /// Apply slot power to the attached resources.
    fn set_power(
        &mut self,
        host: &mut dyn crate::pci::PciSlotHost,
        binding: &SlotBinding,
        on: bool,
    ) -> RhetResult<()>;
    /// Apply the slot attention indicator state.
    fn set_attention(
        &mut self,
        _host: &mut dyn crate::pci::PciSlotHost,
        _binding: &SlotBinding,
        _asserted: bool,
    ) -> RhetResult<()> {
        Ok(())
    }
}

/// 所有硬件实体的统一抽象
///
/// `Unit` carries identity and lifecycle only. Cross-cutting views (MMIO,
/// IRQ, timing, metrics, host services, ...) are registered as capabilities
/// through [`UnitCapabilities`] and queried with the typed `capability::<T>()`
/// helpers in [`crate::capability`].
pub trait Unit: Send + Sync + Any + UnitCapabilities {
    /// Unit 的唯一 ID
    fn id(&self) -> &UnitId;
    /// Unit 类型名称
    fn kind(&self) -> &'static str;

    /// realize：连接 Bus、获取资源（平台组装时调用一次）
    fn realize(&mut self, _ctx: &mut RealizeCtx) -> RhetResult<()> {
        Ok(())
    }

    /// unrealize：释放资源（热拔出时调用）
    fn unrealize(&mut self) -> RhetResult<()> {
        Ok(())
    }

    /// 复位
    fn reset(&mut self) -> RhetResult<()> {
        Ok(())
    }

    /// Ask the unit to quiesce before hot-unplug (default: ready).
    fn quiesce(&mut self) -> QuiesceStatus {
        QuiesceStatus::Ready
    }

    /// Whether a domain-scope power lifecycle resets this unit.
    ///
    /// Boundary-owned plumbing units return `false`; the boundary state
    /// machine resets them itself.
    fn reset_on_domain_lifecycle(&self) -> bool {
        true
    }

    /// Apply slot power state (default: no-op).
    fn set_power(&mut self, _state: UnitPowerState) -> RhetResult<()> {
        Ok(())
    }

    /// Final hot-unplug hook before the unit is dropped (default: no-op).
    fn shutdown(&mut self) -> RhetResult<()> {
        Ok(())
    }
}

pub use crate::capability::{
    BootLimitCapability, BootProtocolCapability, CapabilityTable, ConsoleIoCapability,
    ConsoleWriterCapability, DebugBackendCapability, ExecutionBackendCapability,
    HostMemoryCapability, HostPoll, HostPollCapability, IntoCapability, IrqControllerCapability,
    IrqProviderCapability, IrqSinkCapability, IrqSourceDescsCapability,
    MachineCoreControlCapability, MemTargetCapability, MetricsSourceCapability,
    MttcgHartCapability, MutCapability, OwnedCapability, ProfileHookCapability, RefCapability,
    RunGateCapability, ShutdownSinkCapability, SlotEndpointCapability, SnapshotCapability,
    SnapshotStore, StreamControlCapability, TimerSourceCapability, TimingModelCapability,
    TransactionEngineCapability, UnitCapabilities, UnitCapsSchema, UnitExt, UnitProperties,
    UnitPropertiesCapability,
};
pub use crate::unit_capabilities;
