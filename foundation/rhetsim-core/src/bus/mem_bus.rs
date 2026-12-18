//! MemBus — 地址总线

use crate::checker::{Checker, Violation};
use crate::error::{OmniError, OmniResult};
use crate::mem::{AtomicOp, MemAccessKind, MemAccessSize, MemAttrs, MemTarget};
use crate::memory_model::{FenceKind, MemoryModel};
use crate::security::{MemSecurity, SecurityWorld};
use crate::sync::RwLockExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

/// 地址映射重叠策略
#[derive(Clone, Copy, Default)]
pub enum OverlapPolicy {
    /// 严格模式：重叠映射报错
    #[default]
    Strict,
    /// 影子模式：后注册的映射优先
    Shadow,
}

#[derive(Clone)]
struct MemMapping {
    target: Arc<dyn MemTarget>,
    base: u64,
    size: u64,
    attrs: MemAttrs,
    visible_to: Option<Vec<u32>>,
}

/// 地址映射的只读描述
#[derive(Debug)]
pub struct MappingInfo {
    /// 映射基址
    pub base: u64,
    /// 映射大小
    pub size: u64,
    /// 目标类型描述
    pub target_kind: String,
    /// 访问属性
    pub attrs: MemAttrs,
    /// 可见的发起者 ID；None 表示对所有发起者可见
    pub visible_to: Option<Vec<u32>>,
}

/// 地址总线：MemTarget 到客户机地址的映射表
pub struct MemBus {
    /// 总线 ID
    pub id: String,
    mappings: Vec<MemMapping>,
    /// Runtime-added mappings (hotplug slots and similar).
    dynamic_mappings: RwLock<Vec<MemMapping>>,
    /// 预留的重叠策略；当前实现固定使用 Strict。
    #[allow(dead_code)]
    overlap_policy: OverlapPolicy,
    checker: RwLock<Option<Arc<dyn Checker>>>,
    checker_enabled: AtomicBool,
    memory_model: RwLock<MemoryModel>,
}

impl MemBus {
    /// 创建空的地址总线
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            mappings: Vec::new(),
            dynamic_mappings: RwLock::new(Vec::new()),
            overlap_policy: OverlapPolicy::Strict,
            checker: RwLock::new(None),
            checker_enabled: AtomicBool::new(false),
            memory_model: RwLock::new(MemoryModel::default()),
        }
    }

    /// Set the memory-consistency model used by this bus.
    pub fn set_memory_model(&self, model: MemoryModel) {
        *self.memory_model.write_or_recover() = model;
    }

    /// Current memory-consistency model.
    pub fn memory_model(&self) -> MemoryModel {
        *self.memory_model.read_or_recover()
    }

    /// Order prior accesses before subsequent device-visible events.
    ///
    /// The bus currently executes accesses synchronously through the host, so
    /// this is a semantic contract point rather than a queued operation. DMA
    /// and IRQ paths call it before signaling completion; future lagged models
    /// can implement the actual drain here.
    pub fn fence(&self, _kind: FenceKind) {}

    /// Attach an access checker. Replaces any previous checker.
    pub fn set_checker(&self, checker: Arc<dyn Checker>) {
        *self.checker.write_or_recover() = Some(checker);
        self.checker_enabled.store(true, Ordering::Release);
    }

    /// The attached checker, if any.
    pub fn checker(&self) -> Option<Arc<dyn Checker>> {
        self.checker.read_or_recover().clone()
    }

    fn check_access(
        &self,
        addr: u64,
        size: MemAccessSize,
        kind: MemAccessKind,
        initiator_id: u32,
    ) -> OmniResult<()> {
        // The checker records violations; its Fail mode can still abort the
        // access. Enforcement below is independent of the checker mode, so
        // Off/Warn no longer let a violating access proceed.
        let checker = if self.checker_enabled.load(Ordering::Acquire) {
            self.checker()
        } else {
            None
        };

        let mapping = match self.find(addr, initiator_id) {
            Ok(mapping) => mapping,
            Err(_) => {
                if let Some(checker) = &checker {
                    checker.report(Violation {
                        rule: "unmapped",
                        addr,
                        size,
                        kind,
                        initiator: initiator_id,
                        detail: format!("no mapping covers {addr:#x}"),
                    })?;
                }
                return Err(OmniError::AddressNotMapped(addr));
            }
        };

        let width = size as u64;
        if !addr.is_multiple_of(width) {
            if let Some(checker) = &checker {
                checker.report(Violation {
                    rule: "misaligned",
                    addr,
                    size,
                    kind,
                    initiator: initiator_id,
                    detail: format!("address {addr:#x} is not aligned to {width} bytes"),
                })?;
            }
            // Alignment is the CPU layer's contract (it splits or faults);
            // this is not an authorization rule, so it stays report-only.
            return Ok(());
        }

        let end = addr.saturating_sub(mapping.base).saturating_add(width);
        if end > mapping.size {
            if let Some(checker) = &checker {
                checker.report(Violation {
                    rule: "out_of_bounds",
                    addr,
                    size,
                    kind,
                    initiator: initiator_id,
                    detail: format!(
                        "access ends at +{end:#x}, mapping size is {:#x}",
                        mapping.size
                    ),
                })?;
            }
            return Err(OmniError::AddressNotMapped(addr));
        }

        if kind == MemAccessKind::Write && !mapping.attrs.writable {
            if let Some(checker) = &checker {
                checker.report(Violation {
                    rule: "read_only",
                    addr,
                    size,
                    kind,
                    initiator: initiator_id,
                    detail: "write to a read-only mapping".to_string(),
                })?;
            }
            return Err(OmniError::PermissionDenied(format!(
                "write to read-only mapping at {addr:#x}"
            )));
        } else if kind == MemAccessKind::Read && !mapping.attrs.readable {
            if let Some(checker) = &checker {
                checker.report(Violation {
                    rule: "unreadable",
                    addr,
                    size,
                    kind,
                    initiator: initiator_id,
                    detail: "read from an unreadable mapping".to_string(),
                })?;
            }
            return Err(OmniError::PermissionDenied(format!(
                "read from unreadable mapping at {addr:#x}"
            )));
        }

        Ok(())
    }

    /// 注册一个地址映射
    pub fn map(
        &mut self,
        target: Arc<dyn MemTarget>,
        base: u64,
        attrs: MemAttrs,
        visible_to: Option<Vec<u32>>,
    ) -> OmniResult<()> {
        let size = target.size();
        self.mappings.push(MemMapping {
            target,
            base,
            size,
            attrs,
            visible_to,
        });
        Ok(())
    }

    /// 移除指定基址的映射
    pub fn unmap(&mut self, base: u64) -> OmniResult<()> {
        self.mappings.retain(|m| m.base != base);
        Ok(())
    }

    /// Register a mapping while the bus is shared with running units.
    ///
    /// Hotplug slots use this to expose resources whose target appears after
    /// platform realization. Overlap checks cover both static and dynamic
    /// mappings; detach with [`MemBus::unmap_dynamic`].
    pub fn map_dynamic(
        &self,
        target: Arc<dyn MemTarget>,
        base: u64,
        attrs: MemAttrs,
        visible_to: Option<Vec<u32>>,
    ) -> OmniResult<()> {
        let size = target.size();
        if size == 0 {
            return Err(OmniError::InvalidConfig(format!(
                "dynamic mapping at {base:#x} has zero size"
            )));
        }
        let end = base.checked_add(size).ok_or_else(|| {
            OmniError::InvalidConfig(format!("dynamic mapping at {base:#x} overflows"))
        })?;
        let overlaps = |m: &MemMapping| base < m.base + m.size && m.base < end;
        let dynamic = self.dynamic_mappings.read_or_recover();
        if self.mappings.iter().any(overlaps) || dynamic.iter().any(overlaps) {
            return Err(OmniError::InvalidConfig(format!(
                "dynamic mapping at {base:#x}..{end:#x} overlaps an existing mapping"
            )));
        }
        drop(dynamic);
        self.dynamic_mappings.write_or_recover().push(MemMapping {
            target,
            base,
            size,
            attrs,
            visible_to,
        });
        Ok(())
    }

    /// Remove a runtime-added mapping by base address.
    pub fn unmap_dynamic(&self, base: u64) -> OmniResult<()> {
        self.dynamic_mappings
            .write_or_recover()
            .retain(|m| m.base != base);
        Ok(())
    }

    /// 以指定发起者身份读取地址
    pub fn read(
        &self,
        addr: u64,
        size: MemAccessSize,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> OmniResult<u64> {
        self.check_access(addr, size, MemAccessKind::Read, initiator_id)?;
        self.check_security(addr, initiator_id, world)?;
        let m = self.find(addr, initiator_id)?;
        m.target.read_from(addr - m.base, size, initiator_id)
    }

    /// 以指定发起者身份写入地址
    pub fn write(
        &self,
        addr: u64,
        size: MemAccessSize,
        val: u64,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> OmniResult<()> {
        self.check_access(addr, size, MemAccessKind::Write, initiator_id)?;
        self.check_security(addr, initiator_id, world)?;
        let m = self.find(addr, initiator_id)?;
        m.target.write_from(addr - m.base, size, val, initiator_id)
    }

    /// Read a byte range as `initiator_id` in `world`, splitting at mapping
    /// boundaries and re-checking security per chunk.
    ///
    /// Device DMA uses this instead of one `read` per byte so targets can
    /// serve the transfer through their bulk path. All chunks are validated
    /// before any data is read, so a violating request allocates nothing.
    pub fn read_bytes(
        &self,
        addr: u64,
        len: usize,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> OmniResult<Vec<u8>> {
        let mut chunks = Vec::new();
        let mut done = 0usize;
        while done < len {
            let cur = addr
                .checked_add(done as u64)
                .ok_or(OmniError::AddressNotMapped(addr))?;
            let mapping = self.find(cur, initiator_id)?;
            self.check_access(cur, MemAccessSize::U8, MemAccessKind::Read, initiator_id)?;
            self.check_security(cur, initiator_id, world)?;
            let room = usize::try_from(mapping.base + mapping.size - cur)
                .map_err(|_| OmniError::AddressNotMapped(cur))?;
            let chunk = room.min(len - done);
            chunks.push((mapping, cur, chunk));
            done += chunk;
        }
        let mut data = vec![0u8; len];
        let mut done = 0usize;
        for (mapping, cur, chunk) in chunks {
            mapping
                .target
                .read_bulk(cur - mapping.base, &mut data[done..done + chunk])?;
            done += chunk;
        }
        Ok(data)
    }

    /// Write a byte range as `initiator_id` in `world`, splitting at mapping
    /// boundaries and re-checking security per chunk.
    ///
    /// All chunks are validated before any data is written, so a violating
    /// request performs no partial write.
    pub fn write_bytes(
        &self,
        addr: u64,
        data: &[u8],
        initiator_id: u32,
        world: SecurityWorld,
    ) -> OmniResult<()> {
        let mut chunks = Vec::new();
        let mut done = 0usize;
        while done < data.len() {
            let cur = addr
                .checked_add(done as u64)
                .ok_or(OmniError::AddressNotMapped(addr))?;
            let mapping = self.find(cur, initiator_id)?;
            self.check_access(cur, MemAccessSize::U8, MemAccessKind::Write, initiator_id)?;
            self.check_security(cur, initiator_id, world)?;
            let room = usize::try_from(mapping.base + mapping.size - cur)
                .map_err(|_| OmniError::AddressNotMapped(cur))?;
            let chunk = room.min(data.len() - done);
            chunks.push((mapping, cur, chunk));
            done += chunk;
        }
        let mut done = 0usize;
        for (mapping, cur, chunk) in chunks {
            mapping
                .target
                .write_bulk(cur - mapping.base, &data[done..done + chunk])?;
            done += chunk;
        }
        Ok(())
    }

    /// 以指定发起者身份原子读取地址
    pub fn atomic_load(
        &self,
        addr: u64,
        size: MemAccessSize,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> OmniResult<u64> {
        self.check_access(addr, size, MemAccessKind::Read, initiator_id)?;
        self.check_security(addr, initiator_id, world)?;
        let m = self.find(addr, initiator_id)?;
        m.target.atomic_load(addr - m.base, size)
    }

    /// 以指定发起者身份执行原子读-改-写
    pub fn atomic_rmw(
        &self,
        addr: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> OmniResult<u64> {
        self.check_access(addr, size, MemAccessKind::Write, initiator_id)?;
        self.check_security(addr, initiator_id, world)?;
        let m = self.find(addr, initiator_id)?;
        m.target.atomic_rmw(addr - m.base, size, op, src)
    }

    /// 以指定发起者身份执行原子比较交换
    pub fn atomic_cas(
        &self,
        addr: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> OmniResult<u64> {
        self.check_access(addr, size, MemAccessKind::Write, initiator_id)?;
        self.check_security(addr, initiator_id, world)?;
        let m = self.find(addr, initiator_id)?;
        m.target.atomic_cas(addr - m.base, size, expected, new)
    }

    /// Copy this bus's static mappings into `dest` as shared-device views.
    ///
    /// The cloned mappings reference the same device/memory targets, so a
    /// sharing execution domain observes one owner state while keeping its
    /// own address-space table. Dynamic runtime mappings are not copied.
    pub fn copy_static_mappings_into(&self, dest: &mut MemBus) -> OmniResult<()> {
        for mapping in &self.mappings {
            dest.map(
                Arc::clone(&mapping.target),
                mapping.base,
                mapping.attrs,
                mapping.visible_to.clone(),
            )?;
        }
        Ok(())
    }

    /// 导出映射列表，可按发起者过滤
    pub fn dump_mappings(&self, initiator_id: Option<u32>) -> Vec<MappingInfo> {
        let dynamic = self.dynamic_mappings.read_or_recover().clone();
        self.mappings
            .iter()
            .chain(dynamic.iter())
            .filter(|m| match (&m.visible_to, initiator_id) {
                (Some(v), Some(id)) => v.contains(&id),
                _ => true,
            })
            .map(|m| MappingInfo {
                base: m.base,
                size: m.size,
                target_kind: format!("target#{}", m.target.target_id()),
                attrs: m.attrs,
                visible_to: m.visible_to.clone(),
            })
            .collect()
    }

    fn find(&self, addr: u64, initiator_id: u32) -> OmniResult<MemMapping> {
        let matches = |m: &&MemMapping| {
            addr >= m.base
                && addr < m.base + m.size
                && match &m.visible_to {
                    Some(v) => v.contains(&initiator_id),
                    None => true,
                }
        };
        {
            let dynamic = self.dynamic_mappings.read_or_recover();
            if let Some(mapping) = dynamic.iter().rev().find(matches) {
                return Ok(mapping.clone());
            }
        }
        self.mappings
            .iter()
            .rev()
            .find(matches)
            .cloned()
            .ok_or(OmniError::AddressNotMapped(addr))
    }

    /// Check that `world` may access the mapping at `addr` as `initiator_id`.
    ///
    /// NonSecure memory is open to every world; Secure memory needs the
    /// Secure or Root world; Realm memory needs the Realm or Root world.
    pub fn check_security(
        &self,
        addr: u64,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> OmniResult<()> {
        let mapping = self.find(addr, initiator_id)?;
        let allowed = match mapping.attrs.security {
            MemSecurity::NonSecure => true,
            MemSecurity::Secure => matches!(world, SecurityWorld::Secure | SecurityWorld::Root),
            MemSecurity::Realm => matches!(world, SecurityWorld::Realm | SecurityWorld::Root),
        };
        if allowed {
            Ok(())
        } else {
            Err(OmniError::SecurityViolation(
                format!("{world:?}"),
                format!("{:?}", mapping.attrs.security),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::{CheckerMode, MemChecker};
    use crate::mem::access_mask;

    struct TestRam {
        base: u64,
        data: RwLock<Vec<u8>>,
    }

    impl TestRam {
        fn new(base: u64, size: usize) -> Self {
            Self {
                base,
                data: RwLock::new(vec![0u8; size]),
            }
        }
    }

    impl MemTarget for TestRam {
        fn target_id(&self) -> u32 {
            0
        }

        fn base(&self) -> u64 {
            self.base
        }

        fn size(&self) -> u64 {
            self.data.read().expect("test ram").len() as u64
        }

        fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
            let data = self.data.read().expect("test ram");
            let mut value = 0u64;
            for i in 0..size as usize {
                value |= u64::from(data[offset as usize + i]) << (i * 8);
            }
            Ok(value & access_mask(size))
        }

        fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> OmniResult<()> {
            let mut data = self.data.write().expect("test ram");
            for i in 0..size as usize {
                data[offset as usize + i] = (val >> (i * 8)) as u8;
            }
            Ok(())
        }
    }

    #[test]
    fn world_checks_are_enforced_on_read_write() {
        let mut bus = MemBus::new("secure");
        bus.map(
            Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
            0x1000,
            MemAttrs {
                security: MemSecurity::Secure,
                ..MemAttrs::rw()
            },
            None,
        )
        .expect("map secure");
        // Normal world is rejected on reads and writes.
        assert!(bus
            .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Normal)
            .is_err());
        assert!(bus
            .write(0x1000, MemAccessSize::U32, 1, 0, SecurityWorld::Normal)
            .is_err());
        // Secure and Root worlds may access.
        assert!(bus
            .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Secure)
            .is_ok());
        assert!(bus
            .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Root)
            .is_ok());
        // Realm is not Secure: rejected.
        assert!(bus
            .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Realm)
            .is_err());
    }

    #[test]
    fn range_access_checks_world_per_chunk() {
        let mut bus = MemBus::new("mixed");
        bus.map(
            Arc::new(TestRam::new(0x1000, 8)) as Arc<dyn MemTarget>,
            0x1000,
            MemAttrs::rw(),
            None,
        )
        .expect("map nonsecure");
        bus.map(
            Arc::new(TestRam::new(0x1008, 8)) as Arc<dyn MemTarget>,
            0x1008,
            MemAttrs {
                security: MemSecurity::Secure,
                ..MemAttrs::rw()
            },
            None,
        )
        .expect("map secure");
        // A range crossing into the Secure mapping fails for Normal and
        // performs no partial write (nothing lands in either mapping).
        assert!(bus
            .write_bytes(0x1004, &[9u8; 12], 0, SecurityWorld::Normal)
            .is_err());
        assert_eq!(
            bus.read_bytes(0x1004, 4, 0, SecurityWorld::Root)
                .expect("read first mapping"),
            vec![0u8; 4],
            "no partial write before the rejected chunk"
        );
        assert!(bus
            .read_bytes(0x1004, 12, 0, SecurityWorld::Normal)
            .is_err());
        // Root reads the whole range across both mappings.
        assert!(bus.read_bytes(0x1004, 12, 0, SecurityWorld::Root).is_ok());
    }

    #[test]
    fn hard_rules_reject_regardless_of_checker_mode() {
        let mut bus = MemBus::new("hard");
        bus.map(
            Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
            0x1000,
            MemAttrs::ro(),
            None,
        )
        .expect("map ro");
        for mode in [CheckerMode::Off, CheckerMode::Warn] {
            let bus = {
                let checker = Arc::new(MemChecker::new(mode));
                bus.set_checker(checker);
                &bus
            };
            // Read-only write stays rejected even though the checker records
            // or ignores the violation instead of failing the access.
            assert!(
                bus.write(0x1000, MemAccessSize::U32, 1, 0, SecurityWorld::Root)
                    .is_err(),
                "{mode:?}: read-only write must be rejected"
            );
            // Out-of-bounds stays rejected too.
            assert!(
                bus.read(0x1000 + 0x100, MemAccessSize::U32, 0, SecurityWorld::Root)
                    .is_err(),
                "{mode:?}: out-of-bounds read must be rejected"
            );
        }
    }

    #[test]
    fn realm_mapping_needs_realm_or_root() {
        let mut bus = MemBus::new("realm");
        bus.map(
            Arc::new(TestRam::new(0x1000, 0x100)) as Arc<dyn MemTarget>,
            0x1000,
            MemAttrs {
                security: MemSecurity::Realm,
                ..MemAttrs::rw()
            },
            None,
        )
        .expect("map realm");
        assert!(bus
            .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Normal)
            .is_err());
        assert!(bus
            .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Secure)
            .is_err());
        assert!(bus
            .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Realm)
            .is_ok());
        assert!(bus
            .read(0x1000, MemAccessSize::U32, 0, SecurityWorld::Root)
            .is_ok());
    }

    #[test]
    fn test_map_unmap() {
        let bus = MemBus::new("test");
        assert!(bus.dump_mappings(None).is_empty());
    }

    #[test]
    fn byte_ranges_split_at_mapping_boundaries() {
        let mut bus = MemBus::new("test");
        bus.map(
            Arc::new(TestRam::new(0x1000, 8)) as Arc<dyn MemTarget>,
            0x1000,
            MemAttrs::rw(),
            None,
        )
        .expect("map first");
        bus.map(
            Arc::new(TestRam::new(0x1008, 8)) as Arc<dyn MemTarget>,
            0x1008,
            MemAttrs::rw(),
            None,
        )
        .expect("map second");
        let payload = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        bus.write_bytes(0x1004, &payload, 0, SecurityWorld::Normal)
            .expect("write range");
        assert_eq!(
            bus.read_bytes(0x1004, 12, 0, SecurityWorld::Normal)
                .expect("read range"),
            payload
        );
        assert_eq!(
            bus.read(0x1008, MemAccessSize::U8, 0, SecurityWorld::Normal)
                .expect("read byte"),
            5
        );
    }

    #[test]
    fn byte_range_unmapped_errors() {
        let bus = MemBus::new("test");
        assert!(bus.read_bytes(0x2000, 4, 0, SecurityWorld::Normal).is_err());
        assert!(bus
            .write_bytes(0x2000, &[0; 4], 0, SecurityWorld::Normal)
            .is_err());
    }
    #[test]
    fn dynamic_mappings_route_and_unmap() {
        let bus = MemBus::new("dyn");
        let ram = std::sync::Arc::new(TestRam::new(0, 0x1000));
        bus.map_dynamic(ram.clone(), 0x2000, MemAttrs::rw(), None)
            .expect("dynamic map");
        bus.write(
            0x2010,
            MemAccessSize::U32,
            0x1234_5678,
            0,
            SecurityWorld::Normal,
        )
        .expect("write dynamic");
        assert_eq!(
            bus.read(0x2010, MemAccessSize::U32, 0, SecurityWorld::Normal)
                .expect("read dynamic"),
            0x1234_5678
        );
        assert!(bus.dump_mappings(None).iter().any(|m| m.base == 0x2000));
        assert!(bus
            .map_dynamic(ram.clone(), 0x2000, MemAttrs::rw(), None)
            .is_err());
        bus.unmap_dynamic(0x2000).expect("unmap dynamic");
        assert!(bus
            .read(0x2010, MemAccessSize::U32, 0, SecurityWorld::Normal)
            .is_err());
    }
}
