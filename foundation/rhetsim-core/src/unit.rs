//! Unit trait / UnitId / UnitCaps / RealizeCtx — 核心组合接口

use crate::backend::execution::ExecutionBackend;
use crate::backend::timing::TimingModel;
use crate::backend::transaction::TransactionEngine;
use crate::dataflow::DataEndpoint;
use crate::error::OmniResult;
use crate::host::{ConsoleIo, HostMemory};
use crate::irq::{IrqSink, IrqSourceDesc};
use crate::mem::{MemSpace, MemTarget};
use crate::security::SecurityWorld;
use crate::snapshot::UnitSnapshot;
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
    }
}

/// realize 上下文：注入 Unit 所需的运行时资源
pub struct RealizeCtx<'a> {
    /// 此 Unit 的地址空间视图
    pub mem_space: Option<MemSpace>,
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
    /// Security world of the unit, derived from the domain's boundary
    /// declaration (defaults to Normal). CPU units additionally derive the
    /// effective world from their runtime privilege state.
    pub world: crate::security::SecurityWorld,
}

impl<'a> RealizeCtx<'a> {
    /// 创建子 Unit 的 RealizeCtx
    pub fn child_ctx(&mut self, _child_id: &UnitId) -> RealizeCtx<'_> {
        RealizeCtx {
            mem_space: None,
            mem_bus: self.mem_bus.clone(),
            dma_ports: self.dma_ports.clone(),
            translation_domains: self.translation_domains.clone(),
            irq_domains: self.irq_domains.clone(),
            irq_router: self.irq_router,
            hart_id: self.hart_id,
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
/// The `host` argument is a type-erased container resource host (for PCIe,
/// the root complex's `PciHost`). The slot controller calls these hooks at
/// transaction boundaries; implementations attach/detach stable resources
/// and must leave the host unchanged on error.
pub trait SlotEndpoint: Send {
    /// Attach the child to the container resources.
    fn attach(&mut self, host: &mut dyn std::any::Any, binding: &SlotBinding) -> OmniResult<()>;
    /// Detach the child from the container resources before unrealize/drop.
    fn detach(&mut self, host: &mut dyn std::any::Any, binding: &SlotBinding) -> OmniResult<()>;
    /// Apply slot power to the attached resources.
    fn set_power(
        &mut self,
        host: &mut dyn std::any::Any,
        binding: &SlotBinding,
        on: bool,
    ) -> OmniResult<()>;
    /// Apply the slot attention indicator state.
    fn set_attention(
        &mut self,
        _host: &mut dyn std::any::Any,
        _binding: &SlotBinding,
        _asserted: bool,
    ) -> OmniResult<()> {
        Ok(())
    }
}

/// 所有硬件实体的统一抽象
/// Unit trait with lifecycle, bus and host-side views.
pub trait Unit: Send + Sync {
    /// Unit 的唯一 ID
    fn id(&self) -> &UnitId;
    /// Unit 类型名称
    fn kind(&self) -> &'static str;
    /// Unit 能力标志
    fn caps(&self) -> UnitCaps;

    /// realize：连接 Bus、获取资源（平台组装时调用一次）
    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        Ok(())
    }

    /// unrealize：释放资源（热拔出时调用）
    fn unrealize(&mut self) -> OmniResult<()> {
        Ok(())
    }

    /// 复位
    fn reset(&mut self) -> OmniResult<()> {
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
    fn set_power(&mut self, _state: UnitPowerState) -> OmniResult<()> {
        Ok(())
    }

    /// Final hot-unplug hook before the unit is dropped (default: no-op).
    fn shutdown(&mut self) -> OmniResult<()> {
        Ok(())
    }

    /// Bus-specific slot resource hook (default: none).
    fn slot_endpoint(&mut self) -> Option<&mut dyn SlotEndpoint> {
        None
    }

    // ── 接口向下转型 ────────────────────────────────────────
    /// 以内存目标视图访问此 Unit
    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        None
    }
    /// 以中断接收端视图访问此 Unit
    fn as_irq_sink(&self) -> Option<Arc<dyn IrqSink>> {
        None
    }
    /// 以宿主控制台视图访问此 Unit
    fn console_io(&self) -> Option<Arc<dyn ConsoleIo>> {
        None
    }
    /// Guest exit/power/reset endpoint view, when this unit owns one.
    fn shutdown_sink(&self) -> Option<Arc<dyn crate::host::ShutdownSink>> {
        None
    }
    /// Host-side view of guest memory owned by a machine-core unit.
    fn host_memory(&self) -> Option<Arc<dyn HostMemory>> {
        None
    }
    /// 以宿主执行门控视图访问此 Unit（F1.12 适配器子域）
    fn run_gate(&self) -> Option<Arc<dyn RunGate>> {
        None
    }
    /// 以数据流端点视图访问此 Unit
    fn as_data_endpoint(&self) -> Option<Arc<dyn DataEndpoint>> {
        None
    }
    /// 以执行后端视图访问此 Unit
    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        None
    }

    /// Optional architecture boot protocol for machine-core units.
    ///
    /// The platform calls this before realization to let the unit parse and
    /// validate the loaded boot assets.
    fn as_boot_protocol(&mut self) -> Option<&mut dyn crate::boot::BootProtocol> {
        None
    }

    /// Optional host-side machine-core control handle (execution tuning and
    /// boot handoff).
    fn as_machine_control(&mut self) -> Option<&mut dyn crate::boot::MachineCoreControl> {
        None
    }

    /// Optional per-hart interrupt/timer provider (interrupt controllers and
    /// timers), so machine cores can self-wire their hart lines at realize.
    fn as_irq_provider(&self) -> Option<Arc<dyn crate::irq::IrqProvider>> {
        None
    }

    /// Optional controller-side CPU interface (ack/eoi/priority), when this
    /// unit owns an interrupt controller.
    fn as_irq_controller(&self) -> Option<Arc<dyn crate::irq::IrqController>> {
        None
    }

    /// Expose this unit as a platform timer source, when it owns one.
    fn as_timer_source(&self) -> Option<Arc<dyn crate::irq::TimerSource>> {
        None
    }
    /// 以事务引擎视图访问此 Unit
    fn as_transaction_engine(&self) -> Option<&dyn TransactionEngine> {
        None
    }
    /// 以时序模型视图访问此 Unit（参与 SyncBus 事件推进）
    fn timing_model(&mut self) -> Option<&mut dyn TimingModel> {
        None
    }
    /// 以 metrics 视图访问此 Unit（统一计数/延迟契约）
    fn metrics_source(&self) -> Option<&dyn crate::metrics::MetricsSource> {
        None
    }

    /// Consume the boxed unit and recover its concrete type, when the
    /// component opts in. Boot/architecture code uses this after the generic
    /// Realizer has assembled the platform.
    fn into_any(self: Box<Self>) -> Option<Box<dyn Any>> {
        None
    }

    /// Consume an executable unit into a free-running MTTCG hart adapter.
    ///
    /// The platform supplies the shared timer/interrupt device view so the
    /// component never depends on concrete timer crates. Components without
    /// MTTCG support keep the default `None`.
    fn into_mttcg_hart(
        self: Box<Self>,
        _hart: usize,
        _platform: Arc<dyn crate::backend::mttcg::MttcgPlatform>,
    ) -> Option<Box<dyn crate::backend::mttcg::MttcgHart>> {
        None
    }

    /// Optional host-side writer for drained console output of a free-running
    /// domain (for example an adapter-owned inner UART log).
    fn console_writer(&self) -> Option<Box<dyn std::io::Write + Send>> {
        None
    }

    /// Shared typed handle for host-side consumers (boot, profiles, slots).
    ///
    /// Components that own their runtime state behind an `Arc` can expose it
    /// here without leaking their concrete `Unit` wrapper type through the
    /// registry.
    fn shared_handle(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }

    /// Optional host-side streaming control (for example a camera sensor
    /// stream hook).
    fn stream_control(&self) -> Option<Arc<dyn crate::host::StreamControl>> {
        None
    }

    /// Optional run-limit control for workload stopping.
    fn boot_limit(&self) -> Option<Arc<dyn crate::host::BootLimit>> {
        None
    }

    /// Optional profile summary/report hook for host-side profile tooling.
    fn profile_hook(&self) -> Option<&dyn crate::profile::ProfileHook> {
        None
    }

    /// Poll a component that receives host-side data (for example a NIC).
    fn poll_host(&self) {}

    /// Whether the run loop should call [`Unit::poll_host`] periodically.
    fn needs_host_poll(&self) -> bool {
        false
    }

    // ── Composite Unit ──────────────────────────────────────
    /// 返回子 Unit 列表（复合单元）
    fn sub_units(&self) -> Option<&[Box<dyn Unit>]> {
        None
    }
    /// 返回可变的子 Unit 列表（复合单元）
    fn sub_units_mut(&mut self) -> Option<&mut Vec<Box<dyn Unit>>> {
        None
    }

    // ── 中断源描述 ──────────────────────────────────────────
    /// 返回中断输出描述
    fn irq_source_descs(&self) -> &[IrqSourceDesc] {
        &[]
    }

    // ── 快照 ────────────────────────────────────────────────
    /// 保存此 Unit 的状态快照
    fn save_snapshot(&self) -> OmniResult<UnitSnapshot> {
        Err(crate::error::OmniError::NotSupported("snapshot"))
    }
    /// 从快照恢复此 Unit 的状态
    fn load_snapshot(&mut self, _snap: &UnitSnapshot) -> OmniResult<()> {
        Err(crate::error::OmniError::NotSupported("snapshot"))
    }

    // ── 属性（QMP query 用）─────────────────────────────────
    /// 读取属性（QMP 查询）
    fn get_property(&self, _key: &str) -> Option<String> {
        None
    }
    /// 设置属性（QMP 配置）
    fn set_property(&mut self, _key: &str, _val: &str) -> OmniResult<()> {
        Err(crate::error::OmniError::NotSupported("set_property"))
    }

    // ── 安全接口（P0 预留，P2 实现）────────────────────────
    /// 当前执行安全世界
    fn security_world(&self) -> SecurityWorld {
        SecurityWorld::Normal
    }
    /// 切换执行安全世界（P2 预留）
    fn switch_world(&mut self, _target: SecurityWorld) -> OmniResult<()> {
        Err(crate::error::OmniError::NotSupported(
            "security world switch",
        ))
    }
    /// 当前 CPU 特权级
    fn current_privilege(&self) -> Option<crate::mem::PrivilegeLevel> {
        None
    }

    // ── 电源管理（PowerBus 相关）────────────────────────────
    /// 返回电源管理接收端
    fn power_sink(&self) -> Option<Arc<dyn crate::bus::power_bus::PowerSink>> {
        None
    }

    // ── 复位管理（ResetBus 相关）────────────────────────────
    /// 返回复位管理接收端
    fn reset_sink(&self) -> Option<Arc<dyn crate::bus::reset_bus::ResetSink>> {
        None
    }
}
