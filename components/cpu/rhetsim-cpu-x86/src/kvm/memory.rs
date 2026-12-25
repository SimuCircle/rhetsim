//! Page-aligned guest RAM backing a KVM memory slot.

use super::*;
use std::sync::atomic::AtomicPtr;
use std::sync::RwLock;

/// Round a guest memory size up to a non-zero multiple of [`PAGE_SIZE`].
///
/// All arithmetic is checked so absurd sizes report `InvalidConfig` instead
/// of overflowing (and panicking in debug builds or under-allocating in
/// release builds).
pub fn page_aligned_size(size: usize) -> RhetResult<usize> {
    let size = size.max(PAGE_SIZE);
    let pages = size
        .checked_add(PAGE_SIZE - 1)
        .ok_or_else(|| RhetError::InvalidConfig(format!("guest memory size {size} overflows")))?
        / PAGE_SIZE;
    pages
        .checked_mul(PAGE_SIZE)
        .ok_or_else(|| RhetError::InvalidConfig(format!("guest memory size {size} overflows")))
}

/// Page-aligned, zeroed guest RAM backing one KVM memory slot.
pub struct GuestMemory {
    /// Stable allocation pointer shared with KVM and host-side DMA paths.
    /// `AtomicPtr` preserves pointer provenance and keeps `GuestMemory`
    /// `Send + Sync` without a manual unsafe impl.
    ptr: AtomicPtr<u8>,
    size: usize,
    layout: Layout,
    /// Serializes host-side reads/writes (vCPU helpers, device DMA and host
    /// diagnostics) so concurrent accesses never overlap unsynchronized
    /// `copy_nonoverlapping` calls.
    access: RwLock<()>,
}

impl GuestMemory {
    pub fn new(size: usize) -> RhetResult<Self> {
        let size = page_aligned_size(size)?;
        let layout = Layout::from_size_align(size, PAGE_SIZE)
            .map_err(|e| RhetError::InvalidConfig(format!("guest memory layout: {e}")))?;
        // SAFETY: the layout is valid (non-zero size, power-of-two alignment).
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err(RhetError::Internal(format!(
                "failed to allocate {size} bytes of guest memory"
            )));
        }
        Ok(Self {
            ptr: AtomicPtr::new(ptr),
            size,
            layout,
            access: RwLock::new(()),
        })
    }

    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr.load(Ordering::Relaxed)
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn write(&self, addr: u64, data: &[u8]) -> RhetResult<()> {
        let addr = usize::try_from(addr).map_err(|_| {
            RhetError::InvalidConfig(format!("guest address {addr:#x} does not fit host usize"))
        })?;
        let end = addr
            .checked_add(data.len())
            .ok_or_else(|| RhetError::InvalidConfig("guest load address overflow".into()))?;
        if end > self.size {
            return Err(RhetError::InvalidConfig(format!(
                "guest image {addr:#x}..{end:#x} does not fit {} bytes of guest memory",
                self.size
            )));
        }
        let _guard = self.access.write().unwrap_or_else(|err| err.into_inner());
        // SAFETY: the range was bounds-checked above, the buffer is owned by
        // this object and stable for its lifetime, and the write lock
        // excludes other host-side accesses.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), self.as_ptr().add(addr), data.len());
        }
        Ok(())
    }

    pub fn read(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        let addr = usize::try_from(addr).map_err(|_| {
            RhetError::InvalidConfig(format!("guest address {addr:#x} does not fit host usize"))
        })?;
        let end = addr
            .checked_add(len)
            .ok_or_else(|| RhetError::InvalidConfig("guest read address overflow".into()))?;
        if end > self.size {
            return Err(RhetError::InvalidConfig(format!(
                "guest read {addr:#x}..{end:#x} does not fit {} bytes of guest memory",
                self.size
            )));
        }
        let mut data = vec![0u8; len];
        let _guard = self.access.read().unwrap_or_else(|err| err.into_inner());
        // SAFETY: the range was bounds-checked above, the buffer is owned by
        // this object and stable for its lifetime, and the read lock excludes
        // concurrent host-side writes.
        unsafe {
            std::ptr::copy_nonoverlapping(self.as_ptr().add(addr), data.as_mut_ptr(), len);
        }
        Ok(data)
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        // SAFETY: the pointer and layout come from the matching `alloc_zeroed`.
        unsafe { dealloc(self.as_ptr(), self.layout) };
    }
}

impl GuestMem for GuestMemory {
    fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        GuestMemory::read(self, addr, len)
    }

    fn write_guest(&self, addr: u64, data: &[u8]) -> RhetResult<()> {
        GuestMemory::write(self, addr, data)
    }
}

impl HostMemory for GuestMemory {
    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        self.size as u64
    }

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> RhetResult<()> {
        let data = GuestMemory::read(self, offset, out.len())?;
        out.copy_from_slice(&data);
        Ok(())
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> RhetResult<()> {
        GuestMemory::write(self, offset, data)
    }

    fn host_info(&self) -> (*mut u8, u64, u64) {
        (self.as_ptr(), 0, self.size as u64)
    }

    fn enable_mttcg_raw(&self) -> Option<rhetsim_kit::mem::DirectMemory> {
        None
    }
}
