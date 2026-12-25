//! Minimal qcow2 v2/v3 reader and a copy-on-write overlay.
//!
//! The qcow2 base image is opened read-only. Guest writes are captured by
//! [`CowDisk`] in a sibling `<image>.cow` file: a sector bitmap plus a sparse
//! raw data area, so the source image is never modified. The bitmap is
//! persisted on virtio flush and on drop. Compressed clusters (raw DEFLATE,
//! as written by `qemu-img convert -c`) are decompressed on read.

use crate::{BlockDevice, SECTOR_SIZE};
use flate2::read::DeflateDecoder;
use rhetsim_core::error::{RhetError, RhetResult};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

pub const QCOW2_MAGIC: u32 = 0x5146_49fb;

const QCOW_OFLAG_ZERO: u64 = 1 << 0;
pub const QCOW_OFLAG_COMPRESSED: u64 = 1 << 62;
/// Bits 9-55 of an L2 entry hold the host cluster offset.
const QCOW_OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
const HEADER_V2_LEN: usize = 72;
pub const HEADER_V3_LEN: usize = 104;
const L2_CACHE_TABLES: usize = 64;

fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes[..4].try_into().unwrap())
}

fn be64(bytes: &[u8]) -> u64 {
    u64::from_be_bytes(bytes[..8].try_into().unwrap())
}

fn invalid(message: impl Into<String>) -> RhetError {
    RhetError::InvalidConfig(message.into())
}

/// Read-only view of a qcow2 v2/v3 image.
///
/// Compressed clusters are decompressed on read. External data, extended L2
/// entries, encryption and backing files are rejected with a clear error.
pub struct Qcow2Disk {
    file: File,
    file_len: u64,
    version: u32,
    virtual_size: u64,
    cluster_bits: u32,
    cluster_size: u64,
    l1: Vec<u64>,
    /// `(host offset, L2 table)` pairs; a small FIFO cache.
    l2_cache: Vec<(u64, Vec<u64>)>,
    /// Last decompressed cluster, `(guest cluster index, bytes)`.
    compressed_cache: Option<(u64, Vec<u8>)>,
}

impl Qcow2Disk {
    pub fn open(path: &Path) -> RhetResult<Self> {
        let mut file = File::open(path).map_err(|error| {
            RhetError::Internal(format!("open qcow2 image '{}': {error}", path.display()))
        })?;
        let mut header = [0u8; HEADER_V3_LEN];
        file.read_exact(&mut header[..8]).map_err(|error| {
            RhetError::InvalidConfig(format!(
                "qcow2 image '{}' is too short: {error}",
                path.display()
            ))
        })?;
        if be32(&header[..4]) != QCOW2_MAGIC {
            return Err(invalid(format!(
                "'{}' is not a qcow2 image",
                path.display()
            )));
        }
        let version = be32(&header[4..8]);
        let header_len = match version {
            2 => HEADER_V2_LEN,
            3 => HEADER_V3_LEN,
            other => {
                return Err(invalid(format!(
                    "qcow2 image '{}' has unsupported version {other}",
                    path.display()
                )))
            }
        };
        file.read_exact(&mut header[8..header_len])
            .map_err(|error| {
                RhetError::InvalidConfig(format!(
                    "qcow2 image '{}' has a truncated header: {error}",
                    path.display()
                ))
            })?;

        if be64(&header[8..16]) != 0 || be32(&header[16..20]) != 0 {
            return Err(invalid(format!(
                "qcow2 image '{}': backing files are not supported",
                path.display()
            )));
        }
        if be32(&header[32..36]) != 0 {
            return Err(invalid(format!(
                "qcow2 image '{}': encrypted images are not supported",
                path.display()
            )));
        }
        let cluster_bits = be32(&header[20..24]);
        if !(9..=21).contains(&cluster_bits) {
            return Err(invalid(format!(
                "qcow2 image '{}' has invalid cluster_bits {cluster_bits}",
                path.display()
            )));
        }
        let cluster_size = 1u64 << cluster_bits;
        let virtual_size = be64(&header[24..32]) / SECTOR_SIZE as u64 * SECTOR_SIZE as u64;
        if virtual_size == 0 {
            return Err(invalid(format!(
                "qcow2 image '{}' has a zero virtual size",
                path.display()
            )));
        }
        if version >= 3 {
            let incompatible = be64(&header[72..80]);
            // Bit 0 is the dirty flag, which only affects refcounts; anything
            // else (corrupt, external data, compression type, extended L2)
            // changes how guest data is read.
            if incompatible & !1u64 != 0 {
                return Err(invalid(format!(
                    "qcow2 image '{}' uses unsupported incompatible features {incompatible:#x}",
                    path.display()
                )));
            }
        }

        let l1_size = be32(&header[36..40]) as u64;
        let l1_offset = be64(&header[40..48]);
        if l1_size == 0 {
            return Err(invalid(format!(
                "qcow2 image '{}' has an empty L1 table",
                path.display()
            )));
        }
        let l2_entries = cluster_size / 8;
        let required_l1 = virtual_size.div_ceil(cluster_size * l2_entries);
        if l1_size < required_l1 {
            return Err(invalid(format!(
                "qcow2 image '{}': L1 table ({l1_size} entries) cannot cover {} bytes",
                path.display(),
                virtual_size
            )));
        }
        let file_len = file
            .metadata()
            .map_err(|error| {
                RhetError::Internal(format!("stat qcow2 image '{}': {error}", path.display()))
            })?
            .len();
        let l1_bytes = l1_size
            .checked_mul(8)
            .ok_or_else(|| invalid("qcow2 L1 table size overflow"))?;
        let l1_end = l1_offset
            .checked_add(l1_bytes)
            .ok_or_else(|| invalid("qcow2 L1 table offset overflow"))?;
        if l1_end > file_len {
            return Err(invalid(format!(
                "qcow2 image '{}': L1 table lies outside the image",
                path.display()
            )));
        }
        let mut raw = vec![0u8; l1_bytes as usize];
        file.read_exact_at(&mut raw, l1_offset)
            .map_err(|error| RhetError::Internal(format!("read qcow2 L1 table: {error}")))?;
        let l1 = raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| be64(chunk) & QCOW_OFFSET_MASK)
            .collect();

        Ok(Self {
            file,
            file_len,
            version,
            virtual_size,
            cluster_bits,
            cluster_size,
            l1,
            l2_cache: Vec::new(),
            compressed_cache: None,
        })
    }

    fn l2_entry(&mut self, cluster_index: u64) -> RhetResult<u64> {
        let l2_entries = self.cluster_size / 8;
        let l1_index = cluster_index / l2_entries;
        let l2_index = cluster_index % l2_entries;
        let Some(&table_offset) = self.l1.get(l1_index as usize) else {
            return Ok(0);
        };
        if table_offset == 0 {
            return Ok(0);
        }
        if let Some(position) = self
            .l2_cache
            .iter()
            .position(|(offset, _)| *offset == table_offset)
        {
            return Ok(self.l2_cache[position].1[l2_index as usize]);
        }
        if self.l2_cache.len() >= L2_CACHE_TABLES {
            self.l2_cache.remove(0);
        }
        let mut raw = vec![0u8; self.cluster_size as usize];
        self.file
            .read_exact_at(&mut raw, table_offset)
            .map_err(|error| RhetError::Internal(format!("read qcow2 L2 table: {error}")))?;
        let table: Vec<u64> = raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| be64(chunk))
            .collect();
        let entry = table[l2_index as usize];
        self.l2_cache.push((table_offset, table));
        Ok(entry)
    }

    /// Decompress the raw-DEFLATE cluster referenced by `entry`.
    fn compressed_cluster(&mut self, cluster_index: u64, entry: u64) -> RhetResult<Vec<u8>> {
        if let Some((index, data)) = &self.compressed_cache {
            if *index == cluster_index {
                return Ok(data.clone());
            }
        }
        let shift = 62 - (self.cluster_bits - 8);
        let offset_mask = (1u64 << shift) - 1;
        let sector_mask = (1u64 << (self.cluster_bits - 8)) - 1;
        let sectors = ((entry >> shift) & sector_mask) + 1;
        let csize = sectors
            .checked_mul(512)
            .ok_or_else(|| invalid("qcow2 compressed size overflow"))?;
        let offset = entry & offset_mask;
        if offset >= self.file_len {
            return Err(invalid("qcow2 compressed cluster lies outside the image"));
        }
        // The entry's sector count is the allocated size, rounded up to a
        // 512-byte sector. The final compressed cluster may end before the
        // padded size, so read only the bytes actually present in the file;
        // the DEFLATE stream itself still has to fit.
        let available = (self.file_len - offset).min(csize);
        let mut compressed = vec![0u8; available as usize];
        self.file
            .read_exact_at(&mut compressed, offset)
            .map_err(|error| {
                RhetError::Internal(format!("read qcow2 compressed cluster: {error}"))
            })?;
        let mut data = vec![0u8; self.cluster_size as usize];
        let mut decoder = DeflateDecoder::new(&compressed[..]);
        decoder
            .read_exact(&mut data)
            .map_err(|error| invalid(format!("decompress qcow2 cluster: {error}")))?;
        let mut extra = [0u8; 1];
        match decoder.read(&mut extra) {
            Ok(0) => {}
            Ok(_) => return Err(invalid("qcow2 compressed cluster expands past one cluster")),
            Err(error) => return Err(invalid(format!("decompress qcow2 cluster: {error}"))),
        }
        self.compressed_cache = Some((cluster_index, data.clone()));
        Ok(data)
    }
}

impl BlockDevice for Qcow2Disk {
    fn sector_count(&self) -> u64 {
        self.virtual_size / SECTOR_SIZE as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or_else(|| invalid("qcow2 read overflow"))?;
        if end > self.virtual_size {
            return Err(invalid("qcow2 read past the end of the disk"));
        }
        let mut position = offset;
        let mut done = 0usize;
        while done < buf.len() {
            let cluster_index = position >> self.cluster_bits;
            let in_cluster = position & (self.cluster_size - 1);
            let chunk = (buf.len() - done).min((self.cluster_size - in_cluster) as usize);
            let entry = self.l2_entry(cluster_index)?;
            if entry & QCOW_OFLAG_COMPRESSED != 0 {
                let data = self.compressed_cluster(cluster_index, entry)?;
                let start = in_cluster as usize;
                buf[done..done + chunk].copy_from_slice(&data[start..start + chunk]);
            } else if entry == 0 || (self.version >= 3 && entry & QCOW_OFLAG_ZERO != 0) {
                buf[done..done + chunk].fill(0);
            } else {
                let host_offset = entry & QCOW_OFFSET_MASK;
                self.file
                    .read_exact_at(&mut buf[done..done + chunk], host_offset + in_cluster)
                    .map_err(|error| {
                        RhetError::Internal(format!("read qcow2 data cluster: {error}"))
                    })?;
            }
            position += chunk as u64;
            done += chunk;
        }
        Ok(())
    }

    fn write_at(&mut self, _offset: u64, _data: &[u8]) -> RhetResult<()> {
        Err(invalid("qcow2 base images are read-only"))
    }

    fn flush(&mut self) -> RhetResult<()> {
        Ok(())
    }
}

const COW_MAGIC: &[u8; 8] = b"RHCOW01\0";
const COW_VERSION: u32 = 2;
const COW_HEADER_LEN: u64 = 64;

/// Hash of representative sectors of the base image, persisted in the COW
/// header so an overlay cannot be paired with a different base of the same
/// virtual size.
fn base_fingerprint(base: &mut dyn BlockDevice) -> RhetResult<u64> {
    use rhetsim_core::digest::{fnv1a64_update, FNV1A64_OFFSET_BASIS};
    let sectors = base.sector_count();
    let mut hash = fnv1a64_update(FNV1A64_OFFSET_BASIS, &sectors.to_le_bytes());
    let mut read_sector = |sector: u64, hash: &mut u64| -> RhetResult<()> {
        let mut buf = [0u8; SECTOR_SIZE];
        base.read_at(sector * SECTOR_SIZE as u64, &mut buf)?;
        *hash = fnv1a64_update(*hash, &buf);
        Ok(())
    };
    if sectors <= 256 {
        for sector in 0..sectors {
            read_sector(sector, &mut hash)?;
        }
    } else {
        for sector in 0..32 {
            read_sector(sector, &mut hash)?;
        }
        for sector in (sectors - 32)..sectors {
            read_sector(sector, &mut hash)?;
        }
        for step in 0..64u64 {
            let sector = step * (sectors - 1) / 63;
            read_sector(sector, &mut hash)?;
        }
    }
    Ok(hash)
}

/// The default overlay path for a qcow2 image: `<image>.cow`.
pub fn cow_overlay_path(image: &Path) -> PathBuf {
    let mut name = image.as_os_str().to_os_string();
    name.push(".cow");
    PathBuf::from(name)
}

/// Copy-on-write overlay over a read-only [`BlockDevice`].
///
/// Layout of the overlay file: a 64-byte header, a bitmap with one bit per
/// 512-byte sector, then sparse raw sector data. The bitmap is flushed to the
/// header on [`BlockDevice::flush`] and on drop.
pub struct CowDisk {
    base: Box<dyn BlockDevice>,
    file: File,
    path: PathBuf,
    size: u64,
    bitmap: Vec<u8>,
    data_offset: u64,
    dirty: bool,
}

impl CowDisk {
    pub fn open(mut base: Box<dyn BlockDevice>, path: &Path) -> RhetResult<Self> {
        let size = base.sector_count() * SECTOR_SIZE as u64;
        if size == 0 {
            return Err(invalid("cannot create a COW overlay for an empty disk"));
        }
        let fingerprint = base_fingerprint(base.as_mut())?;
        let sectors = size / SECTOR_SIZE as u64;
        let bitmap_len = sectors.div_ceil(8);
        let data_offset = (COW_HEADER_LEN + bitmap_len).div_ceil(4096) * 4096;

        let file = match OpenOptions::new().read(true).write(true).open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .map_err(|error| {
                        RhetError::Internal(format!(
                            "create COW overlay '{}': {error}",
                            path.display()
                        ))
                    })?;
                let header = Self::encode_header(size, bitmap_len, data_offset, fingerprint);
                file.write_all_at(&header, 0).map_err(|error| {
                    RhetError::Internal(format!(
                        "write COW overlay header '{}': {error}",
                        path.display()
                    ))
                })?;
                file.write_all_at(&vec![0u8; bitmap_len as usize], COW_HEADER_LEN)
                    .map_err(|error| {
                        RhetError::Internal(format!(
                            "write COW overlay bitmap '{}': {error}",
                            path.display()
                        ))
                    })?;
                return Ok(Self {
                    base,
                    file,
                    path: path.to_path_buf(),
                    size,
                    bitmap: vec![0u8; bitmap_len as usize],
                    data_offset,
                    dirty: false,
                });
            }
            Err(error) => {
                return Err(RhetError::Internal(format!(
                    "open COW overlay '{}': {error}",
                    path.display()
                )))
            }
        };

        let mut header = [0u8; COW_HEADER_LEN as usize];
        file.read_exact_at(&mut header, 0).map_err(|error| {
            invalid(format!(
                "COW overlay '{}' has a truncated header: {error}",
                path.display()
            ))
        })?;
        if &header[..8] != COW_MAGIC {
            return Err(invalid(format!(
                "'{}' is not a rhetsim COW overlay",
                path.display()
            )));
        }
        let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
        let stored_size = u64::from_le_bytes(header[16..24].try_into().unwrap());
        let stored_bitmap = u64::from_le_bytes(header[24..32].try_into().unwrap());
        let stored_data = u64::from_le_bytes(header[32..40].try_into().unwrap());
        let stored_fingerprint = u64::from_le_bytes(header[40..48].try_into().unwrap());
        if version != COW_VERSION
            || stored_size != size
            || stored_bitmap != bitmap_len
            || stored_data < COW_HEADER_LEN + bitmap_len
            || stored_data % SECTOR_SIZE as u64 != 0
            || stored_fingerprint != fingerprint
        {
            return Err(invalid(format!(
                "COW overlay '{}' does not match this disk; remove it to start over",
                path.display()
            )));
        }
        let mut bitmap = vec![0u8; bitmap_len as usize];
        file.read_exact_at(&mut bitmap, COW_HEADER_LEN)
            .map_err(|error| {
                invalid(format!(
                    "COW overlay '{}' has a truncated bitmap: {error}",
                    path.display()
                ))
            })?;
        Ok(Self {
            base,
            file,
            path: path.to_path_buf(),
            size,
            bitmap,
            data_offset: stored_data,
            dirty: false,
        })
    }

    fn encode_header(
        size: u64,
        bitmap_len: u64,
        data_offset: u64,
        fingerprint: u64,
    ) -> [u8; COW_HEADER_LEN as usize] {
        let mut header = [0u8; COW_HEADER_LEN as usize];
        header[..8].copy_from_slice(COW_MAGIC);
        header[8..12].copy_from_slice(&COW_VERSION.to_le_bytes());
        header[16..24].copy_from_slice(&size.to_le_bytes());
        header[24..32].copy_from_slice(&bitmap_len.to_le_bytes());
        header[32..40].copy_from_slice(&data_offset.to_le_bytes());
        header[40..48].copy_from_slice(&fingerprint.to_le_bytes());
        header
    }

    fn is_present(&self, sector: u64) -> bool {
        self.bitmap[(sector / 8) as usize] & (1 << (sector % 8)) != 0
    }

    fn mark_present(&mut self, sector: u64) {
        self.bitmap[(sector / 8) as usize] |= 1 << (sector % 8);
        self.dirty = true;
    }
}

impl BlockDevice for CowDisk {
    fn sector_count(&self) -> u64 {
        self.size / SECTOR_SIZE as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or_else(|| invalid("COW read overflow"))?;
        if end > self.size {
            return Err(invalid("COW read past the end of the disk"));
        }
        let mut position = offset;
        let mut done = 0usize;
        while position < end {
            let sector = position / SECTOR_SIZE as u64;
            let present = self.is_present(sector);
            let mut run_end = (sector + 1) * SECTOR_SIZE as u64;
            while run_end < end && self.is_present(run_end / SECTOR_SIZE as u64) == present {
                run_end = (run_end + SECTOR_SIZE as u64).min(end);
            }
            let run_end = run_end.min(end);
            let length = (run_end - position) as usize;
            if present {
                self.file
                    .read_exact_at(&mut buf[done..done + length], self.data_offset + position)
                    .map_err(|error| RhetError::Internal(format!("read COW overlay: {error}")))?;
            } else {
                self.base.read_at(position, &mut buf[done..done + length])?;
            }
            position = run_end;
            done += length;
        }
        Ok(())
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> RhetResult<()> {
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| invalid("COW write overflow"))?;
        if end > self.size {
            return Err(invalid("COW write past the end of the disk"));
        }
        let mut sector = offset / SECTOR_SIZE as u64;
        while sector * (SECTOR_SIZE as u64) < end {
            let sector_start = sector * SECTOR_SIZE as u64;
            let segment_start = offset.max(sector_start);
            let segment_end = end.min(sector_start + SECTOR_SIZE as u64);
            let source_start = (segment_start - offset) as usize;
            let source_end = (segment_end - offset) as usize;
            if self.is_present(sector) {
                self.file
                    .write_all_at(
                        &data[source_start..source_end],
                        self.data_offset + sector_start + (segment_start - sector_start),
                    )
                    .map_err(|error| RhetError::Internal(format!("write COW overlay: {error}")))?;
            } else {
                let mut sector_data = [0u8; SECTOR_SIZE];
                self.base.read_at(sector_start, &mut sector_data)?;
                sector_data[(segment_start - sector_start) as usize
                    ..(segment_end - sector_start) as usize]
                    .copy_from_slice(&data[source_start..source_end]);
                self.file
                    .write_all_at(&sector_data, self.data_offset + sector_start)
                    .map_err(|error| RhetError::Internal(format!("write COW overlay: {error}")))?;
                self.mark_present(sector);
            }
            sector += 1;
        }
        Ok(())
    }

    fn flush(&mut self) -> RhetResult<()> {
        if self.dirty {
            self.file
                .write_all_at(&self.bitmap, COW_HEADER_LEN)
                .map_err(|error| {
                    RhetError::Internal(format!("write COW overlay bitmap: {error}"))
                })?;
            self.file
                .sync_data()
                .map_err(|error| RhetError::Internal(format!("sync COW overlay: {error}")))?;
            self.dirty = false;
        }
        Ok(())
    }
}

impl Drop for CowDisk {
    fn drop(&mut self) {
        if let Err(error) = self.flush() {
            // Drop cannot return an error to the caller; surface the failure
            // through the structured log channel instead of silently losing
            // overlay data. Callers that need a hard guarantee must call
            // `flush()` explicitly before dropping.
            tracing::warn!(
                target: "rhetsim::disk",
                path = %self.path.display(),
                "qcow2 COW overlay flush on drop failed: {error}"
            );
        }
    }
}
