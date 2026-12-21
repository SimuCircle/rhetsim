//! Disk image backends shared by block transports.
//!
//! A [`BlockDevice`] is a sector-addressable image. [`MemoryDisk`] is
//! volatile, [`RawFileDisk`] reads and writes a raw image in place, and a
//! qcow2 image is served read-only through a persisted [`CowDisk`] overlay.
//! [`open_disk`] selects the backend from the image magic.

pub mod qcow2;

pub use qcow2::{cow_overlay_path, CowDisk, Qcow2Disk};

use rhetsim_core::error::{RhetError, RhetResult};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::Path;

/// Sector size exposed to block transports.
pub const SECTOR_SIZE: usize = 512;

/// A sector-addressable block device.
pub trait BlockDevice: Send {
    fn sector_count(&self) -> u64;
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> RhetResult<()>;
    fn write_at(&mut self, offset: u64, data: &[u8]) -> RhetResult<()>;
    fn flush(&mut self) -> RhetResult<()>;
}

/// A raw image held in host memory; writes are volatile.
pub struct MemoryDisk {
    data: Vec<u8>,
}

impl MemoryDisk {
    pub fn new(mut data: Vec<u8>) -> Self {
        data.truncate(data.len() / SECTOR_SIZE * SECTOR_SIZE);
        Self { data }
    }
}

impl BlockDevice for MemoryDisk {
    fn sector_count(&self) -> u64 {
        (self.data.len() / SECTOR_SIZE) as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        let start = offset as usize;
        let end = start
            .checked_add(buf.len())
            .ok_or_else(|| RhetError::Internal("disk read overflow".into()))?;
        let slice = self
            .data
            .get(start..end)
            .ok_or_else(|| RhetError::Internal("disk read past end of disk".into()))?;
        buf.copy_from_slice(slice);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> RhetResult<()> {
        let start = offset as usize;
        let end = start
            .checked_add(data.len())
            .ok_or_else(|| RhetError::Internal("disk write overflow".into()))?;
        let slice = self
            .data
            .get_mut(start..end)
            .ok_or_else(|| RhetError::Internal("disk write past end of disk".into()))?;
        slice.copy_from_slice(data);
        Ok(())
    }

    fn flush(&mut self) -> RhetResult<()> {
        Ok(())
    }
}

/// A raw image backed by a host file; guest writes are persisted.
pub struct RawFileDisk {
    file: File,
    size: u64,
}

impl RawFileDisk {
    pub fn open(path: &Path) -> RhetResult<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|error| {
                RhetError::Internal(format!("open disk image '{}': {error}", path.display()))
            })?;
        let size = file
            .metadata()
            .map_err(|error| {
                RhetError::Internal(format!("stat disk image '{}': {error}", path.display()))
            })?
            .len();
        if size == 0 || size % SECTOR_SIZE as u64 != 0 {
            return Err(RhetError::InvalidConfig(format!(
                "disk image '{}' must be a non-empty multiple of {SECTOR_SIZE} bytes",
                path.display()
            )));
        }
        Ok(Self { file, size })
    }
}

impl BlockDevice for RawFileDisk {
    fn sector_count(&self) -> u64 {
        self.size / SECTOR_SIZE as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or_else(|| RhetError::Internal("disk read overflow".into()))?;
        if end > self.size {
            return Err(RhetError::Internal("disk read past end of disk".into()));
        }
        self.file
            .read_exact_at(buf, offset)
            .map_err(|error| RhetError::Internal(format!("disk image read: {error}")))
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> RhetResult<()> {
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| RhetError::Internal("disk write overflow".into()))?;
        if end > self.size {
            return Err(RhetError::Internal("disk write past end of disk".into()));
        }
        self.file
            .write_all_at(data, offset)
            .map_err(|error| RhetError::Internal(format!("disk image write: {error}")))
    }

    fn flush(&mut self) -> RhetResult<()> {
        self.file
            .sync_data()
            .map_err(|error| RhetError::Internal(format!("disk image flush: {error}")))
    }
}

/// Open a raw or qcow2 image, detecting the format by magic.
///
/// Raw images are written in place. qcow2 images stay read-only; guest writes
/// go to a `<image>.cow` overlay that persists across runs.
pub fn open_disk(path: &Path) -> RhetResult<Box<dyn BlockDevice>> {
    let mut file = File::open(path).map_err(|error| {
        RhetError::Internal(format!("open disk image '{}': {error}", path.display()))
    })?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).map_err(|error| {
        RhetError::InvalidConfig(format!(
            "disk image '{}' is too short: {error}",
            path.display()
        ))
    })?;
    // A raw image may coincidentally start with the qcow2 magic; only treat
    // it as qcow2 when the version field is 2 or 3 as well.
    let mut version = [0u8; 4];
    let is_qcow2 = u32::from_be_bytes(magic) == qcow2::QCOW2_MAGIC
        && file.read_exact(&mut version).is_ok()
        && matches!(u32::from_be_bytes(version), 2 | 3);
    drop(file);
    if is_qcow2 {
        let base: Box<dyn BlockDevice> = Box::new(Qcow2Disk::open(path)?);
        Ok(Box::new(CowDisk::open(base, &cow_overlay_path(path))?))
    } else {
        Ok(Box::new(RawFileDisk::open(path)?))
    }
}
