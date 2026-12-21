use rhetsim_dpu_sapphire::memory::DpuMemory;
use rhetsim_dpu_sapphire::regs::M5D_CMD_OFFSET;
use rhetsim_dpu_sapphire::regs::M5D_CMP_OFFSET;
use rhetsim_dpu_sapphire::regs::M5D_READY_MAGIC;
use rhetsim_dpu_sapphire::regs::M5D_READY_OFFSET;
use rhetsim_dpu_sapphire::regs::M5D_VERSION;
use rhetsim_dpu_sapphire::virtio_service::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

fn ready(dram: &DpuMemory, magic: u64, version: u32) {
    let mut bytes = [0u8; 16];
    bytes[0..8].copy_from_slice(&magic.to_le_bytes());
    bytes[8..12].copy_from_slice(&version.to_le_bytes());
    dram.write_bytes(M5D_READY_OFFSET, &bytes).unwrap();
}

fn read_seq(dram: &DpuMemory) -> u64 {
    let mut command = [0u8; 8];
    dram.read_bytes(M5D_CMD_OFFSET, &mut command).unwrap();
    u64::from_le_bytes(command)
}

fn complete(dram: &DpuMemory, seq: u64, used: u32) {
    let mut completion = [0u8; COMPLETION_BYTES];
    completion[0..8].copy_from_slice(&seq.to_le_bytes());
    completion[8..12].copy_from_slice(&used.to_le_bytes());
    dram.write_bytes(M5D_CMP_OFFSET, &completion).unwrap();
}

fn descs() -> [VirtioChainDesc; 1] {
    [VirtioChainDesc {
        addr: 0,
        len: 16,
        flags: 0,
    }]
}

#[test]
fn command_and_completion_handshake_is_poll_driven() {
    let dram = Arc::new(DpuMemory::local("m5d-test", 0, 0x10_0000));
    let now = Arc::new(AtomicU64::new(0));
    let time = Arc::clone(&now);
    let service = VirtioService::new(Arc::clone(&dram), 0)
        .with_time_source(Arc::new(move || time.load(Ordering::Acquire)));

    assert!(!service.ready());
    ready(&dram, M5D_READY_MAGIC, M5D_VERSION);
    assert!(service.ready());
    ready(&dram, M5D_READY_MAGIC, M5D_VERSION + 1);
    assert!(!service.ready());
    ready(&dram, M5D_READY_MAGIC, M5D_VERSION);

    let first = service.submit(0, &descs()).unwrap();
    assert_eq!(first, VirtioSubmit::Pending);
    assert!(service.has_pending());
    assert_eq!(service.poll().unwrap(), None);

    let seq = read_seq(&dram);
    assert_ne!(seq, 0, "command sequence must start non-zero");
    complete(&dram, seq, 7);
    assert_eq!(service.poll().unwrap(), Some(7));
    assert!(!service.has_pending());
    assert_eq!(service.poll().unwrap(), None, "no pending command remains");
}

#[test]
fn pending_command_times_out_on_simulated_time() {
    let dram = Arc::new(DpuMemory::local("m5d-test", 0, 0x10_0000));
    let now = Arc::new(AtomicU64::new(10));
    let time = Arc::clone(&now);
    let service = VirtioService::new(Arc::clone(&dram), 0)
        .with_time_source(Arc::new(move || time.load(Ordering::Acquire)));

    assert_eq!(service.submit(0, &descs()).unwrap(), VirtioSubmit::Pending);
    let seq = read_seq(&dram);
    now.store(10 + SERVICE_TIMEOUT_NS - 1, Ordering::Release);
    assert_eq!(
        service.poll().unwrap(),
        None,
        "still within simulated budget"
    );

    now.store(10 + SERVICE_TIMEOUT_NS, Ordering::Release);
    let error = service.poll().expect_err("simulated timeout");
    assert!(error.to_string().contains(&format!("seq {seq}")), "{error}");
    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(!service.has_pending());

    // A fresh command can be submitted after the timeout cleared the slot.
    assert_eq!(service.submit(0, &descs()).unwrap(), VirtioSubmit::Pending);
    assert_ne!(read_seq(&dram), seq);
}

#[test]
fn reset_clears_pending_command_and_restarts_sequence() {
    let dram = Arc::new(DpuMemory::local("m5d-test", 0, 0x10_0000));
    let service = VirtioService::new(Arc::clone(&dram), 0);
    assert_eq!(service.submit(0, &descs()).unwrap(), VirtioSubmit::Pending);
    assert!(service.has_pending());
    service.reset();
    assert!(!service.has_pending());
    assert_eq!(service.poll().unwrap(), None);
    assert_eq!(service.submit(0, &descs()).unwrap(), VirtioSubmit::Pending);
    assert_eq!(read_seq(&dram), 1);
}
