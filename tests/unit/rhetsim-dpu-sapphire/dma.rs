//! Endpoint DMA and MSI-X tests.

use super::*;
use crate::helpers::*;

#[test]
fn dma_registers_and_msix_layout() {
    let recorder = Arc::new(Recorder::default());
    let mut device = test_device((1, 0, 2), recorder).unwrap();

    assert_eq!(read_u32(&mut device, 0x00), MAGIC);
    assert_eq!(read_u32(&mut device, 0x04), VERSION);
    assert_eq!(read_u32(&mut device, FEATURES_OFFSET), FEATURES);
    assert_eq!(read_u32(&mut device, DMA_ID_OFFSET), DMA_ID);
    assert_eq!(read_u32(&mut device, DMA_VERSION_OFFSET), DMA_VERSION);
    assert_eq!(
        read_u64(&mut device, DMA_CAPS_OFFSET) & 0xff,
        u64::from(DMA_HAS_READ | DMA_HAS_WRITE)
    );
    assert_eq!(
        read_u64(&mut device, DMA_CAPS_OFFSET) >> 32,
        u64::from(DMA_INNER_SIZE)
    );
    assert_eq!(read_u64(&mut device, DMA_INNER_BASE_OFFSET), DMA_INNER_BASE);
    assert_eq!(read_u32(&mut device, DMA_INNER_SIZE_OFFSET), DMA_INNER_SIZE);
    assert_eq!(read_u32(&mut device, JOB_ID_OFFSET), JOB_ID);
    assert_eq!(read_u32(&mut device, JOB_VERSION_OFFSET), JOB_VERSION);
    assert_eq!(read_u64(&mut device, JOB_CAPS_OFFSET), JOB_CAPS);
    assert_eq!(read_u64(&mut device, JOB_QUEUE_BASE_OFFSET), JOB_QUEUE_BASE);
    assert_eq!(
        read_u32(&mut device, JOB_QUEUE_SIZE_OFFSET),
        JOB_QUEUE_BYTES as u32
    );
    assert_eq!(
        read_u32(&mut device, JOB_QUEUE_COUNT_OFFSET),
        JOB_QUEUE_COUNT as u32
    );
    assert_eq!(
        device.config_read(0x42, 2) as u16 & 0x7ff,
        MSIX_TABLE_SIZE_FIELD
    );

    // The table-size field is read-only and START always reads as 0.
    device.config_write(0x42, 2, 0xffff);
    assert_eq!(device.config_read(0x42, 2) as u16 & 0x7ff, 1);
    write_mmio(&mut device, DMA_CTRL_OFFSET, &1u32.to_le_bytes());
    assert_eq!(read_u32(&mut device, DMA_CTRL_OFFSET) & 1, 0);
}

#[test]
fn dma_registers_accept_partial_writes() {
    let recorder = Arc::new(Recorder::default());
    let mut device = test_device((1, 0, 3), recorder).unwrap();

    let host = 0x1122_3344_5566_7788u64;
    for (index, byte) in host.to_le_bytes().iter().enumerate() {
        write_mmio(&mut device, DMA_HOST_ADDR_OFFSET + index as u64, &[*byte]);
    }
    assert_eq!(read_u64(&mut device, DMA_HOST_ADDR_OFFSET), host);

    let len = 0x0002_0000u32;
    for (index, byte) in len.to_le_bytes().iter().enumerate() {
        write_mmio(&mut device, DMA_LEN_OFFSET + index as u64, &[*byte]);
    }
    assert_eq!(read_u32(&mut device, DMA_LEN_OFFSET), len);

    // Read-only/completion registers ignore writes.
    write_mmio(&mut device, DMA_ID_OFFSET, &0xffff_ffffu32.to_le_bytes());
    write_mmio(
        &mut device,
        DMA_STATUS_OFFSET,
        &0xffff_ffffu32.to_le_bytes(),
    );
    assert_eq!(read_u32(&mut device, DMA_ID_OFFSET), DMA_ID);
    assert_eq!(read_u32(&mut device, DMA_STATUS_OFFSET), 0);
}

#[test]
fn dma_copies_both_directions_and_completes_with_vector_one() {
    let recorder = Arc::new(Recorder::default());
    let guest = MockGuest::new(1024 * 1024);
    guest.fill(0x1000, |index| (index.wrapping_mul(7) + 3) as u8);
    let Some(mut device) = dma_device(&recorder, &guest, guest.len() as u64) else {
        return;
    };

    program_whitelist(
        &mut device,
        0,
        0x1000,
        0x50000,
        WL_VALID | WL_HOST_READ | WL_HOST_WRITE,
    );
    program_msix(&mut device, 0, 0xFEE0_0000, 0x42, false);
    program_msix(&mut device, 1, 0xFEE0_1000, 0x43, false);
    enable_msix(&mut device);

    let inner = DMA_INNER_BASE + 0x1_0000;
    let len = 0x2_0000u32;
    submit_dma(&mut device, 0x1000, inner, len, DMA_OP_COPY_H2D, true);
    let status = wait_dma(&mut device);
    assert_eq!(status & DMA_STATUS_DONE, DMA_STATUS_DONE);
    assert_eq!(status_code(status), STATUS_OK);
    assert_eq!(read_u32(&mut device, DMA_XFERRED_OFFSET), len);
    assert_eq!(read_u32(&mut device, DMA_SEQ_OFFSET), 1);

    let mut window = vec![0u8; len as usize];
    assert!(device.mmio_read(WINDOW_OFFSET + 0x1_0000, &mut window));
    assert_eq!(window, guest.bytes(0x1000, len as usize));
    wait_until(|| vector_count(&recorder, 1) == 1);

    guest.fill(0x30000, |_| 0);
    let pattern: Vec<u8> = (0..len as usize)
        .map(|index| (index.wrapping_mul(13) ^ 0x5a) as u8)
        .collect();
    write_mmio(&mut device, WINDOW_OFFSET + 0x1_0000, &pattern);
    submit_dma(&mut device, 0x30000, inner, len, DMA_OP_COPY_D2H, true);
    let status = wait_dma(&mut device);
    assert_eq!(status & DMA_STATUS_DONE, DMA_STATUS_DONE);
    assert_eq!(status_code(status), STATUS_OK);
    assert_eq!(read_u32(&mut device, DMA_XFERRED_OFFSET), len);
    assert_eq!(read_u32(&mut device, DMA_SEQ_OFFSET), 2);
    assert_eq!(guest.bytes(0x30000, len as usize), pattern);
    wait_until(|| vector_count(&recorder, 1) == 2);
}

#[test]
fn dma_error_status_codes() {
    let recorder = Arc::new(Recorder::default());
    let guest = MockGuest::new(1024 * 1024);
    guest.fill(0x1000, |index| index as u8);
    let Some(mut device) = dma_device(&recorder, &guest, 0x5_0000) else {
        return;
    };

    program_whitelist(
        &mut device,
        0,
        0x1000,
        0x2000,
        WL_VALID | WL_HOST_READ | WL_HOST_WRITE,
    );
    program_whitelist(&mut device, 1, 0x8000, 0x10000, WL_VALID | WL_HOST_READ);
    program_whitelist(
        &mut device,
        2,
        0x40000,
        0x1000,
        WL_VALID | WL_HOST_READ | WL_HOST_WRITE,
    );
    program_whitelist(
        &mut device,
        3,
        0x41000,
        0x1000,
        WL_VALID | WL_HOST_READ | WL_HOST_WRITE,
    );

    let safe_inner = DMA_INNER_BASE + 0x1_0000;
    let cases = [
        // Zero length.
        (0x1000, safe_inner, 0, DMA_OP_COPY_H2D, STATUS_EINVAL),
        // Unknown op.
        (0x1000, safe_inner, 16, 2, STATUS_EOPNOTSUPP),
        // Unregistered host range.
        (0x30000, safe_inner, 16, DMA_OP_COPY_H2D, STATUS_ENOREG),
        // Registered for reads only; D2H needs HOST_WRITE.
        (0x8000, safe_inner, 16, DMA_OP_COPY_D2H, STATUS_ENOREG),
        // Host range crosses two whitelist slots.
        (0x40800, safe_inner, 0x1000, DMA_OP_COPY_H2D, STATUS_ENOREG),
        // Host range exceeds guest memory.
        (0x1000, safe_inner, 0x50000, DMA_OP_COPY_H2D, STATUS_ERANGE),
        // Inner range starts below the DMA-safe base.
        (
            0x1000,
            DMA_INNER_BASE - 0x1000,
            16,
            DMA_OP_COPY_H2D,
            STATUS_ERANGE,
        ),
        // Inner range crosses the DMA-safe end.
        (
            0x1000,
            DMA_INNER_BASE + u64::from(DMA_INNER_SIZE) - 8,
            16,
            DMA_OP_COPY_H2D,
            STATUS_ERANGE,
        ),
        // Legacy metadata page.
        (0x1000, DMA_INNER_BASE, 16, DMA_OP_COPY_H2D, STATUS_ERANGE),
        // Inner job queue block.
        (
            0x1000,
            JOB_QUEUE_BASE,
            0x1000,
            DMA_OP_COPY_H2D,
            STATUS_ERANGE,
        ),
        (
            0x1000,
            JOB_QUEUE_BASE - 8,
            16,
            DMA_OP_COPY_H2D,
            STATUS_ERANGE,
        ),
        // Host address overflow.
        (u64::MAX, safe_inner, 16, DMA_OP_COPY_H2D, STATUS_ERANGE),
    ];

    for (index, (host, inner, len, op, code)) in cases.iter().enumerate() {
        submit_dma(&mut device, *host, *inner, *len, *op, false);
        let status = wait_dma(&mut device);
        assert_eq!(status & DMA_STATUS_ERROR, DMA_STATUS_ERROR, "case {index}");
        assert_eq!(status_code(status), *code, "case {index}");
        assert_eq!(read_u32(&mut device, DMA_XFERRED_OFFSET), 0);
        assert_eq!(read_u32(&mut device, DMA_SEQ_OFFSET), index as u32 + 1);
    }
    assert_eq!(vector_count(&recorder, 1), 0);
    assert_eq!(pba(&mut device) & 0b10, 0);
}

#[test]
fn dma_without_guest_memory_returns_enodev() {
    let recorder = Arc::new(Recorder::default());
    let mut device = test_device((1, 0, 4), recorder).unwrap();

    program_whitelist(
        &mut device,
        0,
        0,
        0x1000,
        WL_VALID | WL_HOST_READ | WL_HOST_WRITE,
    );
    submit_dma(&mut device, 0, DMA_INNER_BASE, 16, DMA_OP_COPY_H2D, false);
    let status = wait_dma(&mut device);
    assert_eq!(status & DMA_STATUS_ERROR, DMA_STATUS_ERROR);
    assert_eq!(status_code(status), STATUS_ENODEV);
    assert_eq!(read_u32(&mut device, DMA_SEQ_OFFSET), 1);
}

#[test]
fn masked_vector_one_sets_pba_and_fires_once_on_unmask() {
    let recorder = Arc::new(Recorder::default());
    let guest = MockGuest::new(1024 * 1024);
    guest.fill(0, |index| index as u8);
    let Some(mut device) = dma_device(&recorder, &guest, guest.len() as u64) else {
        return;
    };

    program_whitelist(
        &mut device,
        0,
        0,
        0x1000,
        WL_VALID | WL_HOST_READ | WL_HOST_WRITE,
    );
    program_msix(&mut device, 1, 0xFEE0_1000, 0x43, true);
    enable_msix(&mut device);

    submit_dma(
        &mut device,
        0,
        DMA_INNER_BASE + 0x1000,
        0x1000,
        DMA_OP_COPY_H2D,
        true,
    );
    let status = wait_dma(&mut device);
    assert_eq!(status & DMA_STATUS_DONE, DMA_STATUS_DONE);
    wait_until(|| pba(&mut device) & 0b10 != 0);
    assert_eq!(vector_count(&recorder, 1), 0);

    // Clear the entry mask in the MSI-X table: the pending bit fires once.
    write_mmio(
        &mut device,
        MSIX_TABLE_OFFSET + 16 + 12,
        &0u32.to_le_bytes(),
    );
    wait_until(|| vector_count(&recorder, 1) == 1);
    assert_eq!(pba(&mut device) & 0b10, 0);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(vector_count(&recorder, 1), 1);
    let sent = recorder.sent.lock().unwrap();
    let desc = sent.iter().find(|desc| desc.vector == 1).unwrap();
    assert_eq!(desc.addr, 0xFEE0_1000);
    assert_eq!(desc.data, 0x43);
}

struct BlockingGuest {
    entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    released: (Mutex<bool>, std::sync::Condvar),
}

impl GuestMem for BlockingGuest {
    fn read_guest(&self, _addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        if let Some(tx) = self.entered.lock().unwrap().take() {
            let _ = tx.send(());
        }
        let (lock, cv) = &self.released;
        let mut released = lock.lock().unwrap();
        while !*released {
            released = cv.wait(released).unwrap();
        }
        Ok(vec![0u8; len])
    }

    fn write_guest(&self, _addr: u64, _data: &[u8]) -> RhetResult<()> {
        Ok(())
    }
}

#[test]
fn flr_cancels_in_flight_dma_without_completion_or_msi() {
    let recorder = Arc::new(Recorder::default());
    let guest = Arc::new(BlockingGuest {
        entered: Mutex::new(None),
        released: (Mutex::new(false), std::sync::Condvar::new()),
    });
    let (tx, rx) = std::sync::mpsc::channel();
    *guest.entered.lock().unwrap() = Some(tx);
    let guest_mem: Arc<dyn GuestMem> = guest.clone();
    let mut device = RiscvSocDevice::new_with_options(
        (1, 0, 1),
        recorder.clone(),
        RiscvSocOptions {
            guest_mem: Some(guest_mem),
            guest_size: 0x10000,
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .expect("device");
    program_whitelist(
        &mut device,
        0,
        0x1000,
        0x1000,
        WL_VALID | WL_HOST_READ | WL_HOST_WRITE,
    );
    program_msix(&mut device, 1, 0xFEE0_1000, 0x43, false);
    enable_msix(&mut device);

    let inner = DMA_INNER_BASE + 0x1000;
    submit_dma(&mut device, 0x1000, inner, 0x1000, DMA_OP_COPY_H2D, true);
    rx.recv_timeout(Duration::from_secs(5))
        .expect("worker entered guest copy");

    // FLR while the worker is mid-copy: bump generation and reset DMA state.
    device.config_write(0x58, 2, 0x8000);
    assert_eq!(read_u32(&mut device, DMA_STATUS_OFFSET), 0);
    assert_eq!(read_u32(&mut device, DMA_SEQ_OFFSET), 0);
    {
        let (lock, cv) = &guest.released;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }

    // A fresh job succeeds and is the only completion/vector observed.
    submit_dma(&mut device, 0x1000, inner, 0x1000, DMA_OP_COPY_H2D, true);
    let status = wait_dma(&mut device);
    assert_eq!(status & DMA_STATUS_DONE, DMA_STATUS_DONE);
    assert_eq!(read_u32(&mut device, DMA_SEQ_OFFSET), 1);
    assert_eq!(read_u32(&mut device, DMA_XFERRED_OFFSET), 0x1000);
    wait_until(|| vector_count(&recorder, 1) == 1);
    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(vector_count(&recorder, 1), 1);
}

#[test]
fn dpu_memory_rejects_u128_access() {
    use rhetsim_kit::mem::{MemAccessSize, MemTarget};
    let mem = DpuMemory::local("u128-test", 0, 0x1000);
    assert!(matches!(
        MemTarget::read(&mem, 0, MemAccessSize::U128),
        Err(RhetError::InvalidAccessSize(16))
    ));
    assert!(matches!(
        MemTarget::write(&mem, 0, MemAccessSize::U128, 0),
        Err(RhetError::InvalidAccessSize(16))
    ));
}
