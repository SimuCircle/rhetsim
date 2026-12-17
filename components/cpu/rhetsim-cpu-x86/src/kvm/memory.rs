//! Page-aligned guest RAM backing a KVM memory slot.

use super::*;

/// Page-aligned, zeroed guest RAM backing one KVM memory slot.
pub(crate) struct GuestMemory {
    /// Stored as `usize` so the owner can be `Send + Sync` without a manual
    /// unsafe impl; the allocation itself is still owned and freed in `Drop`.
    ptr: usize,
    size: usize,
    layout: Layout,
}

impl GuestMemory {
    pub(crate) fn new(size: usize) -> OmniResult<Self> {
        let size = size.max(PAGE_SIZE).div_ceil(PAGE_SIZE) * PAGE_SIZE;
        let layout = Layout::from_size_align(size, PAGE_SIZE)
            .map_err(|e| OmniError::InvalidConfig(format!("guest memory layout: {e}")))?;
        // SAFETY: the layout is valid (non-zero size, power-of-two alignment).
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err(OmniError::Internal(format!(
                "failed to allocate {size} bytes of guest memory"
            )));
        }
        Ok(Self {
            ptr: ptr as usize,
            size,
            layout,
        })
    }

    pub(super) fn as_ptr(&self) -> *mut u8 {
        self.ptr as *mut u8
    }

    pub(crate) fn size(&self) -> usize {
        self.size
    }

    pub(crate) fn write(&self, addr: u64, data: &[u8]) -> OmniResult<()> {
        let addr = usize::try_from(addr).map_err(|_| {
            OmniError::InvalidConfig(format!("guest address {addr:#x} does not fit host usize"))
        })?;
        let end = addr
            .checked_add(data.len())
            .ok_or_else(|| OmniError::InvalidConfig("guest load address overflow".into()))?;
        if end > self.size {
            return Err(OmniError::InvalidConfig(format!(
                "guest image {addr:#x}..{end:#x} does not fit {} bytes of guest memory",
                self.size
            )));
        }
        // SAFETY: the range was bounds-checked above and the buffer is owned by
        // this object, stable for its lifetime.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), self.as_ptr().add(addr), data.len());
        }
        Ok(())
    }

    pub(crate) fn read(&self, addr: u64, len: usize) -> OmniResult<Vec<u8>> {
        let addr = usize::try_from(addr).map_err(|_| {
            OmniError::InvalidConfig(format!("guest address {addr:#x} does not fit host usize"))
        })?;
        let end = addr
            .checked_add(len)
            .ok_or_else(|| OmniError::InvalidConfig("guest read address overflow".into()))?;
        if end > self.size {
            return Err(OmniError::InvalidConfig(format!(
                "guest read {addr:#x}..{end:#x} does not fit {} bytes of guest memory",
                self.size
            )));
        }
        let mut data = vec![0u8; len];
        // SAFETY: the range was bounds-checked above and the buffer is owned by
        // this object, stable for its lifetime.
        unsafe {
            std::ptr::copy_nonoverlapping(self.as_ptr().add(addr), data.as_mut_ptr(), len);
        }
        Ok(data)
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        // SAFETY: the pointer and layout come from the matching `alloc_zeroed`.
        unsafe { dealloc(self.ptr as *mut u8, self.layout) };
    }
}

impl GuestMem for GuestMemory {
    fn read_guest(&self, addr: u64, len: usize) -> OmniResult<Vec<u8>> {
        GuestMemory::read(self, addr, len)
    }

    fn write_guest(&self, addr: u64, data: &[u8]) -> OmniResult<()> {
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

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> OmniResult<()> {
        let data = GuestMemory::read(self, offset, out.len())?;
        out.copy_from_slice(&data);
        Ok(())
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> OmniResult<()> {
        GuestMemory::write(self, offset, data)
    }

    fn host_info(&self) -> (*mut u8, u64, u64) {
        (self.as_ptr(), 0, self.size as u64)
    }

    fn enable_mttcg_raw(&self) -> Option<rhetsim_kit::rhetsim_core::mem::DirectMemory> {
        None
    }
}
