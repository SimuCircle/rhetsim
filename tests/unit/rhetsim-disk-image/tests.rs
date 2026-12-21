use rhetsim_disk_image::*;
use std::fs;

#[test]
fn raw_file_disk_round_trip() {
    let dir = std::env::temp_dir().join(format!("rhetsim-disk-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("disk.img");
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let mut disk = RawFileDisk::open(&path).unwrap();
    assert_eq!(disk.sector_count(), 8);
    let data = [0x5au8; SECTOR_SIZE];
    disk.write_at(SECTOR_SIZE as u64, &data).unwrap();
    disk.flush().unwrap();
    let mut read_back = [0u8; SECTOR_SIZE];
    disk.read_at(SECTOR_SIZE as u64, &mut read_back).unwrap();
    assert_eq!(read_back, data);
    drop(disk);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn raw_image_starting_with_qcow2_magic_is_not_misdetected() {
    let dir = std::env::temp_dir().join(format!("rhetsim-disk-magic-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("raw.img");
    let mut bytes = vec![0u8; 1024];
    bytes[0..4].copy_from_slice(&0x5146_49fbu32.to_be_bytes()); // qcow2 magic
                                                                // Version bytes stay zero, which is not a valid qcow2 version.
    fs::write(&path, &bytes).unwrap();

    let mut disk = open_disk(&path).expect("raw image opens");
    disk.write_at(512, &[0x5a; 512]).unwrap();
    disk.flush().unwrap();
    drop(disk);
    let on_disk = fs::read(&path).unwrap();
    assert_eq!(&on_disk[512..1024], &[0x5a; 512]);
    assert!(!path.with_extension("img.cow").exists());
    assert!(!dir.join("raw.img.cow").exists());
    let _ = fs::remove_dir_all(&dir);
}
