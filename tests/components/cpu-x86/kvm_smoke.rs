//! x86 KVM smoke test: run a tiny real-mode payload that writes to COM1 and
//! halts. Skipped when /dev/kvm is unavailable.

#![cfg(all(feature = "kvm", target_arch = "x86_64"))]

#[path = "../../support/mod.rs"]
mod support;

use rhetsim_cpu_x86::{CpuMode, KvmCpu};
use rhetsim_kit::backend::execution::ExecutionBackend;
use std::time::{Duration, Instant};

/// 16-bit real-mode code: `mov dx, 0x3f8; mov al, <byte>; out dx, al` per byte,
/// then `hlt`.
fn com1_payload(message: &[u8]) -> Vec<u8> {
    let mut code = Vec::new();
    for &byte in message {
        code.extend_from_slice(&[0xba, 0xf8, 0x03]); // mov dx, 0x03f8
        code.extend_from_slice(&[0xb0, byte]); // mov al, imm8
        code.push(0xee); // out dx, al
    }
    code.push(0xf4); // hlt
    code
}

#[test]
fn real_mode_writes_com1_and_halts() {
    if !support::require_kvm("x86 KVM smoke test") {
        return;
    }

    let marker = b"RHETSIM_X86_KVM_OK\n";
    let mut cpu = KvmCpu::new("cpu0", 16 * 1024 * 1024).expect("create KVM CPU");
    cpu.load(0x1000, &com1_payload(marker))
        .expect("load real-mode payload");
    cpu.set_entry(0x1000, 0x8000).expect("set entry");

    let exits = cpu.run().expect("run vCPU");
    assert!(exits > 0, "the vCPU should have produced at least one exit");
    assert!(cpu.halted(), "the payload should halt");
    assert_eq!(cpu.output(), marker);
}

#[test]
fn flat_exec_honors_budget_and_survives_pause() {
    if !support::require_kvm("x86 KVM slice test") {
        return;
    }

    let mut cpu = KvmCpu::new("cpu0", 16 * 1024 * 1024).expect("create KVM CPU");
    // jmp $ — keeps KVM_RUN blocked until the slice deadline checker signals.
    cpu.load(0x1000, &[0xeb, 0xfe]).expect("load loop");
    cpu.set_entry(0x1000, 0x8000).expect("set entry");
    assert!(ExecutionBackend::supports_pause(&cpu));

    ExecutionBackend::pause(&mut cpu).expect("pause");
    assert_eq!(cpu.exec(1_000_000).expect("paused exec"), 0);
    ExecutionBackend::resume(&mut cpu).expect("resume");

    let budget_ns = 20_000_000;
    let started = Instant::now();
    let consumed = cpu.exec(budget_ns).expect("bounded flat slice");
    let elapsed = started.elapsed();
    assert_eq!(consumed, budget_ns);
    assert!(!cpu.halted(), "timed-out slice must keep the vCPU runnable");
    assert!(
        elapsed >= Duration::from_millis(5),
        "slice returned far before its budget: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "slice ignored its budget: {elapsed:?}"
    );
}

#[test]
fn repeated_flat_slices_do_not_lose_deadline_wakeups() {
    if !support::require_kvm("x86 KVM repeated slice test") {
        return;
    }

    let mut cpu = KvmCpu::new("cpu0", 16 * 1024 * 1024).expect("create KVM CPU");
    // jmp $ — every slice ends only through the deadline checker's wakeups.
    cpu.load(0x1000, &[0xeb, 0xfe]).expect("load loop");
    cpu.set_entry(0x1000, 0x8000).expect("set entry");

    let budget_ns = 1_000_000;
    for slice in 0..50 {
        let started = Instant::now();
        assert_eq!(
            cpu.exec(budget_ns).expect("repeated bounded slice"),
            budget_ns
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "slice {slice} lost its deadline wakeup: {:?}",
            started.elapsed()
        );
        assert!(!cpu.halted(), "timed-out slice must stay runnable");
    }
}

#[test]
fn smp_stop_joins_spinning_vcpus() {
    if !support::require_kvm("x86 KVM SMP stop test") {
        return;
    }

    let mut cpu = KvmCpu::new_with_irqchip_smp("cpu0", 16 * 1024 * 1024, CpuMode::Protected32, 2)
        .expect("create 2-vCPU KVM CPU");
    // BSP spins in the guest; the AP stays in wait-for-SIPI until stopped.
    cpu.load(0x1000, &[0xeb, 0xfe]).expect("load loop");
    cpu.set_entry(0x1000, 0x8000).expect("set entry");

    let started = Instant::now();
    cpu.run_smp(Duration::from_millis(20), &mut |_| true)
        .expect("bounded SMP run");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "SMP stop hung while joining vCPU threads: {:?}",
        started.elapsed()
    );
    assert_eq!(cpu.vcpu_count(), 2, "vCPUs must be restored after stop");
    assert!(!cpu.halted(), "timed-out SMP slice must stay runnable");
}

#[test]
fn max_exits_persists_across_flat_slices() {
    if !support::require_kvm("x86 KVM max-exit test") {
        return;
    }

    let mut cpu = KvmCpu::new("cpu0", 16 * 1024 * 1024).expect("create KVM CPU");
    // mov dx, 0x80; mov al, 0; out dx, al; jmp $ — one I/O exit then spin.
    cpu.load(0x1000, &[0xba, 0x80, 0x00, 0xb0, 0x00, 0xee, 0xeb, 0xfe])
        .expect("load payload");
    cpu.set_entry(0x1000, 0x8000).expect("set entry");

    let budget = 10_000_000;
    assert_eq!(cpu.exec(budget).expect("first slice"), budget);
    cpu.set_max_exits(1);
    let error = cpu.exec(budget).expect_err("cumulative max-exits guard");
    assert!(error.to_string().contains("exceeded 1 exits"), "{error}");
    assert_eq!(cpu.vcpu_count(), 1, "vCPU must be restored after error");
}
