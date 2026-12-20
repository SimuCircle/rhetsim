//! Shared DPU endpoint fixtures and DMA/MSI-X helpers.

use super::*;

#[derive(Default)]
pub(crate) struct Recorder {
    pub(crate) sent: Mutex<Vec<MsiDesc>>,
}

impl MsiSender for Recorder {
    fn send_msi(&self, desc: &MsiDesc) -> OmniResult<()> {
        self.sent.lock().unwrap().push(*desc);
        Ok(())
    }
}

pub(crate) fn read_u64(device: &mut RiscvSocDevice, offset: u64) -> u64 {
    let mut bytes = [0u8; 8];
    assert!(device.mmio_read(offset, &mut bytes));
    u64::from_le_bytes(bytes)
}

pub(crate) fn read_u32(device: &mut RiscvSocDevice, offset: u64) -> u32 {
    let mut bytes = [0u8; 4];
    assert!(device.mmio_read(offset, &mut bytes));
    u32::from_le_bytes(bytes)
}

pub(crate) fn platform_firmware() -> Option<Arc<Vec<u8>>> {
    let path = std::env::var_os("RHETSIM_RISCV_SOC_FIRMWARE")?;
    match std::fs::read(&path) {
        Ok(data) => Some(Arc::new(data)),
        Err(error) => {
            eprintln!(
                "SKIP: cannot read RHETSIM_RISCV_SOC_FIRMWARE {}: {error}",
                path.to_string_lossy()
            );
            None
        }
    }
}

pub(crate) fn skip_without_firmware(test: &str) -> bool {
    if platform_firmware().is_some() {
        return false;
    }
    eprintln!("SKIP {test}: set RHETSIM_RISCV_SOC_FIRMWARE to the platform firmware");
    true
}

pub(crate) fn test_firmware() -> Option<Arc<Vec<u8>>> {
    Some(Arc::new(vec![0x6f, 0x00, 0x00, 0x00]))
}

pub(crate) fn test_device(
    bdf: (u8, u8, u8),
    msi: Arc<dyn MsiSender>,
) -> OmniResult<RiscvSocDevice> {
    RiscvSocDevice::new_with_options(
        bdf,
        msi,
        RiscvSocOptions {
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
}

pub(crate) fn wait_until<F: FnMut() -> bool>(mut ready: F) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if ready() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("inner SoC did not make progress");
}

pub(crate) struct MockGuest {
    pub(crate) mem: Mutex<Vec<u8>>,
}

impl MockGuest {
    pub(crate) fn new(size: usize) -> Arc<Self> {
        Arc::new(Self {
            mem: Mutex::new(vec![0u8; size]),
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.mem.lock().unwrap().len()
    }

    pub(crate) fn fill<F: Fn(usize) -> u8>(&self, offset: usize, pattern: F) {
        let mut mem = self.mem.lock().unwrap();
        for (index, byte) in mem[offset..].iter_mut().enumerate() {
            *byte = pattern(index);
        }
    }

    pub(crate) fn bytes(&self, offset: usize, len: usize) -> Vec<u8> {
        self.mem.lock().unwrap()[offset..offset + len].to_vec()
    }
}

impl GuestMem for MockGuest {
    fn read_guest(&self, addr: u64, len: usize) -> OmniResult<Vec<u8>> {
        let start = usize::try_from(addr)
            .map_err(|_| OmniError::Internal("guest address overflow".into()))?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| OmniError::Internal("guest range overflow".into()))?;
        let mem = self.mem.lock().unwrap();
        if end > mem.len() {
            return Err(OmniError::Internal("guest read out of bounds".into()));
        }
        Ok(mem[start..end].to_vec())
    }

    fn write_guest(&self, addr: u64, data: &[u8]) -> OmniResult<()> {
        let start = usize::try_from(addr)
            .map_err(|_| OmniError::Internal("guest address overflow".into()))?;
        let end = start
            .checked_add(data.len())
            .ok_or_else(|| OmniError::Internal("guest range overflow".into()))?;
        let mut mem = self.mem.lock().unwrap();
        if end > mem.len() {
            return Err(OmniError::Internal("guest write out of bounds".into()));
        }
        mem[start..end].copy_from_slice(data);
        Ok(())
    }
}

pub(crate) fn dma_device(
    recorder: &Arc<Recorder>,
    guest: &Arc<MockGuest>,
    guest_size: u64,
) -> Option<RiscvSocDevice> {
    let guest_mem: Arc<dyn GuestMem> = guest.clone();
    Some(
        RiscvSocDevice::new_with_options(
            (1, 0, 1),
            recorder.clone(),
            RiscvSocOptions {
                guest_mem: Some(guest_mem),
                guest_size,
                firmware: Some(Arc::new(vec![0x6f, 0x00, 0x00, 0x00])),
                ..RiscvSocOptions::default()
            },
        )
        .unwrap(),
    )
}

pub(crate) fn write_mmio(device: &mut RiscvSocDevice, offset: u64, data: &[u8]) {
    assert!(
        device.mmio_write(offset, data),
        "MMIO write at {offset:#x} rejected"
    );
}

pub(crate) fn program_whitelist(
    device: &mut RiscvSocDevice,
    slot: usize,
    base: u64,
    len: u64,
    flags: u32,
) {
    let mut entry = [0u8; WHITELIST_ENTRY_BYTES as usize];
    entry[0..8].copy_from_slice(&base.to_le_bytes());
    entry[8..16].copy_from_slice(&len.to_le_bytes());
    entry[16..20].copy_from_slice(&flags.to_le_bytes());
    write_mmio(
        device,
        WHITELIST_OFFSET + slot as u64 * WHITELIST_ENTRY_BYTES,
        &entry,
    );
}

pub(crate) fn program_msix(
    device: &mut RiscvSocDevice,
    vector: usize,
    addr: u64,
    data: u32,
    masked: bool,
) {
    let base = MSIX_TABLE_OFFSET + vector as u64 * 16;
    let mut entry = [0u8; 16];
    entry[0..8].copy_from_slice(&addr.to_le_bytes());
    entry[8..12].copy_from_slice(&data.to_le_bytes());
    if masked {
        entry[12] = 1;
    }
    write_mmio(device, base, &entry);
}

pub(crate) fn enable_msix(device: &mut RiscvSocDevice) {
    device.config_write(0x42, 2, 0x8000);
}

pub(crate) fn submit_dma(
    device: &mut RiscvSocDevice,
    host: u64,
    inner: u64,
    len: u32,
    op: u32,
    irq_en: bool,
) {
    write_mmio(device, DMA_HOST_ADDR_OFFSET, &host.to_le_bytes());
    write_mmio(device, DMA_INNER_ADDR_OFFSET, &inner.to_le_bytes());
    write_mmio(device, DMA_LEN_OFFSET, &len.to_le_bytes());
    write_mmio(device, DMA_OP_OFFSET, &op.to_le_bytes());
    let ctrl = DMA_CTRL_START | if irq_en { DMA_CTRL_IRQ_EN } else { 0 };
    write_mmio(device, DMA_CTRL_OFFSET, &ctrl.to_le_bytes());
    assert_eq!(read_u32(device, DMA_CTRL_OFFSET) & DMA_CTRL_START, 0);
}

pub(crate) fn wait_dma(device: &mut RiscvSocDevice) -> u32 {
    wait_until(|| {
        let status = read_u32(device, DMA_STATUS_OFFSET);
        status & (DMA_STATUS_DONE | DMA_STATUS_ERROR) != 0 && status & DMA_STATUS_BUSY == 0
    });
    read_u32(device, DMA_STATUS_OFFSET)
}

pub(crate) fn vector_count(recorder: &Arc<Recorder>, vector: u32) -> usize {
    recorder
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|desc| desc.vector == vector)
        .count()
}

pub(crate) fn pba(device: &mut RiscvSocDevice) -> u64 {
    read_u64(device, MSIX_PBA_OFFSET)
}

pub(crate) fn wait_for_done(device: &mut RiscvSocDevice) {
    wait_until(|| read_u64(device, WINDOW_OFFSET) == DONE_MAGIC);
}

pub(crate) fn queue_offset(queue: usize, field: u64) -> u64 {
    WINDOW_OFFSET + JOB_QUEUE_OFFSET + queue as u64 * JOB_QUEUE_STRIDE + field
}

pub(crate) struct QueueJob {
    slot: u32,
    op: u32,
    src: u64,
    dst: u64,
    len: u64,
    cookie: u64,
}

pub(crate) fn write_queue_job(device: &mut RiscvSocDevice, queue: usize, job: QueueJob) {
    let QueueJob {
        slot,
        op,
        src,
        dst,
        len,
        cookie,
    } = job;
    let base = queue_offset(
        queue,
        JOB_QUEUE_DESC_OFFSET + u64::from(slot & 15) * JOB_DESC_BYTES,
    );
    let words = [src, dst, len, cookie, u64::from(op), 0, 0, 0];
    for (index, word) in words.iter().enumerate() {
        write_mmio(device, base + index as u64 * 8, &word.to_le_bytes());
    }
}

pub(crate) fn publish_queue(device: &mut RiscvSocDevice, queue: usize, tail: u32) {
    write_mmio(
        device,
        queue_offset(queue, JOB_QUEUE_TAIL_OFFSET),
        &tail.to_le_bytes(),
    );
    write_mmio(
        device,
        JOB_DOORBELL_OFFSET + queue as u64 * 4,
        &1u32.to_le_bytes(),
    );
}

pub(crate) fn read_completion(
    device: &mut RiscvSocDevice,
    queue: usize,
    slot: u32,
) -> (u64, u64, u64, u32, u32) {
    let mut raw = [0u8; 32];
    assert!(device.mmio_read(
        queue_offset(
            queue,
            JOB_QUEUE_CMP_OFFSET + u64::from(slot & 15) * JOB_CMP_BYTES,
        ),
        &mut raw,
    ));
    let cookie = u64::from_le_bytes(raw[0..8].try_into().unwrap());
    let result = u64::from_le_bytes(raw[8..16].try_into().unwrap());
    let status = u64::from_le_bytes(raw[16..24].try_into().unwrap());
    let packed = u64::from_le_bytes(raw[24..32].try_into().unwrap());
    (cookie, result, status, packed as u32, (packed >> 32) as u32)
}

pub(crate) fn wait_queue_completion(device: &mut RiscvSocDevice, queue: usize, target: u32) {
    wait_until(|| read_u32(device, queue_offset(queue, JOB_QUEUE_CMP_TAIL_OFFSET)) >= target);
}

#[allow(clippy::chunks_exact_to_as_chunks)]
pub(crate) fn sum_words(data: &[u8]) -> u64 {
    data.chunks_exact(8).fold(0u64, |sum, word| {
        sum.wrapping_add(u64::from_le_bytes(word.try_into().unwrap()))
    })
}

pub(crate) fn submit_inner(
    device: &mut RiscvSocDevice,
    queue: usize,
    op: u32,
    src: u64,
    dst: u64,
    len: u64,
    cookie: u64,
) -> (u64, u64, u64, u32, u32) {
    let tail = read_u32(device, queue_offset(queue, JOB_QUEUE_TAIL_OFFSET));
    let cmp = read_u32(device, queue_offset(queue, JOB_QUEUE_CMP_TAIL_OFFSET));
    write_queue_job(
        device,
        queue,
        QueueJob {
            slot: tail,
            op,
            src,
            dst,
            len,
            cookie,
        },
    );
    publish_queue(device, queue, tail + 1);
    wait_queue_completion(device, queue, cmp + 1);
    read_completion(device, queue, cmp)
}
