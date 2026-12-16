//! UnitSnapshot — 单元快照契约

use crate::unit::UnitId;

/// 单个 Unit 的状态快照
#[derive(Debug, Clone)]
pub struct UnitSnapshot {
    /// 所属 Unit ID
    pub unit_id: UnitId,
    /// 快照格式版本
    pub version: u32,
    /// Unit 私有快照数据
    pub data: Vec<u8>,
}
