//! RhetError — 统一错误类型

use thiserror::Error;

/// RhetSim 统一结果类型
pub type RhetResult<T> = Result<T, RhetError>;

/// RhetSim 统一错误枚举
#[derive(Debug, Error)]
pub enum RhetError {
    /// 地址未映射
    #[error("address not mapped: {0:#x}")]
    AddressNotMapped(u64),

    /// 地址映射重叠
    #[error("address overlap: [{0:#x}, {1:#x})")]
    AddressOverlap(u64, u64),

    /// 访问宽度非法
    #[error("invalid access size: {0}")]
    InvalidAccessSize(u8),

    /// 权限不足
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// 违反安全世界隔离
    #[error("security violation: initiator={0}, target={1}")]
    SecurityViolation(String, String),

    /// 找不到指定 Unit
    #[error("unit not found: {0}")]
    UnitNotFound(String),

    /// Unit 已存在
    #[error("unit already exists: {0}")]
    UnitAlreadyExists(String),

    /// Unit realize 失败
    #[error("realize failed: {0}")]
    RealizeFailed(String),

    /// Unit unrealize 失败
    #[error("unrealize failed: {0}")]
    UnrealizeFailed(String),

    /// 找不到指定中断
    #[error("irq not found: {0}")]
    IrqNotFound(String),

    /// 快照操作失败
    #[error("snapshot error: {0}")]
    SnapshotError(String),

    /// 当前实现不支持该操作
    #[error("not supported: {0}")]
    NotSupported(&'static str),

    /// 操作超时
    #[error("timeout: {0}")]
    Timeout(String),

    /// 访问检查器违例
    #[error("checker violation: {0}")]
    CheckerViolation(String),

    /// 配置非法
    #[error("invalid config: {0}")]
    InvalidConfig(String),

    /// 当前状态不允许该操作
    #[error("invalid state: {0}")]
    InvalidState(String),

    /// 目标域处于 Off/Suspended，访问被拒绝
    #[error("target off: {0}")]
    TargetOff(String),

    /// 协议帧/消息或跨域一致性协议违例
    #[error("protocol error: {0}")]
    ProtocolError(String),

    /// 目标忙碌（例如已有转换在进行）
    #[error("busy: {0}")]
    Busy(String),

    /// 没有可用的唤醒源来推进目标域
    #[error("no wake source: {0}")]
    NoWakeSource(String),

    /// 操作仍在进行中，尚不能完成或重复提交
    #[error("in flight: {0}")]
    InFlight(String),

    /// 内部错误
    #[error("internal error: {0}")]
    Internal(String),

    /// I/O 错误
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Result type for staged orchestration/CLI/hotplug boundaries.
pub type OrchestrationResult<T> = Result<T, OrchestrationError>;

/// Structured error for orchestration, CLI, hotplug and boot boundaries.
///
/// Component validators, plugin C ABI and external wire contracts keep their
/// string-based contracts; those layers convert at their public boundary.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OrchestrationError {
    /// Invalid input, configuration or user argument.
    #[error("{0}")]
    InvalidInput(String),
    /// Invalid lifecycle state or operation ordering.
    #[error("{0}")]
    InvalidState(String),
    /// Platform realization or build failed.
    #[error("{0}")]
    Build(String),
    /// Runtime or hook operation failed.
    #[error("{0}")]
    Runtime(String),
    /// Hotplug slot/container operation failed.
    #[error("{0}")]
    Hotplug(String),
    /// Staged legacy message converted at an orchestration boundary.
    #[error("{0}")]
    Other(String),
}

impl OrchestrationError {
    /// Build an invalid-input error.
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::InvalidInput(message.into())
    }

    /// Build an invalid-state error.
    pub fn invalid_state(message: impl Into<String>) -> Self {
        Self::InvalidState(message.into())
    }

    /// Build a platform-build error.
    pub fn build(message: impl Into<String>) -> Self {
        Self::Build(message.into())
    }

    /// Build a runtime/hook error.
    pub fn runtime(message: impl Into<String>) -> Self {
        Self::Runtime(message.into())
    }

    /// Build a hotplug operation error.
    pub fn hotplug(message: impl Into<String>) -> Self {
        Self::Hotplug(message.into())
    }
}

impl From<String> for OrchestrationError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<&str> for OrchestrationError {
    fn from(message: &str) -> Self {
        Self::Other(message.to_string())
    }
}

impl From<OrchestrationError> for String {
    fn from(error: OrchestrationError) -> Self {
        error.to_string()
    }
}
