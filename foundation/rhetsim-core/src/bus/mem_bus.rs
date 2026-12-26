//! MemBus — 地址总线

use crate::checker::{Checker, Violation};
use crate::dma_port::{check_dma_len, DMA_CHUNK_BYTES};
use crate::error::{RhetError, RhetResult};
use crate::mem::{
    validate_access_size, AtomicOp, DirectMemory, MemAccessKind, MemAccessSize, MemAttrs, MemTarget,
};
use crate::memory_model::{FenceKind, MemoryModel};
use crate::security::{MemSecurity, SecurityWorld};
use crate::sync::RwLockExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// 地址映射重叠策略
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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

type BulkWriteChunk<'a> = (u64, &'a [u8]);
type BulkWriteGroup<'a> = (Arc<dyn MemTarget>, Vec<BulkWriteChunk<'a>>);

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
    /// 地址重叠策略：Strict 拒绝重叠，Shadow 允许后注册映射遮蔽前者。
    overlap_policy: OverlapPolicy,
    checker: RwLock<Option<Arc<dyn Checker>>>,
    checker_enabled: AtomicBool,
    memory_model: RwLock<MemoryModel>,
    /// Bumped whenever the effective mapping table or access-check policy
    /// changes, so cached direct fast-TLB entries can be invalidated.
    mapping_epoch: AtomicU64,
}

impl MemBus {
    /// 创建空的地址总线（默认 Strict overlap）
    pub fn new(id: impl Into<String>) -> Self {
        Self::with_overlap_policy(id, OverlapPolicy::Strict)
    }

    /// 创建带指定地址重叠策略的空总线
    pub fn with_overlap_policy(id: impl Into<String>, overlap_policy: OverlapPolicy) -> Self {
        Self {
            id: id.into(),
            mappings: Vec::new(),
            dynamic_mappings: RwLock::new(Vec::new()),
            overlap_policy,
            checker: RwLock::new(None),
            checker_enabled: AtomicBool::new(false),
            memory_model: RwLock::new(MemoryModel::default()),
            mapping_epoch: AtomicU64::new(0),
        }
    }

    /// 当前地址重叠策略
    pub fn overlap_policy(&self) -> OverlapPolicy {
        self.overlap_policy
    }

    /// 修改地址重叠策略；仅影响之后注册的映射
    pub fn set_overlap_policy(&mut self, overlap_policy: OverlapPolicy) {
        self.overlap_policy = overlap_policy;
        self.bump_mapping_epoch();
    }

    /// Current mapping/policy generation for fast-TLB invalidation.
    pub fn mapping_epoch(&self) -> u64 {
        self.mapping_epoch.load(Ordering::Acquire)
    }

    fn bump_mapping_epoch(&self) {
        self.mapping_epoch.fetch_add(1, Ordering::Release);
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
        self.bump_mapping_epoch();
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
    ) -> RhetResult<()> {
        self.check_access_inner(addr, size, kind, false, initiator_id)
    }

    fn check_access_inner(
        &self,
        addr: u64,
        size: MemAccessSize,
        kind: MemAccessKind,
        require_read: bool,
        initiator_id: u32,
    ) -> RhetResult<()> {
        validate_access_size(size)?;
        // The checker records violations; its Fail mode can still abort the
        // access. Enforcement below is independent of the checker mode, so
        // Off/Warn no longer let a violating access proceed.
        let checker = self.load_checker();
        let mapping = self.find_or_report_unmapped(addr, size, kind, initiator_id, &checker)?;
        Self::validate_mapping(
            &mapping,
            addr,
            size,
            kind,
            require_read,
            initiator_id,
            &checker,
        )
    }

    fn load_checker(&self) -> Option<Arc<dyn Checker>> {
        if self.checker_enabled.load(Ordering::Acquire) {
            self.checker()
        } else {
            None
        }
    }

    fn find_or_report_unmapped(
        &self,
        addr: u64,
        size: MemAccessSize,
        kind: MemAccessKind,
        initiator_id: u32,
        checker: &Option<Arc<dyn Checker>>,
    ) -> RhetResult<MemMapping> {
        match self.find(addr, initiator_id) {
            Ok(mapping) => Ok(mapping),
            Err(_) => {
                if let Some(checker) = checker {
                    checker.report(Violation {
                        rule: "unmapped",
                        addr,
                        size,
                        kind,
                        initiator: initiator_id,
                        detail: format!("no mapping covers {addr:#x}"),
                    })?;
                }
                Err(RhetError::AddressNotMapped(addr))
            }
        }
    }

    fn validate_mapping(
        mapping: &MemMapping,
        addr: u64,
        size: MemAccessSize,
        kind: MemAccessKind,
        require_read: bool,
        initiator_id: u32,
        checker: &Option<Arc<dyn Checker>>,
    ) -> RhetResult<()> {
        let width = size as u64;
        if !addr.is_multiple_of(width) {
            if let Some(checker) = checker {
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
            // Bounds and permissions are still enforced below.
        }

        let offset = addr
            .checked_sub(mapping.base)
            .ok_or(RhetError::AddressNotMapped(addr))?;
        let end = offset.checked_add(width);
        if end.is_none_or(|end| end > mapping.size) {
            if let Some(checker) = checker {
                checker.report(Violation {
                    rule: "out_of_bounds",
                    addr,
                    size,
                    kind,
                    initiator: initiator_id,
                    detail: format!(
                        "access ends at +{}, mapping size is {:#x}",
                        end.map(|value| format!("{value:#x}"))
                            .unwrap_or_else(|| "overflow".to_string()),
                        mapping.size
                    ),
                })?;
            }
            return Err(RhetError::AddressNotMapped(addr));
        }

        if require_read && !mapping.attrs.readable {
            if let Some(checker) = checker {
                checker.report(Violation {
                    rule: "unreadable",
                    addr,
                    size,
                    kind,
                    initiator: initiator_id,
                    detail: "atomic access to an unreadable mapping".to_string(),
                })?;
            }
            return Err(RhetError::PermissionDenied(format!(
                "atomic access to unreadable mapping at {addr:#x}"
            )));
        }
        if kind == MemAccessKind::Write && !mapping.attrs.writable {
            if let Some(checker) = checker {
                checker.report(Violation {
                    rule: "read_only",
                    addr,
                    size,
                    kind,
                    initiator: initiator_id,
                    detail: "write to a read-only mapping".to_string(),
                })?;
            }
            return Err(RhetError::PermissionDenied(format!(
                "write to read-only mapping at {addr:#x}"
            )));
        } else if kind == MemAccessKind::Read && !mapping.attrs.readable {
            if let Some(checker) = checker {
                checker.report(Violation {
                    rule: "unreadable",
                    addr,
                    size,
                    kind,
                    initiator: initiator_id,
                    detail: "read from an unreadable mapping".to_string(),
                })?;
            }
            return Err(RhetError::PermissionDenied(format!(
                "read from unreadable mapping at {addr:#x}"
            )));
        }

        Ok(())
    }

    fn check_mapping_security(mapping: &MemMapping, world: SecurityWorld) -> RhetResult<()> {
        let allowed = match mapping.attrs.security {
            MemSecurity::NonSecure => true,
            MemSecurity::Secure => matches!(world, SecurityWorld::Secure | SecurityWorld::Root),
            MemSecurity::Realm => matches!(world, SecurityWorld::Realm | SecurityWorld::Root),
        };
        if allowed {
            Ok(())
        } else {
            Err(RhetError::SecurityViolation(
                format!("{world:?}"),
                format!("{:?}", mapping.attrs.security),
            ))
        }
    }

    fn resolve_access(
        &self,
        addr: u64,
        size: MemAccessSize,
        kind: MemAccessKind,
        require_read: bool,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> RhetResult<MemMapping> {
        validate_access_size(size)?;
        let checker = self.load_checker();
        let mapping = self.find_or_report_unmapped(addr, size, kind, initiator_id, &checker)?;
        Self::validate_mapping(
            &mapping,
            addr,
            size,
            kind,
            require_read,
            initiator_id,
            &checker,
        )?;
        Self::check_mapping_security(&mapping, world)?;
        Ok(mapping)
    }

    /// 注册一个地址映射
    pub fn map(
        &mut self,
        target: Arc<dyn MemTarget>,
        base: u64,
        attrs: MemAttrs,
        visible_to: Option<Vec<u32>>,
    ) -> RhetResult<()> {
        let size = target.size();
        if size == 0 {
            return Err(RhetError::InvalidConfig(format!(
                "mapping at {base:#x} has zero size"
            )));
        }
        let end = base
            .checked_add(size)
            .ok_or_else(|| RhetError::InvalidConfig(format!("mapping at {base:#x} overflows")))?;
        if self.overlap_policy == OverlapPolicy::Strict {
            let overlaps = |m: &MemMapping| {
                let m_end = m.base.saturating_add(m.size);
                base < m_end && m.base < end
            };
            if self.mappings.iter().any(overlaps) {
                return Err(RhetError::AddressOverlap(base, end));
            }
            let dynamic = self.dynamic_mappings.read_or_recover();
            if dynamic.iter().any(overlaps) {
                return Err(RhetError::AddressOverlap(base, end));
            }
        }
        self.mappings.push(MemMapping {
            target,
            base,
            size,
            attrs,
            visible_to,
        });
        self.bump_mapping_epoch();
        Ok(())
    }

    /// 移除指定基址的映射
    pub fn unmap(&mut self, base: u64) -> RhetResult<()> {
        self.mappings.retain(|m| m.base != base);
        self.bump_mapping_epoch();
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
    ) -> RhetResult<()> {
        let size = target.size();
        if size == 0 {
            return Err(RhetError::InvalidConfig(format!(
                "dynamic mapping at {base:#x} has zero size"
            )));
        }
        let end = base.checked_add(size).ok_or_else(|| {
            RhetError::InvalidConfig(format!("dynamic mapping at {base:#x} overflows"))
        })?;
        let overlaps = |m: &MemMapping| {
            let m_end = m.base.saturating_add(m.size);
            base < m_end && m.base < end
        };
        // Check and insert under one write lock so concurrent hotplug maps
        // cannot both pass the overlap check.
        let mut dynamic = self.dynamic_mappings.write_or_recover();
        if self.mappings.iter().any(overlaps) || dynamic.iter().any(overlaps) {
            return Err(RhetError::InvalidConfig(format!(
                "dynamic mapping at {base:#x}..{end:#x} overlaps an existing mapping"
            )));
        }
        dynamic.push(MemMapping {
            target,
            base,
            size,
            attrs,
            visible_to,
        });
        drop(dynamic);
        self.bump_mapping_epoch();
        Ok(())
    }

    /// Remove a runtime-added mapping by base address.
    pub fn unmap_dynamic(&self, base: u64) -> RhetResult<()> {
        {
            let mut dynamic = self.dynamic_mappings.write_or_recover();
            dynamic.retain(|m| m.base != base);
        }
        self.bump_mapping_epoch();
        Ok(())
    }

    /// 以指定发起者身份读取地址
    pub fn read(
        &self,
        addr: u64,
        size: MemAccessSize,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> RhetResult<u64> {
        let mapping =
            self.resolve_access(addr, size, MemAccessKind::Read, false, initiator_id, world)?;
        mapping
            .target
            .read_from(addr - mapping.base, size, initiator_id)
    }

    /// 以指定发起者身份写入地址
    pub fn write(
        &self,
        addr: u64,
        size: MemAccessSize,
        val: u64,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> RhetResult<()> {
        let mapping =
            self.resolve_access(addr, size, MemAccessKind::Write, false, initiator_id, world)?;
        mapping
            .target
            .write_from(addr - mapping.base, size, val, initiator_id)
    }

    /// 设备 DMA 读取一个标量地址；拒绝访问非 DMA 映射（MMIO/设备寄存器）。
    pub fn dma_read(
        &self,
        addr: u64,
        size: MemAccessSize,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> RhetResult<u64> {
        let mapping =
            self.resolve_access(addr, size, MemAccessKind::Read, false, initiator_id, world)?;
        Self::check_dma_target(&mapping, addr)?;
        mapping
            .target
            .read_from(addr - mapping.base, size, initiator_id)
    }

    /// 设备 DMA 写入一个标量地址；拒绝访问非 DMA 映射（MMIO/设备寄存器）。
    pub fn dma_write(
        &self,
        addr: u64,
        size: MemAccessSize,
        val: u64,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> RhetResult<()> {
        let mapping =
            self.resolve_access(addr, size, MemAccessKind::Write, false, initiator_id, world)?;
        Self::check_dma_target(&mapping, addr)?;
        mapping
            .target
            .write_from(addr - mapping.base, size, val, initiator_id)
    }

    fn check_dma_target(mapping: &MemMapping, addr: u64) -> RhetResult<()> {
        if !mapping.attrs.dma_allowed {
            return Err(RhetError::PermissionDenied(format!(
                "DMA access to non-DMA mapping at {addr:#x}"
            )));
        }
        Ok(())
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
    ) -> RhetResult<Vec<u8>> {
        check_dma_len("read", len)?;
        let mut chunks = Vec::new();
        let mut done = 0usize;
        while done < len {
            let cur = addr
                .checked_add(done as u64)
                .ok_or(RhetError::AddressNotMapped(addr))?;
            let mapping = self.find(cur, initiator_id)?;
            self.check_access(cur, MemAccessSize::U8, MemAccessKind::Read, initiator_id)?;
            self.check_security(cur, initiator_id, world)?;
            Self::check_dma_target(&mapping, cur)?;
            let room = usize::try_from(mapping.base + mapping.size - cur)
                .map_err(|_| RhetError::AddressNotMapped(cur))?;
            let chunk = room.min(len - done).min(DMA_CHUNK_BYTES);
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
    /// request performs no partial write. Per-target chunks belong to one
    /// logical transfer and are delivered through [`MemTarget::write_bulk_chunks`],
    /// allowing transactional targets to span chunk boundaries.
    pub fn write_bytes(
        &self,
        addr: u64,
        data: &[u8],
        initiator_id: u32,
        world: SecurityWorld,
    ) -> RhetResult<()> {
        check_dma_len("write", data.len())?;
        let mut chunks = Vec::new();
        let mut done = 0usize;
        while done < data.len() {
            let cur = addr
                .checked_add(done as u64)
                .ok_or(RhetError::AddressNotMapped(addr))?;
            let mapping = self.find(cur, initiator_id)?;
            self.check_access(cur, MemAccessSize::U8, MemAccessKind::Write, initiator_id)?;
            self.check_security(cur, initiator_id, world)?;
            Self::check_dma_target(&mapping, cur)?;
            let room = usize::try_from(mapping.base + mapping.size - cur)
                .map_err(|_| RhetError::AddressNotMapped(cur))?;
            let chunk = room.min(data.len() - done).min(DMA_CHUNK_BYTES);
            chunks.push((mapping, cur, chunk));
            done += chunk;
        }
        let mut groups: Vec<BulkWriteGroup<'_>> = Vec::new();
        let mut current: Option<BulkWriteGroup<'_>> = None;
        let mut done = 0usize;
        for (mapping, cur, chunk) in chunks {
            let offset = cur - mapping.base;
            let buf = &data[done..done + chunk];
            done += chunk;
            let continues = current
                .as_ref()
                .is_some_and(|(target, _)| Arc::ptr_eq(target, &mapping.target));
            if continues {
                if let Some((_, parts)) = current.as_mut() {
                    parts.push((offset, buf));
                }
            } else {
                if let Some(group) = current.take() {
                    groups.push(group);
                }
                current = Some((Arc::clone(&mapping.target), vec![(offset, buf)]));
            }
        }
        if let Some(group) = current.take() {
            groups.push(group);
        }
        for (target, parts) in groups {
            target.write_bulk_chunks(&parts)?;
        }
        Ok(())
    }

    /// Validate a byte-range access as `initiator_id` in `world` without
    /// touching the target.
    ///
    /// Uses the same mapping/security chunking rules as [`Self::read_bytes`]
    /// and [`Self::write_bytes`], so models that account DMA analytically can
    /// match the functional access contract (including read-only mappings and
    /// unmapped holes) without reading or writing guest memory.
    pub fn validate_bytes(
        &self,
        addr: u64,
        len: usize,
        kind: MemAccessKind,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> RhetResult<()> {
        check_dma_len("access", len)?;
        let mut done = 0usize;
        while done < len {
            let cur = addr
                .checked_add(done as u64)
                .ok_or(RhetError::AddressNotMapped(addr))?;
            let mapping = self.find(cur, initiator_id)?;
            self.check_access(cur, MemAccessSize::U8, kind, initiator_id)?;
            self.check_security(cur, initiator_id, world)?;
            Self::check_dma_target(&mapping, cur)?;
            let room = usize::try_from(mapping.base + mapping.size - cur)
                .map_err(|_| RhetError::AddressNotMapped(cur))?;
            let chunk = room.min(len - done).min(DMA_CHUNK_BYTES);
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
    ) -> RhetResult<u64> {
        let mapping =
            self.resolve_access(addr, size, MemAccessKind::Read, false, initiator_id, world)?;
        mapping.target.atomic_load(addr - mapping.base, size)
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
    ) -> RhetResult<u64> {
        let mapping =
            self.resolve_access(addr, size, MemAccessKind::Write, true, initiator_id, world)?;
        mapping
            .target
            .atomic_rmw(addr - mapping.base, size, op, src)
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
    ) -> RhetResult<u64> {
        let mapping =
            self.resolve_access(addr, size, MemAccessKind::Write, true, initiator_id, world)?;
        mapping
            .target
            .atomic_cas(addr - mapping.base, size, expected, new)
    }

    /// Copy this bus's static mappings into `dest` as shared-device views.
    ///
    /// The cloned mappings reference the same device/memory targets, so a
    /// sharing execution domain observes one owner state while keeping its
    /// own address-space table. Dynamic runtime mappings are not copied.
    pub fn copy_static_mappings_into(&self, dest: &mut MemBus) -> RhetResult<()> {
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

    fn find(&self, addr: u64, initiator_id: u32) -> RhetResult<MemMapping> {
        let matches = |m: &&MemMapping| {
            addr >= m.base
                && addr < m.base + m.size
                && match &m.visible_to {
                    Some(v) => v.contains(&initiator_id),
                    None => true,
                }
        };
        // Always synchronize on the dynamic mapping table. A separate cached
        // count allowed a reader to load 0 just before a concurrent
        // `map_dynamic` published a mapping, silently missing it.
        let dynamic = self.dynamic_mappings.read_or_recover();
        if let Some(mapping) = dynamic.iter().rev().find(matches) {
            return Ok(mapping.clone());
        }
        drop(dynamic);
        self.mappings
            .iter()
            .rev()
            .find(matches)
            .cloned()
            .ok_or(RhetError::AddressNotMapped(addr))
    }

    /// Validate a full guest page for the JIT direct-memory fast path.
    ///
    /// Returns the host address of the physical page backing `page` when the
    /// page is fully covered by one cacheable mapping that grants `kind` to
    /// `initiator_id` in `world`, no access checker is active (so slow-path
    /// error reporting is not bypassed), and the mapping target's direct
    /// backing matches `direct`. Otherwise returns `None` and the caller must
    /// use the synchronized MemBus slow path.
    pub fn direct_page_host_addr(
        &self,
        direct: DirectMemory,
        page: u64,
        kind: MemAccessKind,
        initiator_id: u32,
        world: SecurityWorld,
    ) -> Option<u64> {
        if self.checker_enabled.load(Ordering::Acquire)
            || direct.ptr().is_null()
            || self.overlap_policy == OverlapPolicy::Shadow
        {
            return None;
        }
        let page_start = page & !0xFFF;
        let page_end = page_start.checked_add(0x1000)?;
        let mapping = self.find(page_start, initiator_id).ok()?;
        let mapping_end = mapping.base.checked_add(mapping.size)?;
        if mapping.base > page_start || mapping_end < page_end {
            return None;
        }
        if !mapping.attrs.cacheable {
            return None;
        }
        match kind {
            MemAccessKind::Read if !mapping.attrs.readable => return None,
            MemAccessKind::Write if !mapping.attrs.writable => return None,
            MemAccessKind::Read | MemAccessKind::Write => {}
            _ => return None,
        }
        Self::check_mapping_security(&mapping, world).ok()?;
        let target_direct = mapping.target.direct_memory()?;
        if target_direct.ptr() != direct.ptr()
            || target_direct.base() != direct.base()
            || target_direct.size() != direct.size()
        {
            return None;
        }
        let offset = direct.offset_of(page_start)?;
        let host_addr = (direct.ptr() as usize).checked_add(offset)? as u64;
        Some(host_addr)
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
    ) -> RhetResult<()> {
        let mapping = self.find(addr, initiator_id)?;
        Self::check_mapping_security(&mapping, world)
    }
}
