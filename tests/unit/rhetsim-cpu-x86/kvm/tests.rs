use rhetsim_core::error::RhetError;
use rhetsim_cpu_x86::kvm::memory::{page_aligned_size, GuestMemory};
use rhetsim_cpu_x86::kvm::PAGE_SIZE;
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

#[test]
fn guest_memory_page_aligned_size_checks_overflow() {
    assert_eq!(page_aligned_size(0).unwrap(), PAGE_SIZE);
    assert_eq!(page_aligned_size(1).unwrap(), PAGE_SIZE);
    assert_eq!(page_aligned_size(PAGE_SIZE).unwrap(), PAGE_SIZE);
    assert_eq!(page_aligned_size(PAGE_SIZE + 1).unwrap(), 2 * PAGE_SIZE);
    assert!(page_aligned_size(usize::MAX).is_err());
    let error = match GuestMemory::new(usize::MAX) {
        Ok(_) => panic!("overflowing size must fail"),
        Err(error) => error,
    };
    assert!(matches!(error, RhetError::InvalidConfig(_)), "{error}");
}

#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
#[test]
fn wake_latch_retries_after_timeout_between_check_and_run() {
    use rhetsim_cpu_x86::kvm::WakeLatch;

    let latch = WakeLatch::new();

    // Worker checks the latched request immediately before KVM_RUN.
    assert!(!latch.is_requested());
    assert!(!latch.needs_kick());

    // The slice deadline fires after that check but before the KVM_RUN ioctl.
    // Its first SIGUSR1 is consumed by the no-op handler before KVM_RUN enters
    // the guest, so the request must remain latched and keep needing a kick.
    latch.request();
    assert!(latch.is_requested());
    assert!(latch.needs_kick());

    // The kicker re-delivers SIGUSR1; the worker wakes, observes the latched
    // request, leaves the run loop and acknowledges it.
    assert!(latch.is_requested());
    latch.acknowledge();
    assert!(!latch.needs_kick());
}

#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
#[test]
fn wake_latch_does_not_kick_after_worker_acknowledges() {
    use rhetsim_cpu_x86::kvm::WakeLatch;

    let latch = WakeLatch::new();
    latch.acknowledge();
    // Late timeout request after the worker already left the run loop is still
    // recorded, but needs no further signals.
    latch.request();
    assert!(latch.is_requested());
    assert!(!latch.needs_kick());
}

#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
#[test]
fn smp_reset_returns_all_aps_to_wait_for_sipi() {
    use kvm_bindings::{KVM_MP_STATE_INIT_RECEIVED, KVM_MP_STATE_RUNNABLE};
    use rhetsim_cpu_x86::kvm::{CpuMode, KvmCpu};
    use rhetsim_kit::unit::Unit;

    if !KvmCpu::available() {
        return;
    }
    let mut cpu = KvmCpu::new_with_irqchip_smp("cpu0", 16 * 1024 * 1024, CpuMode::Protected32, 2)
        .expect("create 2-vCPU VM");
    cpu.set_vcpu_mp_state(1, KVM_MP_STATE_RUNNABLE)
        .expect("make AP runnable");
    Unit::reset(&mut cpu).expect("reset SMP VM");
    assert_eq!(
        cpu.vcpu_mp_state(1).expect("AP mp state"),
        KVM_MP_STATE_INIT_RECEIVED
    );
}

#[cfg(all(feature = "kvm", target_arch = "x86_64"))]
#[test]
fn invalid_vcpu_count_is_a_controlled_error() {
    use rhetsim_cpu_x86::kvm::{CpuMode, KvmCpu};

    let error = KvmCpu::new_with_irqchip_smp("cpu0", 16 * 1024 * 1024, CpuMode::Protected32, 0)
        .err()
        .expect("zero vCPUs must be rejected");
    assert!(matches!(error, RhetError::InvalidConfig(_)), "{error}");
}

#[test]
fn guest_memory_is_send_sync_and_stable_under_host_access() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<GuestMemory>();

    let memory = GuestMemory::new(4096).expect("guest memory");
    let (ptr, _, _) = memory.host_info();
    assert!(!ptr.is_null());
    memory.write_bytes(0, &[0xAA; 64]).expect("write");
    assert_eq!(unsafe { *ptr }, 0xAA);
    let mut out = [0u8; 64];
    memory.read_bytes(0, &mut out).expect("read");
    assert_eq!(out, [0xAA; 64]);
    unsafe { ptr.write(0x55) };
    assert_eq!(memory.read(0, 1).expect("read ptr write"), vec![0x55]);
}
