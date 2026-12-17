//! Memory abstraction for the DPU endpoint.
//!
//! In platform mode the inner DRAM and virtio SRAM are child-domain memory
//! units; the endpoint bridges to their host views. Standalone device tests
//! use local buffers with the same base/size contract.

use rhetsim_component::rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_component::rhetsim_core::host::HostMemory;
use rhetsim_component::rhetsim_core::mem::{DirectMemory, MemAccessSize, MemTarget};
use std::sync::{Arc, Mutex, RwLock};

enum Backing {
    Local(RwLock<Vec<u8>>),
    Host(Mutex<Option<Arc<dyn HostMemory>>>),
}

/// Byte-addressable memory used by the endpoint (inner DRAM or virtio SRAM).
pub struct DpuMemory {
    id: String,
    base: u64,
    size: u64,
    backing: Backing,
}

impl DpuMemory {
    /// Create a zeroed local memory buffer.
    pub fn local(id: &str, base: u64, size: usize) -> Self {
        Self {
            id: id.to_string(),
            base,
            size: size as u64,
            backing: Backing::Local(RwLock::new(vec![0u8; size])),
        }
    }

    /// Create a memory handle that is bound to a child-domain host memory
    /// view once the child domain is realized.
    pub fn deferred(id: &str, base: u64, size: u64) -> Self {
        Self {
            id: id.to_string(),
            base,
            size,
            backing: Backing::Host(Mutex::new(None)),
        }
    }

    /// Bind a deferred memory handle to a host view.
    pub fn bind_host(&self, host: Arc<dyn HostMemory>) -> OmniResult<()> {
        let Backing::Host(slot) = &self.backing else {
            return Err(OmniError::InvalidState(format!(
                "memory '{}' is local and cannot bind a host view",
                self.id
            )));
        };
        let mut slot = slot
            .lock()
            .map_err(|_| OmniError::Internal(format!("memory '{}' lock poisoned", self.id)))?;
        *slot = Some(host);
        Ok(())
    }

    /// Stable memory id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Guest physical base address.
    pub fn base(&self) -> u64 {
        self.base
    }

    /// Memory size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    fn host(&self) -> OmniResult<Option<Arc<dyn HostMemory>>> {
        match &self.backing {
            Backing::Local(_) => Ok(None),
            Backing::Host(slot) => slot
                .lock()
                .map(|guard| guard.clone())
                .map_err(|_| OmniError::Internal(format!("memory '{}' lock poisoned", self.id))),
        }
    }

    /// Copy `out.len()` bytes from relative offset `offset`.
    pub fn read_bytes(&self, offset: u64, out: &mut [u8]) -> OmniResult<()> {
        if let Some(host) = self.host()? {
            return host.read_bytes(offset, out);
        }
        let Backing::Local(data) = &self.backing else {
            return Err(OmniError::InvalidState(format!(
                "memory '{}' is not bound to a child-domain memory",
                self.id
            )));
        };
        let data = data
            .read()
            .map_err(|error| OmniError::Internal(error.to_string()))?;
        let start = usize::try_from(offset)
            .ok()
            .filter(|start| {
                start
                    .checked_add(out.len())
                    .is_some_and(|end| end <= data.len())
            })
            .ok_or(OmniError::AddressNotMapped(self.base + offset))?;
        out.copy_from_slice(&data[start..start + out.len()]);
        Ok(())
    }

    /// Write bytes at relative offset `offset`.
    pub fn write_bytes(&self, offset: u64, data: &[u8]) -> OmniResult<()> {
        if let Some(host) = self.host()? {
            return host.write_bytes(offset, data);
        }
        let Backing::Local(mem) = &self.backing else {
            return Err(OmniError::InvalidState(format!(
                "memory '{}' is not bound to a child-domain memory",
                self.id
            )));
        };
        let mut mem = mem
            .write()
            .map_err(|error| OmniError::Internal(error.to_string()))?;
        let start = usize::try_from(offset)
            .ok()
            .filter(|start| {
                start
                    .checked_add(data.len())
                    .is_some_and(|end| end <= mem.len())
            })
            .ok_or(OmniError::AddressNotMapped(self.base + offset))?;
        mem[start..start + data.len()].copy_from_slice(data);
        Ok(())
    }

    /// Clear the backing memory.
    pub fn clear(&self) -> OmniResult<()> {
        match &self.backing {
            Backing::Local(mem) => {
                let mut mem = mem
                    .write()
                    .map_err(|error| OmniError::Internal(error.to_string()))?;
                mem.fill(0);
                Ok(())
            }
            Backing::Host(slot) => {
                let guard = slot.lock().map_err(|_| {
                    OmniError::Internal(format!("memory '{}' lock poisoned", self.id))
                })?;
                match guard.as_ref() {
                    Some(host) => host.clear(),
                    None => Ok(()),
                }
            }
        }
    }

    pub(crate) fn read_bulk(&self, offset: u64, out: &mut [u8]) -> OmniResult<()> {
        self.read_bytes(offset, out)
    }

    pub(crate) fn write_bulk(&self, offset: u64, data: &[u8]) -> OmniResult<()> {
        self.write_bytes(offset, data)
    }
}

impl MemTarget for DpuMemory {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let len = size as usize;
        let mut buf = vec![0u8; len];
        self.read_bytes(offset, &mut buf)?;
        Ok(u64::from_le_bytes(
            buf.iter()
                .copied()
                .chain(std::iter::repeat(0))
                .take(8)
                .collect::<Vec<_>>()
                .try_into()
                .unwrap(),
        ))
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> OmniResult<()> {
        let len = size as usize;
        let bytes = val.to_le_bytes();
        if len > bytes.len() {
            let mut wide = [0u8; 16];
            wide[..bytes.len()].copy_from_slice(&bytes);
            self.write_bytes(offset, &wide[..len])
        } else {
            self.write_bytes(offset, &bytes[..len])
        }
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> OmniResult<()> {
        self.read_bytes(offset, buf)
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> OmniResult<()> {
        self.write_bytes(offset, buf)
    }
}

impl HostMemory for DpuMemory {
    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn read_bytes(&self, offset: u64, out: &mut [u8]) -> OmniResult<()> {
        DpuMemory::read_bytes(self, offset, out)
    }

    fn write_bytes(&self, offset: u64, data: &[u8]) -> OmniResult<()> {
        DpuMemory::write_bytes(self, offset, data)
    }

    fn host_info(&self) -> (*mut u8, u64, u64) {
        match &self.backing {
            Backing::Local(data) => {
                let data = data.read().unwrap();
                (data.as_ptr() as *mut u8, self.base, self.size)
            }
            Backing::Host(slot) => slot
                .lock()
                .ok()
                .and_then(|guard| guard.as_ref().map(|host| host.host_info()))
                .unwrap_or((std::ptr::null_mut(), self.base, self.size)),
        }
    }

    fn enable_mttcg_raw(&self) -> Option<DirectMemory> {
        match &self.backing {
            Backing::Host(slot) => slot
                .lock()
                .ok()
                .and_then(|guard| guard.as_ref().and_then(|host| host.enable_mttcg_raw())),
            Backing::Local(_) => None,
        }
    }

    fn clear(&self) -> OmniResult<()> {
        DpuMemory::clear(self)
    }
}
