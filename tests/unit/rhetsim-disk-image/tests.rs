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
