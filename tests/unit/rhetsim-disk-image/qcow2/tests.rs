use flate2::write::DeflateEncoder;
use flate2::Compression;
use rhetsim_disk_image::qcow2::*;
use rhetsim_disk_image::BlockDevice;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rhetsim-qcow2-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Build a 2 KiB v3 image with 512-byte clusters, one allocated cluster.
fn build_image(path: &Path) {
    let mut image = vec![0u8; 4 * 512];
    image[0..4].copy_from_slice(&QCOW2_MAGIC.to_be_bytes());
    image[4..8].copy_from_slice(&3u32.to_be_bytes());
    image[20..24].copy_from_slice(&9u32.to_be_bytes());
    image[24..32].copy_from_slice(&2048u64.to_be_bytes());
    image[36..40].copy_from_slice(&1u32.to_be_bytes());
    image[40..48].copy_from_slice(&512u64.to_be_bytes());
    image[100..104].copy_from_slice(&(HEADER_V3_LEN as u32).to_be_bytes());
    image[512..520].copy_from_slice(&(1024u64 | (1 << 63)).to_be_bytes());
    image[1024..1032].copy_from_slice(&(1536u64 | (1 << 63)).to_be_bytes());
    image[1536..2048].fill(0xab);
    fs::write(path, &image).unwrap();
}

#[test]
fn reads_allocated_and_unallocated_clusters() {
    let dir = temp_dir("read");
    let path = dir.join("base.qcow2");
    build_image(&path);
    let mut disk = Qcow2Disk::open(&path).unwrap();
    assert_eq!(disk.sector_count(), 4);
    let mut buf = vec![0u8; 512];
    disk.read_at(0, &mut buf).unwrap();
    assert!(buf.iter().all(|byte| *byte == 0xab));
    buf.fill(1);
    disk.read_at(512, &mut buf).unwrap();
    assert!(buf.iter().all(|byte| *byte == 0));
    // A read crossing the allocated cluster boundary is split correctly.
    let mut cross = vec![0u8; 512];
    disk.read_at(256, &mut cross).unwrap();
    assert!(cross[..256].iter().all(|byte| *byte == 0xab));
    assert!(cross[256..].iter().all(|byte| *byte == 0));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn decompresses_compressed_clusters() {
    let dir = temp_dir("compressed");
    let path = dir.join("compressed.qcow2");
    let mut image = vec![0u8; 4 * 512];
    image[0..4].copy_from_slice(&QCOW2_MAGIC.to_be_bytes());
    image[4..8].copy_from_slice(&3u32.to_be_bytes());
    image[20..24].copy_from_slice(&9u32.to_be_bytes());
    image[24..32].copy_from_slice(&2048u64.to_be_bytes());
    image[36..40].copy_from_slice(&1u32.to_be_bytes());
    image[40..48].copy_from_slice(&512u64.to_be_bytes());
    image[100..104].copy_from_slice(&(HEADER_V3_LEN as u32).to_be_bytes());
    image[512..520].copy_from_slice(&(1024u64 | (1 << 63)).to_be_bytes());

    let mut compressed = Vec::new();
    {
        let mut encoder = DeflateEncoder::new(&mut compressed, Compression::default());
        encoder.write_all(&[0xab; 512]).unwrap();
        encoder.finish().unwrap();
    }
    assert!(compressed.len() <= 512);
    image[1536..1536 + compressed.len()].copy_from_slice(&compressed);
    image[1024..1032].copy_from_slice(&(1536u64 | QCOW_OFLAG_COMPRESSED).to_be_bytes());
    fs::write(&path, &image).unwrap();

    let mut disk = Qcow2Disk::open(&path).unwrap();
    let mut buf = vec![0u8; 512];
    disk.read_at(0, &mut buf).unwrap();
    assert!(buf.iter().all(|byte| *byte == 0xab));
    // The cache serves a second read.
    buf.fill(0);
    disk.read_at(0, &mut buf).unwrap();
    assert!(buf.iter().all(|byte| *byte == 0xab));
    // A read crossing into the unallocated next cluster is split.
    let mut cross = vec![0u8; 512];
    disk.read_at(256, &mut cross).unwrap();
    assert!(cross[..256].iter().all(|byte| *byte == 0xab));
    assert!(cross[256..].iter().all(|byte| *byte == 0));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn decompresses_a_tail_cluster_padded_past_the_file_end() {
    let dir = temp_dir("compressed-tail");
    let path = dir.join("tail.qcow2");
    let mut image = vec![0u8; 4 * 512];
    image[0..4].copy_from_slice(&QCOW2_MAGIC.to_be_bytes());
    image[4..8].copy_from_slice(&3u32.to_be_bytes());
    image[20..24].copy_from_slice(&9u32.to_be_bytes());
    image[24..32].copy_from_slice(&2048u64.to_be_bytes());
    image[36..40].copy_from_slice(&1u32.to_be_bytes());
    image[40..48].copy_from_slice(&512u64.to_be_bytes());
    image[100..104].copy_from_slice(&(HEADER_V3_LEN as u32).to_be_bytes());
    image[512..520].copy_from_slice(&(1024u64 | (1 << 63)).to_be_bytes());

    let mut compressed = Vec::new();
    {
        let mut encoder = DeflateEncoder::new(&mut compressed, Compression::default());
        encoder.write_all(&[0xcd; 512]).unwrap();
        encoder.finish().unwrap();
    }
    // One allocated sector at 1600 bytes would end at 2112, past the
    // 2048-byte file; only the actual DEFLATE stream is present.
    let offset = 1600u64;
    assert!(offset + compressed.len() as u64 <= image.len() as u64);
    image[offset as usize..offset as usize + compressed.len()].copy_from_slice(&compressed);
    image[1024..1032].copy_from_slice(&(offset | QCOW_OFLAG_COMPRESSED).to_be_bytes());
    fs::write(&path, &image).unwrap();

    let mut disk = Qcow2Disk::open(&path).unwrap();
    let mut buf = vec![0u8; 512];
    disk.read_at(0, &mut buf).unwrap();
    assert!(buf.iter().all(|byte| *byte == 0xcd));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cow_overlay_round_trip() {
    let dir = temp_dir("cow");
    let path = dir.join("base.qcow2");
    build_image(&path);
    let overlay = cow_overlay_path(&path);

    let mut cow = CowDisk::open(Box::new(Qcow2Disk::open(&path).unwrap()), &overlay).unwrap();
    assert_eq!(cow.sector_count(), 4);
    // Partial write into an unallocated cluster keeps the rest zero.
    cow.write_at(514, &[0xcd; 4]).unwrap();
    let mut buf = [0u8; 8];
    cow.read_at(512, &mut buf).unwrap();
    assert_eq!(buf, [0, 0, 0xcd, 0xcd, 0xcd, 0xcd, 0, 0]);
    // Partial write into an allocated cluster keeps the base bytes.
    cow.write_at(0, &[0x11, 0x22]).unwrap();
    let mut buf = [0u8; 4];
    cow.read_at(0, &mut buf).unwrap();
    assert_eq!(buf, [0x11, 0x22, 0xab, 0xab]);
    cow.flush().unwrap();
    drop(cow);

    // The base image is untouched.
    let mut base = Qcow2Disk::open(&path).unwrap();
    let mut buf = [0u8; 2];
    base.read_at(0, &mut buf).unwrap();
    assert_eq!(buf, [0xab, 0xab]);

    // Reopening the overlay sees the persisted bitmap and data.
    let mut cow = CowDisk::open(Box::new(Qcow2Disk::open(&path).unwrap()), &overlay).unwrap();
    let mut buf = [0u8; 8];
    cow.read_at(512, &mut buf).unwrap();
    assert_eq!(buf, [0, 0, 0xcd, 0xcd, 0xcd, 0xcd, 0, 0]);
    let mut buf = [0u8; 4];
    cow.read_at(0, &mut buf).unwrap();
    assert_eq!(buf, [0x11, 0x22, 0xab, 0xab]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cow_overlay_rejects_a_mismatched_disk() {
    let dir = temp_dir("mismatch");
    let path = dir.join("base.qcow2");
    build_image(&path);
    let overlay = dir.join("other.cow");
    CowDisk::open(Box::new(Qcow2Disk::open(&path).unwrap()), &overlay).unwrap();
    let other = Box::new(rhetsim_disk_image::MemoryDisk::new(vec![0u8; 1024]));
    assert!(CowDisk::open(other, &overlay).is_err());
    let _ = fs::remove_dir_all(&dir);
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn randomized_cow_reads_and_writes_match_a_shadow_image() {
    let dir = temp_dir("fuzz-cow");
    let overlay = dir.join("fuzz.cow");
    let base = Box::new(rhetsim_disk_image::MemoryDisk::new(vec![0u8; 4096]));
    let mut cow = CowDisk::open(base, &overlay).unwrap();
    let mut shadow = vec![0u8; 4096];
    let mut rng = Lcg(0x6469_736b_6675_7a7a);
    for iteration in 0..512 {
        let len = (rng.next() as usize) % 64 + 1;
        let offset = (rng.next() as usize) % (4096 - len + 1);
        if rng.next() & 1 == 0 {
            let data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            cow.write_at(offset as u64, &data).expect("cow write");
            shadow[offset..offset + len].copy_from_slice(&data);
        } else {
            let mut buf = vec![0u8; len];
            cow.read_at(offset as u64, &mut buf).expect("cow read");
            assert_eq!(buf, &shadow[offset..offset + len], "iteration {iteration}");
        }
        if iteration % 64 == 63 {
            cow.flush().expect("flush");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupted_qcow2_images_never_panic() {
    let dir = temp_dir("fuzz-corrupt");
    let mut rng = Lcg(0x7163_6f77_6675_7a7a);
    let sizes = [0usize, 8, 72, 104, 512, 1024, 2048];
    for seed in 0..64usize {
        let len = sizes[seed % sizes.len()];
        let mut data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        if len >= 8 && seed % 2 == 0 {
            data[0..4].copy_from_slice(&QCOW2_MAGIC.to_be_bytes());
            data[4..8].copy_from_slice(&3u32.to_be_bytes());
        }
        let path = dir.join(format!("corrupt-{seed}.qcow2"));
        fs::write(&path, &data).unwrap();
        if let Ok(mut disk) = Qcow2Disk::open(&path) {
            let mut buf = [0u8; 64];
            let _ = disk.read_at(0, &mut buf);
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cow_overlay_rejects_a_different_base_of_the_same_size() {
    let dir = temp_dir("same-size-mismatch");
    let overlay = dir.join("disk.cow");
    let first = Box::new(rhetsim_disk_image::MemoryDisk::new(vec![0x11; 2048]));
    CowDisk::open(first, &overlay).unwrap();
    let second = Box::new(rhetsim_disk_image::MemoryDisk::new(vec![0x22; 2048]));
    let error = CowDisk::open(second, &overlay).err().expect("mismatch");
    assert!(
        error.to_string().contains("does not match"),
        "unexpected error: {error}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cow_overlay_drop_persists_dirty_bitmap() {
    let dir = temp_dir("cow-drop");
    let path = dir.join("base.qcow2");
    build_image(&path);
    let overlay = cow_overlay_path(&path);
    {
        let mut cow = CowDisk::open(Box::new(Qcow2Disk::open(&path).unwrap()), &overlay).unwrap();
        cow.write_at(512, &[0x5a; 8]).unwrap();
        // No explicit flush: Drop best-effort persists the dirty bitmap.
    }
    let mut cow = CowDisk::open(Box::new(Qcow2Disk::open(&path).unwrap()), &overlay).unwrap();
    let mut buf = [0u8; 8];
    cow.read_at(512, &mut buf).unwrap();
    assert_eq!(buf, [0x5a; 8]);
    let _ = fs::remove_dir_all(&dir);
}
