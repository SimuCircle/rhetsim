//! IrqSink / IrqLine / IrqSource / MsiSender — 中断子系统接口

use crate::error::{RhetError, RhetResult};
use std::sync::Arc;

/// 中断类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrqKind {
    /// 电平触发
    LevelSensitive,
    /// 边沿触发
    EdgeTriggered,
}

/// 中断接收端（GIC、PLIC、CLINT 等实现此 trait）
pub trait IrqSink: Send + Sync {
    /// 拉高中断线
    fn raise(&self, irq_num: u32) -> RhetResult<()>;

    /// 拉低中断线
    fn lower(&self, irq_num: u32) -> RhetResult<()>;

    /// 脉冲（raise 后立即 lower，用于边沿触发）
    fn pulse(&self, irq_num: u32) -> RhetResult<()> {
        self.raise(irq_num)?;
        self.lower(irq_num)
    }

    /// 此 Sink 接受的中断线数量
    fn irq_count(&self) -> u32;
}

/// 一条中断线（从外设到 IrqSink 的连接）
#[derive(Clone)]
pub struct IrqLine {
    /// 目标中断接收端
    pub sink: Arc<dyn IrqSink>,
    /// 中断号
    pub irq_num: u32,
}

impl IrqLine {
    /// 创建一条中断线
    pub fn new(sink: Arc<dyn IrqSink>, irq_num: u32) -> Self {
        Self { sink, irq_num }
    }

    /// 拉高中断线
    pub fn raise(&self) -> RhetResult<()> {
        self.sink.raise(self.irq_num)
    }
    /// 拉低中断线
    pub fn lower(&self) -> RhetResult<()> {
        self.sink.lower(self.irq_num)
    }
    /// 产生一个中断脉冲
    pub fn pulse(&self) -> RhetResult<()> {
        self.sink.pulse(self.irq_num)
    }
}

/// 中断发出端描述（Unit 声明自己有哪些中断输出）
pub struct IrqSourceDesc {
    /// 中断输出名称
    pub name: String,
    /// 中断类型
    pub kind: IrqKind,
}

/// 中断发出端 trait
pub trait IrqSource: Send + Sync {
    /// 返回此 Unit 的中断输出描述
    fn irq_source_descs(&self) -> &[IrqSourceDesc];
}

/// 可轮询的电平中断线。
///
/// 用于中断控制器（PLIC/CLINT）到 CPU 的输入线：CPU 在每次检查中断前
/// 读取当前电平，同步 `mip` 中对应的位。相比在每个 batch 边界写 `mip`，
/// 这样可以避免 claim/complete 或 mtimecmp 更新后出现虚假的重复中断。
pub trait IrqLineSource: Send + Sync {
    /// 当前中断线是否处于有效电平
    fn is_asserted(&self) -> bool;
}

/// 通用模拟器 MSI 门铃窗口基址。
///
/// 非 x86 平台没有 ITS/IMSIC 硬件解码，MSI 路由由显式 `IrqDomain` 路由决定；
/// 消息地址仍须落在此平台窗口内，避免非法 MSI 写被静默路由。
pub const MSI_ADDR_BASE: u64 = 0xFEE0_0000;
/// 通用 MSI 门铃窗口大小（1 MiB，与 x86 MSI 地址布局兼容）。
pub const MSI_ADDR_WINDOW_SIZE: u64 = 0x0010_0000;

/// MSI 描述符
#[derive(Debug, Clone, Copy)]
pub struct MsiDesc {
    /// MSI 目标地址
    pub addr: u64,
    /// MSI 数据；通用路由中承载目标 INTID/中断号
    pub data: u32,
    /// MSI-X 向量号
    pub vector: u32,
}

impl MsiDesc {
    /// 校验通用 MSI 消息地址窗口。
    pub fn validate_message(&self) -> RhetResult<()> {
        let end = MSI_ADDR_BASE + MSI_ADDR_WINDOW_SIZE;
        if self.addr < MSI_ADDR_BASE || self.addr >= end {
            return Err(RhetError::InvalidConfig(format!(
                "MSI address {:#x} is outside the platform MSI window {:#x}..{end:#x}",
                self.addr, MSI_ADDR_BASE
            )));
        }
        Ok(())
    }
}

/// MSI 发送接口（PCIe EP 实现，向 RC 发送 MSI/MSI-X）
pub trait MsiSender: Send + Sync {
    /// 发送一个 MSI 描述符
    fn send_msi(&self, desc: &MsiDesc) -> RhetResult<()>;

    /// 拉高/拉低一条传统 INTx 中断线（GSI）。
    ///
    /// 只使用 MSI/MSI-X 的设备可以保留默认实现。
    fn set_irq_line(&self, _gsi: u32, _level: bool) -> RhetResult<()> {
        Ok(())
    }
}

/// 解析一个 IrqDomain boundary 的 MSI 发送器。
pub trait IrqDomainLookup: Send + Sync {
    /// 返回按 `(stream, vector)` 路由到目标控制器的 MSI 发送器。
    fn msi_sender(&self, domain: &str, stream: u32) -> Option<Arc<dyn MsiSender>>;
}

/// Exposed by interrupt controllers so machine cores can wire their
/// per-hart lines during realize without depending on the concrete device
/// implementation. Line ids are opaque names agreed between the CPU and the
/// provider component; the platform never interprets them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct IrqLineId(pub String);

/// Description of one per-hart interrupt line a provider exposes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrqLineDesc {
    /// Line id the CPU requests through [`IrqProvider::line`].
    pub id: IrqLineId,
}

/// Exposed by interrupt controllers (PLIC/CLINT-class) for per-hart line
/// wiring. Timer ownership lives in [`TimerSource`].
pub trait IrqProvider: Send + Sync {
    /// Every per-hart line this provider exposes.
    fn irq_lines(&self) -> &[IrqLineDesc];

    /// The per-hart interrupt line of `hart` for `id`, if implemented.
    fn line(&self, hart: u32, id: &IrqLineId) -> Option<Arc<dyn IrqLineSource>>;

    /// Enable or disable concurrent claim ownership (interrupt controllers).
    fn set_smp_claim(&self, _enabled: bool) {}

    /// Install or clear the wake hint for halted-hart wakeups.
    fn set_wake_hook(&self, _hook: Option<crate::wake::WakeHook>) {}
}

/// Controller-side CPU interface operations exposed by interrupt controllers
/// to machine cores.
///
/// The generic contract keeps architecture-specific system-register encodings
/// inside the requesting CPU; controllers implement these operations in terms
/// of their own state.
pub trait IrqController: Send + Sync {
    /// Highest-priority pending interrupt deliverable to `hart`, if any.
    fn pending_irq(&self, hart: u32) -> Option<u32>;

    /// Acknowledge and activate the highest-priority pending interrupt.
    fn acknowledge(&self, hart: u32) -> Option<u32>;

    /// Complete an interrupt previously acknowledged on `hart`.
    fn end_of_interrupt(&self, hart: u32, intid: u32);

    /// Deactivate an acknowledged interrupt without a priority drop
    /// (`ICC_DIR_EL1` when `EOImode` is set). Defaults to EOI completion.
    fn deactivate_interrupt(&self, hart: u32, intid: u32) {
        self.end_of_interrupt(hart, intid);
    }

    /// Whether EOImode splits EOI priority drop from explicit deactivation.
    fn eoi_mode(&self, _hart: u32) -> bool {
        false
    }

    /// Configure EOImode for `hart`.
    fn set_eoi_mode(&self, _hart: u32, _enabled: bool) {}

    /// Priority mask for `hart` (controller-defined scale; 0 masks all).
    fn priority_mask(&self, _hart: u32) -> u8 {
        0
    }

    /// Set the priority mask for `hart`.
    fn set_priority_mask(&self, _hart: u32, _value: u8) {}

    /// Priority binary point for `hart`.
    fn binary_point(&self, _hart: u32) -> u8 {
        0
    }

    /// Set the priority binary point for `hart`.
    fn set_binary_point(&self, _hart: u32, _value: u8) {}

    /// Whether interrupt delivery is enabled for `hart`.
    fn group_enabled(&self, _hart: u32) -> bool {
        false
    }

    /// Enable or disable interrupt delivery for `hart`.
    fn set_group_enabled(&self, _hart: u32, _enabled: bool) {}

    /// Assert or deassert a per-hart private interrupt (PPI/SGI).
    fn set_private_irq(&self, _hart: u32, _intid: u32, _pending: bool) {}

    /// Deliver a software-generated private interrupt `intid` from
    /// `source_hart` to the hart matching `target_affinity` (MPIDR/GICR
    /// affinity value). When `broadcast` is set, deliver to every hart
    /// except `source_hart`.
    fn send_private_irq(
        &self,
        _source_hart: u32,
        _target_affinity: u64,
        _broadcast: bool,
        _intid: u32,
    ) {
    }
}

/// Exposed by platform timers so machine cores and the scheduler can read
/// and advance the shared time base without depending on a concrete timer
/// device.
pub trait TimerSource: Send + Sync {
    /// Current timer value in ticks.
    fn time_ticks(&self) -> u64;

    /// Advance the timer by `steps` ticks (read-only timers keep the no-op).
    fn tick(&self, _steps: u64) {}

    /// Shared atomic clock handle for MTTCG, when this timer owns it.
    fn shared_clock(&self) -> Option<Arc<std::sync::atomic::AtomicU64>> {
        None
    }

    /// Earliest machine timer deadline for `hart` in timer ticks, when the
    /// timer owns the comparator.
    fn hart_deadline(&self, _hart: u32, _horizon: u64) -> Option<u64> {
        None
    }

    /// Earliest supervisor timer deadline for `hart` in timer ticks, when
    /// the timer exposes a supervisor compare register (for example the
    /// K230 CLINT `stimecmp` window).
    fn hart_supervisor_deadline(&self, _hart: u32, _horizon: u64) -> Option<u64> {
        None
    }

    /// Install or clear the wake hint on devices that can wake a halted hart.
    fn set_wake_hook(&self, _hook: Option<crate::wake::WakeHook>) {}
}
