//! ExecutionBackend / DebugBackend — 执行后端接口

use crate::error::RhetResult;

/// 所有"会动"的硬件单元的统一执行接口。
/// CPU、NPU、DPU、DMA 引擎都实现此 trait。
pub trait ExecutionBackend: Send + Sync {
    /// Advance execution by up to `budget` scheduling steps and return the
    /// amount consumed in the same unit.
    ///
    /// Interpreter/JIT CPUs count one retired guest instruction as one step
    /// and the scheduler charges each step as one simulated nanosecond
    /// (CPU-QUANTUM-Q1 pseudo-time). Host-driven backends (KVM) interpret the
    /// budget as host nanoseconds and return the consumed nanoseconds.
    fn exec(&mut self, budget: u64) -> RhetResult<u64>;

    /// 复位执行状态
    fn reset(&mut self) -> RhetResult<()>;

    /// 序列化状态（用于快照/迁移）
    fn save_state(&self) -> RhetResult<Vec<u8>>;

    /// 反序列化并恢复状态
    fn load_state(&mut self, data: &[u8]) -> RhetResult<()>;

    /// Backend 名称（用于日志/调试）
    fn backend_name(&self) -> &'static str;

    /// 是否支持暂停
    fn supports_pause(&self) -> bool {
        false
    }

    /// 暂停执行
    fn pause(&mut self) -> RhetResult<()> {
        Err(crate::error::RhetError::NotSupported("pause"))
    }

    /// 恢复执行
    fn resume(&mut self) -> RhetResult<()> {
        Err(crate::error::RhetError::NotSupported("resume"))
    }

    /// 上报事件（VM exit、中断等）
    fn poll_event(&mut self) -> Option<BackendEvent> {
        None
    }
}

/// 调试接口扩展（CPU 类 Unit 实现）
pub trait DebugBackend: ExecutionBackend {
    /// 读取寄存器
    fn read_reg(&self, reg_id: u64) -> RhetResult<u64>;

    /// 写入寄存器
    fn write_reg(&mut self, reg_id: u64, val: u64) -> RhetResult<()>;

    /// 当前 PC
    fn pc(&self) -> u64;

    /// 插入断点
    fn insert_breakpoint(&mut self, addr: u64) -> RhetResult<()>;

    /// 移除断点
    fn remove_breakpoint(&mut self, addr: u64) -> RhetResult<()>;

    /// 单步执行
    fn single_step(&mut self) -> RhetResult<StepResult>;
}

/// 单步执行结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepResult {
    /// 正常步进
    Ok,
    /// 命中断点
    Breakpoint(u64),
    /// 发生异常
    Exception(u32),
}

/// Backend 类型标识
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum BackendKind {
    /// 功能仿真（默认）
    #[default]
    Functional,
    /// 时序仿真
    Timing,
    /// RTL 协同
    Rtl,
    /// KVM 硬件虚拟化
    Kvm,
    /// vhost 卸载
    Vhost,
    /// Mock（测试用）
    Mock,
}

/// Backend 上报事件
#[derive(Debug)]
pub enum BackendEvent {
    /// VM exit（KVM）
    VmExit {
        /// VM exit 原因码
        reason: u32,
        /// 触发 exit 的客户机地址
        addr: u64,
    },
    /// MMIO 访问请求
    MmioAccess {
        /// 访问地址
        addr: u64,
        /// 访问宽度（字节）
        size: u8,
        /// 是否为写访问
        is_write: bool,
        /// 读结果或写数据
        data: u64,
    },
    /// 中断注入完成
    IrqDelivered {
        /// 已注入的中断号
        irq: u32,
    },
    /// 执行停止
    Halted,
}
