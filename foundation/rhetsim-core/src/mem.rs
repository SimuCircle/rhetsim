//! MemTarget / AddressTranslator — 内存子系统接口

use crate::error::{RhetError, RhetResult};
use crate::security::MemSecurity;

/// 内存访问粒度
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemAccessSize {
    /// 8 位访问
    U8 = 1,
    /// 16 位访问
    U16 = 2,
    /// 32 位访问
    U32 = 4,
    /// 64 位访问
    U64 = 8,
    /// 128 位访问
    U128 = 16,
}

/// Analytical memory timing parameters.
///
/// `bandwidth_gbps` is in GB/s; in this model 1 GB/s equals 1 byte/ns.
/// These parameters are an accounting declaration only and are not wired into
/// the `MemBus`/`MemTarget` access path; memory components expose modeled
/// `service_ns` values or opt-in transaction adapters separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryTiming {
    /// Fixed access latency in nanoseconds.
    pub latency_ns: u64,
    /// Peak bandwidth in GB/s.
    pub bandwidth_gbps: u64,
    /// Number of requests serviced concurrently.
    pub queue_depth: u32,
}

impl Default for MemoryTiming {
    fn default() -> Self {
        Self {
            latency_ns: 80,
            bandwidth_gbps: 25,
            queue_depth: 16,
        }
    }
}

impl MemoryTiming {
    /// Create timing parameters.
    pub fn new(latency_ns: u64, bandwidth_gbps: u64, queue_depth: u32) -> Self {
        Self {
            latency_ns,
            bandwidth_gbps,
            queue_depth,
        }
    }

    /// Modeled service time for `bytes` with `queued` outstanding requests.
    ///
    /// The model adds one latency per queue-depth wave plus the transfer time.
    /// It is an analytical approximation, not a calibrated DRAM model.
    pub fn service_ns(&self, bytes: u64, queued: u32) -> u64 {
        let waves = u64::from(queued.checked_div(self.queue_depth).unwrap_or(0)) + 1;
        let latency = self.latency_ns.saturating_mul(waves);
        let transfer = bytes.checked_div(self.bandwidth_gbps).unwrap_or(0);
        latency.saturating_add(transfer)
    }

    /// Peak bandwidth in bytes per nanosecond.
    pub fn bandwidth_bytes_per_ns(&self) -> u64 {
        self.bandwidth_gbps
    }
}

/// 访问类型（用于 AddressTranslator）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemAccessKind {
    /// 读访问
    Read,
    /// 写访问
    Write,
    /// 取指访问
    Execute,
}

/// 原子读-改-写操作（RISC-V AMO 的语义）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomicOp {
    /// 交换
    Swap,
    /// 加法
    Add,
    /// 按位异或
    Xor,
    /// 按位与
    And,
    /// 按位或
    Or,
    /// 有符号最小值
    Min,
    /// 有符号最大值
    Max,
    /// 无符号最小值
    MinU,
    /// 无符号最大值
    MaxU,
}

/// 内存访问属性
#[derive(Debug, Clone, Copy, Default)]
pub struct MemAttrs {
    /// 可读
    pub readable: bool,
    /// 可写
    pub writable: bool,
    /// 可执行
    pub executable: bool,
    /// 可缓存
    pub cacheable: bool,
    /// 安全属性，默认 NonSecure
    pub security: MemSecurity,
    /// 是否允许设备 DMA 访问该映射（默认允许；MMIO/设备寄存器映射应关闭）
    pub dma_allowed: bool,
}

impl MemAttrs {
    /// 可读写、不可执行、可缓存
    pub fn rw() -> Self {
        Self {
            readable: true,
            writable: true,
            executable: false,
            cacheable: true,
            security: MemSecurity::NonSecure,
            dma_allowed: true,
        }
    }

    /// 只读、不可执行、可缓存
    pub fn ro() -> Self {
        Self {
            readable: true,
            writable: false,
            executable: false,
            cacheable: true,
            security: MemSecurity::NonSecure,
            dma_allowed: true,
        }
    }

    /// 可读可执行、不可写、可缓存
    pub fn rx() -> Self {
        Self {
            readable: true,
            writable: false,
            executable: true,
            cacheable: true,
            security: MemSecurity::NonSecure,
            dma_allowed: true,
        }
    }

    /// 禁止设备 DMA 访问此映射（MMIO/设备寄存器等不可重入目标）。
    pub fn without_dma(mut self) -> Self {
        self.dma_allowed = false;
        self
    }
}

/// Guest physical memory access used by device models (DMA).
///
/// KVM backends implement this over their guest RAM mapping; component models
/// implement it over a DRAM `MemTarget`. Addresses are guest physical.
pub trait GuestMem: Send + Sync {
    /// Read `len` bytes from guest physical address `addr`.
    fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>>;
    /// Write `data` to guest physical address `addr`.
    fn write_guest(&self, addr: u64, data: &[u8]) -> RhetResult<()>;
}

/// 可被地址访问的单元 — 必须线程安全，read 不修改可观察状态
pub trait MemTarget: Send + Sync {
    /// realize 时由 MemBus 分配的唯一 ID
    fn target_id(&self) -> u32;

    /// 此 Target 覆盖的地址范围基址
    fn base(&self) -> u64;

    /// 地址范围大小
    fn size(&self) -> u64;

    /// 从目标地址空间读取
    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64>;
    /// 向目标地址空间写入
    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()>;

    /// 携带访问发起者（hart 序号或 DMA 设备 id）的读取。需要按发起者区分
    /// 本地视图的目标（如 K230 的 CLINT/PLIC）覆盖此方法；默认忽略发起者。
    fn read_from(&self, offset: u64, size: MemAccessSize, _initiator: u32) -> RhetResult<u64> {
        self.read(offset, size)
    }

    /// 携带访问发起者的写入。语义同 [`MemTarget::read_from`]。
    fn write_from(
        &self,
        offset: u64,
        size: MemAccessSize,
        val: u64,
        _initiator: u32,
    ) -> RhetResult<()> {
        self.write(offset, size, val)
    }

    /// 原子读取。默认实现等价于 `read`；RAM 类目标应覆盖为真正的原子访问。
    fn atomic_load(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        self.read(offset, size)
    }

    /// 原子读-改-写，返回旧值。默认实现是读取、计算、写入，只有在目标本身
    /// 对所有访问串行化时才具备原子性；RAM 类目标应覆盖。
    fn atomic_rmw(
        &self,
        offset: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> RhetResult<u64> {
        let old = self.read(offset, size)?;
        let new = apply_atomic_op(old, src, size, op);
        self.write(offset, size, new)?;
        Ok(old)
    }

    /// 原子比较交换：当前值等于 `expected` 时写入 `new`，返回当前值。
    /// 默认实现同样只在目标串行化所有访问时才具备原子性。
    fn atomic_cas(
        &self,
        offset: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> RhetResult<u64> {
        let mask = access_mask(size);
        let old = self.read(offset, size)? & mask;
        if old == (expected & mask) {
            self.write(offset, size, new & mask)?;
        }
        Ok(old)
    }

    /// 批量读（DMA / TCG 块操作优化路径）
    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = self.read(offset + i as u64, MemAccessSize::U8)? as u8;
        }
        Ok(())
    }

    /// 批量写
    fn write_bulk(&self, offset: u64, buf: &[u8]) -> RhetResult<()> {
        for (i, b) in buf.iter().enumerate() {
            self.write(offset + i as u64, MemAccessSize::U8, *b as u64)?;
        }
        Ok(())
    }

    /// Write one logical transfer split into contiguous target chunks.
    ///
    /// The default implementation forwards each chunk to [`MemTarget::write_bulk`].
    /// Targets with a multi-call transaction (such as external-domain windows)
    /// override this to keep one transaction across all chunks.
    fn write_bulk_chunks(&self, chunks: &[(u64, &[u8])]) -> RhetResult<()> {
        for (offset, buf) in chunks {
            self.write_bulk(*offset, buf)?;
        }
        Ok(())
    }

    /// 直接内存指针（RAM 优化：返回指针，避免拷贝；只有 RAM 类实现）
    fn as_raw_ptr(&self) -> Option<*mut u8> {
        None
    }

    /// Stable host backing view for the JIT fast-TLB direct path, if this
    /// target is plain RAM whose buffer never moves. Device/MMIO targets keep
    /// the default `None` and always take the slow MemBus path.
    fn direct_memory(&self) -> Option<DirectMemory> {
        None
    }
}

/// Reject access widths the 64-bit `MemTarget` interface cannot represent.
///
/// A 128-bit access cannot round-trip through the `u64` read/write API, so
/// callers must reject it explicitly instead of silently truncating it.
pub fn validate_access_size(size: MemAccessSize) -> RhetResult<()> {
    match size {
        MemAccessSize::U128 => Err(RhetError::InvalidAccessSize(16)),
        _ => Ok(()),
    }
}

/// Mask of the valid bits for an access width.
pub fn access_mask(size: MemAccessSize) -> u64 {
    match size {
        MemAccessSize::U8 => u8::MAX as u64,
        MemAccessSize::U16 => u16::MAX as u64,
        MemAccessSize::U32 => u32::MAX as u64,
        MemAccessSize::U64 | MemAccessSize::U128 => u64::MAX,
    }
}

/// 计算一次原子操作的写入值。`old`/`src` 的低位有效，结果按访问宽度截断。
pub fn apply_atomic_op(old: u64, src: u64, size: MemAccessSize, op: AtomicOp) -> u64 {
    let mask = access_mask(size);
    let old = old & mask;
    let src = src & mask;
    match op {
        AtomicOp::Swap => src,
        AtomicOp::Add => old.wrapping_add(src) & mask,
        AtomicOp::Xor => old ^ src,
        AtomicOp::And => old & src,
        AtomicOp::Or => old | src,
        AtomicOp::Min => signed_min_max(old, src, size, true),
        AtomicOp::Max => signed_min_max(old, src, size, false),
        AtomicOp::MinU => {
            if old < src {
                old
            } else {
                src
            }
        }
        AtomicOp::MaxU => {
            if old > src {
                old
            } else {
                src
            }
        }
    }
}

fn signed_min_max(old: u64, src: u64, size: MemAccessSize, is_min: bool) -> u64 {
    let bits = match size {
        MemAccessSize::U8 => 8,
        MemAccessSize::U16 => 16,
        MemAccessSize::U32 => 32,
        MemAccessSize::U64 | MemAccessSize::U128 => 64,
    };
    let shift = 64 - bits;
    let a = ((old << shift) as i64) >> shift;
    let b = ((src << shift) as i64) >> shift;
    let r = if is_min { a.min(b) } else { a.max(b) };
    (r as u64) & access_mask(size)
}

/// 一个稳定的共享 RAM 原始视图，供单线程 JIT fast-TLB 路径使用；MTTCG
/// 多 hart 模式会在启用时清除该句柄并改走同步的 MemBus 路径。
///
/// 持有者必须保证：缓冲区在 `DirectMemory` 存在期间不会被重新分配或释放，
/// 且不会与其它线程并发访问同一缓冲区。
#[derive(Debug, Clone, Copy)]
pub struct DirectMemory {
    ptr: *mut u8,
    base: u64,
    size: u64,
}

// SAFETY: the handle only contains a pointer to a buffer whose stability and
// lifetime are guaranteed by the owner (see the type-level contract above).
unsafe impl Send for DirectMemory {}
// SAFETY: the same owner-guaranteed stable buffer contract makes shared
// access safe; callers synchronize guest accesses by the documented rules.
unsafe impl Sync for DirectMemory {}

impl DirectMemory {
    /// # Safety
    /// `ptr` must point to `size` readable/writable bytes of a stable buffer
    /// mapped at guest physical `base`, and that buffer must outlive every use
    /// of the returned handle.
    pub unsafe fn new(ptr: *mut u8, base: u64, size: u64) -> Self {
        Self { ptr, base, size }
    }

    /// Host pointer to the first byte of the buffer.
    pub fn ptr(&self) -> *mut u8 {
        self.ptr
    }

    /// Guest physical base address.
    pub fn base(&self) -> u64 {
        self.base
    }

    /// Buffer size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Host offset for a guest physical address inside this buffer.
    pub fn offset_of(&self, pa: u64) -> Option<usize> {
        if pa >= self.base && pa - self.base < self.size {
            Some((pa - self.base) as usize)
        } else {
            None
        }
    }
}

/// 地址转换接口（MMU / IOMMU 接入点）
pub trait AddressTranslator: Send + Sync {
    /// Stage-1：VA → IPA（Guest OS 页表，EL1 控制）
    fn translate_s1(&self, va: u64, asid: u16, access: MemAccessKind) -> RhetResult<u64>;

    /// Stage-2：IPA → PA（Hypervisor 页表，EL2 控制，P1 新增）
    fn translate_s2(&self, ipa: u64, vmid: u16, access: MemAccessKind) -> RhetResult<u64>;

    /// 两阶段级联：VA → IPA → PA
    fn translate_s1s2(
        &self,
        va: u64,
        asid: u16,
        vmid: u16,
        access: MemAccessKind,
    ) -> RhetResult<u64> {
        let ipa = self.translate_s1(va, asid, access)?;
        self.translate_s2(ipa, vmid, access)
    }

    /// TLB flush（VM 销毁或 VMID 回收）
    fn flush_tlb_vmid(&self, vmid: u16);

    /// TLB flush（进程切换）
    fn flush_tlb_asid(&self, asid: u16);
}

/// CPU 特权级（P0 定义，P1 在 TCG 前端使用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivilegeLevel {
    // ARM
    /// ARM EL0
    EL0,
    /// ARM EL1
    EL1,
    /// ARM EL2
    EL2,
    /// ARM EL3
    EL3,
    // x86
    /// x86 Ring 0
    Ring0,
    /// x86 Ring 1
    Ring1,
    /// x86 Ring 2
    Ring2,
    /// x86 Ring 3
    Ring3,
    /// VMX non-root（Guest）
    RingMinus1,
    // RISC-V
    /// RISC-V U-mode
    U,
    /// RISC-V S-mode
    S,
    /// RISC-V H-mode
    H,
    /// RISC-V M-mode
    M,
}
