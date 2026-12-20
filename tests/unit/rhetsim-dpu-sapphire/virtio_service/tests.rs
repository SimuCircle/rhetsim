use rhetsim_dpu_sapphire::memory::DpuMemory;
use rhetsim_dpu_sapphire::regs::M5D_CMD_OFFSET;
use rhetsim_dpu_sapphire::regs::M5D_CMP_OFFSET;
use rhetsim_dpu_sapphire::regs::M5D_READY_MAGIC;
use rhetsim_dpu_sapphire::regs::M5D_READY_OFFSET;
use rhetsim_dpu_sapphire::regs::M5D_VERSION;
use rhetsim_dpu_sapphire::virtio_service::*;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use std::time::Instant;

#[test]
fn command_and_completion_handshake() {
    let dram = Arc::new(DpuMemory::local("m5d-test", 0, 0x10_0000));
    let service = Arc::new(VirtioService::new(Arc::clone(&dram), 0));
    let worker_dram = Arc::clone(&dram);
    let worker = thread::spawn(move || {
        let mut ready = [0u8; 16];
        ready[0..8].copy_from_slice(&M5D_READY_MAGIC.to_le_bytes());
        ready[8..12].copy_from_slice(&M5D_VERSION.to_le_bytes());
        worker_dram.write_bytes(M5D_READY_OFFSET, &ready).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let mut command = [0u8; 8];
            worker_dram
                .read_bytes(M5D_CMD_OFFSET, &mut command)
                .unwrap();
            let seq = u64::from_le_bytes(command);
            if seq != 0 {
                let mut completion = [0u8; COMPLETION_BYTES];
                completion[0..8].copy_from_slice(&seq.to_le_bytes());
                completion[8..12].copy_from_slice(&7u32.to_le_bytes());
                worker_dram
                    .write_bytes(M5D_CMP_OFFSET, &completion)
                    .unwrap();
                return;
            }
            if Instant::now() >= deadline {
                panic!("test service did not receive a command");
            }
            thread::sleep(Duration::from_micros(50));
        }
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while !service.ready() {
        assert!(Instant::now() < deadline, "service did not become ready");
        thread::sleep(Duration::from_micros(50));
    }
    let used = service
        .submit(
            0,
            &[VirtioChainDesc {
                addr: 0,
                len: 16,
                flags: 0,
            }],
        )
        .unwrap();
    assert_eq!(used, 7);
    worker.join().unwrap();
}
