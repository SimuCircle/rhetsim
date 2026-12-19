use rhetsim_cpu_x86::kvm::memory::GuestMemory;
use rhetsim_kit::host::HostMemory;

#[test]
fn guest_memory_host_view_round_trips() {
    let memory = GuestMemory::new(4096).expect("guest memory");
    assert_eq!(memory.base(), 0);
    assert_eq!(memory.size(), 4096);
    memory.write_bytes(0x20, &[1, 2, 3, 4]).expect("write");
    let mut out = [0u8; 4];
    memory.read_bytes(0x20, &mut out).expect("read");
    assert_eq!(out, [1, 2, 3, 4]);
    assert!(memory.read_bytes(4094, &mut out).is_err());
    let (ptr, base, size) = memory.host_info();
    assert!(!ptr.is_null());
    assert_eq!((base, size), (0, 4096));
}
