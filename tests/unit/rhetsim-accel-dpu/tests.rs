#![allow(dead_code)]
use rhetsim_accel_dpu::regs::*;
use rhetsim_accel_dpu::*;
use rhetsim_kit::boot::{AssetKind, BootContext, BootDesc, LoadedBootAsset};
use rhetsim_kit::function_reset::FunctionResetSink;
use rhetsim_kit::iommu::IommuPerms;
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::rhetsim_core::irq::MsiSender;
use rhetsim_pci::PciFunction;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
// Link anchors for the dev-dependency crates' linkme registrations.
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::rhetsim_core::irq::MsiDesc;
use rhetsim_kit::time::{ClockDomain, Timeline};
use rhetsim_pci::PciHost;
use rhetsim_virtio as _;
use rhetsim_virtio_net as _;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Recorder {
    sent: Mutex<Vec<MsiDesc>>,
}

impl MsiSender for Recorder {
    fn send_msi(&self, desc: &MsiDesc) -> OmniResult<()> {
        self.sent.lock().unwrap().push(*desc);
        Ok(())
    }
}

fn read_u64(device: &mut RiscvSocDevice, offset: u64) -> u64 {
    let mut bytes = [0u8; 8];
    assert!(device.mmio_read(offset, &mut bytes));
    u64::from_le_bytes(bytes)
}

fn read_u32(device: &mut RiscvSocDevice, offset: u64) -> u32 {
    let mut bytes = [0u8; 4];
    assert!(device.mmio_read(offset, &mut bytes));
    u32::from_le_bytes(bytes)
}

fn platform_firmware() -> Option<Arc<Vec<u8>>> {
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

fn skip_without_firmware(test: &str) -> bool {
    if platform_firmware().is_some() {
        return false;
    }
    eprintln!("SKIP {test}: set RHETSIM_RISCV_SOC_FIRMWARE to the platform firmware");
    true
}

fn test_firmware() -> Option<Arc<Vec<u8>>> {
    Some(Arc::new(vec![0x6f, 0x00, 0x00, 0x00]))
}

fn test_device(bdf: (u8, u8, u8), msi: Arc<dyn MsiSender>) -> OmniResult<RiscvSocDevice> {
    RiscvSocDevice::new_with_options(
        bdf,
        msi,
        RiscvSocOptions {
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
}

#[test]
fn inner_time_bridge_is_monotonic() {
    let recorder = Arc::new(Recorder::default());
    let mut device = test_device((1, 0, 9), recorder).expect("device");
    let timeline = Timeline::handle(0);
    device.attach_timeline(Some(Arc::clone(&timeline)));

    let mut previous = 0;
    for step in 1..=3 {
        device
            .local_mtime
            .fetch_add(10_000 * step, Ordering::Relaxed);
        let inner = device.sample_time_bridge("test").expect("time sample");
        assert!(inner > previous, "inner time must advance");
        previous = inner;
    }

    let timeline = timeline.lock().expect("timeline");
    assert_eq!(timeline.len(), 3);
    assert!(timeline.domain_monotonic(ClockDomain::Inner));
    assert!(timeline.is_monotonic());
    assert!(timeline.events().iter().all(|event| event.observed));
}

#[test]
fn irq_remap_overrides_the_guest_table_and_flr_invalidates_it() {
    let recorder = Arc::new(Recorder::default());
    let mut device = test_device((1, 0, 9), recorder.clone()).expect("device");
    program_msix(&mut device, 0, 0xFEE0_0000, 0xAA, false);
    enable_msix(&mut device);

    let remapped = MsiDesc {
        addr: 0xFEED_0000,
        data: 0xBB,
        vector: 0,
    };
    device
        .program_irq_remap(0, remapped)
        .expect("program remap");
    let entry = device.irq_remap(0).expect("lookup");
    assert_eq!(
        (entry.addr, entry.data, entry.vector),
        (remapped.addr, remapped.data, remapped.vector)
    );
    assert!(device
        .program_irq_remap(MSIX_VECTORS as u32, remapped)
        .is_err());

    device.raise_msi_vector(0).expect("raise remapped");
    {
        let sent = recorder.sent.lock().expect("sent");
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].addr, sent[0].data, sent[0].vector),
            (remapped.addr, remapped.data, remapped.vector)
        );
    }

    device.reset_function().expect("FLR");
    assert!(device.irq_remap(0).is_err());
    device.raise_msi_vector(0).expect("raise fallback");
    let sent = recorder.sent.lock().expect("sent");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].addr, 0xFEE0_0000);
    assert_eq!(sent[1].data, 0xAA);
}

struct CountingSink {
    resets: std::sync::atomic::AtomicU32,
}

impl FunctionResetSink for CountingSink {
    fn reset_function(&self) -> OmniResult<()> {
        self.resets.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn guest_pf_flr_resets_the_function_and_signals_the_sink() {
    let recorder = Arc::new(Recorder::default());
    let sink = Arc::new(CountingSink {
        resets: std::sync::atomic::AtomicU32::new(0),
    });
    let mut device = RiscvSocDevice::new_with_options(
        (1, 0, 9),
        recorder,
        RiscvSocOptions {
            flr_sink: Some(Arc::clone(&sink) as Arc<dyn FunctionResetSink>),
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .expect("device");
    assert_ne!(device.config_read(0x54, 4) & (1 << 28), 0, "FLR cap");
    device
        .program_irq_remap(
            0,
            MsiDesc {
                addr: 0xFEED_0000,
                data: 0xBB,
                vector: 0,
            },
        )
        .expect("program remap");
    assert!(device.irq_remap(0).is_ok());

    device.config_write(0x58, 2, 0x8000);
    assert_eq!(device.config_read(0x58, 2) & 0x8000, 0, "self-clearing");
    assert_eq!(device.config_read(0x04, 2), 0, "command register resets");
    assert!(device.irq_remap(0).is_err(), "remap invalidated by FLR");
    assert_eq!(sink.resets.load(Ordering::SeqCst), 1);

    device.config_write(0x58, 2, 0x8000);
    assert_eq!(sink.resets.load(Ordering::SeqCst), 2, "latch re-arms");
}

#[test]
fn sriov_vfs_flr_and_mailbox_round_trip() {
    let recorder = Arc::new(Recorder::default());
    let mut device = test_device((1, 0, 2), recorder).expect("device");

    // The PF advertises SR-IOV with one VF by default.
    assert_eq!(device.config_read(0x100, 4) & 0xffff, 0x0010);
    assert_eq!(device.config_read(0x10c, 2), 1); // InitialVFs
    assert_eq!(device.config_read(0x10e, 2), 1); // TotalVFs
    device.config_write(0x110, 2, 1); // NumVFs
    device.config_write(0x108, 2, 1); // VF Enable
    assert_eq!(device.sriov_vf_bdf(0), Some((1, 0, 4)));

    // VF config space: VF device ID and a writable command register.
    assert_eq!(
        device.sriov_vf_config_read(0, 0x02, 2),
        u32::from(VF_DEVICE_ID)
    );
    device.sriov_vf_config_write(0, 0x04, 2, 2);
    assert_eq!(device.sriov_vf_config_read(0, 0x04, 2), 2);

    // A VF FLR invalidates the VF's remap but not the PF's.
    let pf_irq = MsiDesc {
        addr: 0x1,
        data: 0x2,
        vector: 0,
    };
    let vf_irq = MsiDesc {
        addr: 0x3,
        data: 0x4,
        vector: 0,
    };
    device.program_irq_remap(0, pf_irq).expect("pf remap");
    device.program_vf_irq(0, 0, vf_irq).expect("vf remap");
    device.sriov_vf_config_write(0, 0x58, 2, 0x8000);
    assert!(device.vf_irq(0, 0).is_err());
    assert!(device.irq_remap(0).is_ok());
    assert_eq!(device.sriov_vf_config_read(0, 0x04, 2), 0);

    // PF/VF mailbox: PING echoes, QUERY reports the VF count, bad VF errors.
    let ping = (0x4242u32 << MBOX_PAYLOAD_SHIFT) | (0 << MBOX_VF_SHIFT) | MBOX_OP_PING;
    write_mmio(&mut device, MBOX_CMD_OFFSET, &ping.to_le_bytes());
    assert_eq!(read_u32(&mut device, MBOX_STATUS_OFFSET), MBOX_STATUS_ACK);
    assert_eq!(read_u32(&mut device, MBOX_RX_OFFSET), 0x4242);

    write_mmio(&mut device, MBOX_CMD_OFFSET, &MBOX_OP_QUERY.to_le_bytes());
    assert_eq!(read_u32(&mut device, MBOX_STATUS_OFFSET), MBOX_STATUS_ACK);
    assert_eq!(read_u32(&mut device, MBOX_RX_OFFSET), 1 | (1 << 8));

    let bad = (1u32 << MBOX_VF_SHIFT) | MBOX_OP_PING;
    write_mmio(&mut device, MBOX_CMD_OFFSET, &bad.to_le_bytes());
    assert_eq!(read_u32(&mut device, MBOX_STATUS_OFFSET), MBOX_STATUS_ERROR);

    // RESET clears the VF command register.
    device.sriov_vf_config_write(0, 0x04, 2, 2);
    write_mmio(&mut device, MBOX_CMD_OFFSET, &MBOX_OP_RESET.to_le_bytes());
    assert_eq!(read_u32(&mut device, MBOX_STATUS_OFFSET), MBOX_STATUS_ACK);
    assert_eq!(device.sriov_vf_config_read(0, 0x04, 2), 0);
}

#[test]
fn virtio_net_vfs_expose_virtio_config_and_route_mmio() {
    let mut host = PciHost::new();
    let bdf = host.next_bdf().expect("root port");
    let recorder = Arc::new(Recorder::default());
    let guest = MockGuest::new(0x10000);
    let guest_mem: Arc<dyn GuestMem> = guest.clone();
    let mut device = RiscvSocDevice::new_with_options(
        bdf,
        recorder,
        RiscvSocOptions {
            guest_mem: Some(guest_mem),
            guest_size: 0x10000,
            sriov_vfs: 1,
            vf_net: Some(VfNetConfig::null()),
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .expect("device");
    device.config_write(0x110, 2, 1); // NumVFs
    device.config_write(0x108, 2, 1); // VF Enable
    assert_eq!(device.sriov_vf_bdf(0), Some((bdf.0, 0, 2)));

    // The VF delegates to its virtio-net configuration: 1af4:1041,
    // subsystem device 0x41 (type 1), MSI-X and PCIe capabilities.
    assert_eq!(device.sriov_vf_config_read(0, 0x00, 4), 0x1041_1af4);
    assert_eq!(device.sriov_vf_config_read(0, 0x2c, 4), 0x0041_1af4);
    assert_eq!(device.sriov_vf_config_read(0, 0x34, 1), 0x40);
    assert_eq!(device.sriov_vf_config_read(0, 0x40, 1), 0x11); // MSI-X
    assert_eq!(device.sriov_vf_config_read(0, 0xa0, 1), 0x10); // PCIe

    // Program the VF BAR aperture as the guest resource allocator does.
    let base = 0xE200_0000u32;
    device.config_write(0x124, 4, base);
    assert_eq!(
        device.sriov_vf_bar0(0),
        Some((u64::from(base), u64::from(VF_BAR0_SIZE)))
    );

    // Virtio common config through the VF aperture.
    let mut queues = [0u8; 2];
    assert!(device.sriov_vf_mmio_read(0, 0x12, &mut queues));
    assert_eq!(u16::from_le_bytes(queues), 2);
    assert!(device.sriov_vf_mmio_write(0, 0x14, &[1]));
    let mut status = [0u8; 1];
    assert!(device.sriov_vf_mmio_read(0, 0x14, &mut status));
    assert_eq!(status[0], 1);

    // FLR at the VF's PCIe Device Control (0xa8) resets device state and
    // self-clears the bit.
    device.sriov_vf_config_write(0, 0xa8, 2, 0x8000);
    assert_eq!(device.sriov_vf_config_read(0, 0xa8, 2) & 0x8000, 0);
    assert!(device.sriov_vf_mmio_read(0, 0x14, &mut status));
    assert_eq!(status[0], 0);

    // The host bridge routes the VF aperture to the virtio model.
    host.add_device(Box::new(device)).expect("add device");
    let mut value = [0u8; 2];
    assert!(host.mmio_read(u64::from(base) + 0x12, &mut value));
    assert_eq!(u16::from_le_bytes(value), 2);
    assert!(host.mmio_write(u64::from(base) + 0x14, &[2]));
    assert!(host.mmio_read(u64::from(base) + 0x14, &mut status));
    assert_eq!(status[0], 2);
}

#[test]
fn per_vf_domains_isolate_dma() {
    let recorder = Arc::new(Recorder::default());
    let guest = MockGuest::new(0x10000);
    let guest_mem: Arc<dyn GuestMem> = guest.clone();
    let mut device = RiscvSocDevice::new_with_options(
        (1, 0, 2),
        recorder,
        RiscvSocOptions {
            guest_mem: Some(guest_mem),
            guest_size: 0x10000,
            sriov_vfs: 2,
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .expect("device");
    device.config_write(0x110, 2, 2); // NumVFs
    device.config_write(0x108, 2, 1); // VF Enable
    device
        .program_vf_mapping(0, 0x1000, 0x2000, 0x8000, IommuPerms::rw())
        .expect("vf0 map");
    device
        .program_vf_mapping(1, 0x2000, 0x3000, 0x9000, IommuPerms::rw())
        .expect("vf1 map");

    guest.fill(0, |index| (index * 7 + 3) as u8);
    let inner0 = DMA_INNER_BASE + 0x10_0000;
    let inner1 = DMA_INNER_BASE + 0x20_0000;
    device
        .submit_vf_dma(0, 0x1000, inner0, 16, DMA_OP_COPY_H2D)
        .expect("vf0 dma");
    device
        .submit_vf_dma(1, 0x2000, inner1, 16, DMA_OP_COPY_H2D)
        .expect("vf1 dma");
    let mut buf = [0u8; 16];
    device
        .inner_mem
        .read_bulk(inner0 - INNER_DRAM_BASE, &mut buf)
        .expect("read vf0 inner");
    assert_eq!(&buf[..], &guest.bytes(0x8000, 16)[..]);
    device
        .inner_mem
        .read_bulk(inner1 - INNER_DRAM_BASE, &mut buf)
        .expect("read vf1 inner");
    assert_eq!(&buf[..], &guest.bytes(0x9000, 16)[..]);

    // VF0 cannot use VF1's IOVA; the checker records the violation.
    assert!(device
        .submit_vf_dma(0, 0x2000, inner0, 16, DMA_OP_COPY_H2D)
        .is_err());
    let violations = device.vf_iommu_violations();
    assert!(
        violations
            .iter()
            .any(|violation| violation.rule == "iommu_unmapped" && violation.initiator == 0x104),
        "expected a VF0 IOMMU violation, got {violations:?}"
    );

    // VF0 FLR clears its private domain; VF1 keeps working.
    device.sriov_vf_config_write(0, 0x58, 2, 0x8000);
    assert!(device
        .submit_vf_dma(0, 0x1000, inner0, 16, DMA_OP_COPY_H2D)
        .is_err());
    device
        .submit_vf_dma(1, 0x2000, inner1, 16, DMA_OP_COPY_H2D)
        .expect("vf1 survives vf0 flr");
    let violations = device.vf_iommu_violations();
    assert!(
        violations
            .iter()
            .filter(|violation| violation.initiator == 0x104)
            .count()
            >= 2,
        "expected VF0 violations before and after FLR, got {violations:?}"
    );
}

#[test]
fn vf_irq_remap_targets_the_right_vf_and_flr_is_per_vf() {
    let recorder = Arc::new(Recorder::default());
    let mut device = RiscvSocDevice::new_with_options(
        (1, 0, 2),
        recorder.clone(),
        RiscvSocOptions {
            sriov_vfs: 2,
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .expect("device");
    device.config_write(0x110, 2, 2);
    device.config_write(0x108, 2, 1);
    let desc0 = MsiDesc {
        addr: 0x1000,
        data: 0xA0,
        vector: 0,
    };
    let desc1 = MsiDesc {
        addr: 0x2000,
        data: 0xB0,
        vector: 0,
    };
    device.program_vf_irq(0, 0, desc0).expect("vf0 irq");
    device.program_vf_irq(1, 0, desc1).expect("vf1 irq");
    device.raise_vf_msi(0, 0).expect("raise vf0");
    device.raise_vf_msi(1, 0).expect("raise vf1");
    {
        let sent = recorder.sent.lock().expect("sent");
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].data, 0xA0);
        assert_eq!(sent[1].data, 0xB0);
    }

    device.sriov_vf_config_write(0, 0x58, 2, 0x8000);
    assert!(device.vf_irq(0, 0).is_err());
    assert!(device.vf_irq(1, 0).is_ok());
    device.raise_vf_msi(1, 0).expect("raise vf1 after flr");
    assert_eq!(
        recorder.sent.lock().expect("sent").last().unwrap().data,
        0xB0
    );
}

fn wait_until<F: FnMut() -> bool>(mut ready: F) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if ready() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("inner SoC did not make progress");
}

struct MockGuest {
    mem: Mutex<Vec<u8>>,
}

impl MockGuest {
    fn new(size: usize) -> Arc<Self> {
        Arc::new(Self {
            mem: Mutex::new(vec![0u8; size]),
        })
    }

    fn len(&self) -> usize {
        self.mem.lock().unwrap().len()
    }

    fn fill<F: Fn(usize) -> u8>(&self, offset: usize, pattern: F) {
        let mut mem = self.mem.lock().unwrap();
        for (index, byte) in mem[offset..].iter_mut().enumerate() {
            *byte = pattern(index);
        }
    }

    fn bytes(&self, offset: usize, len: usize) -> Vec<u8> {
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

fn dma_device(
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

fn write_mmio(device: &mut RiscvSocDevice, offset: u64, data: &[u8]) {
    assert!(
        device.mmio_write(offset, data),
        "MMIO write at {offset:#x} rejected"
    );
}

fn program_whitelist(device: &mut RiscvSocDevice, slot: usize, base: u64, len: u64, flags: u32) {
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

fn program_msix(device: &mut RiscvSocDevice, vector: usize, addr: u64, data: u32, masked: bool) {
    let base = MSIX_TABLE_OFFSET + vector as u64 * 16;
    let mut entry = [0u8; 16];
    entry[0..8].copy_from_slice(&addr.to_le_bytes());
    entry[8..12].copy_from_slice(&data.to_le_bytes());
    if masked {
        entry[12] = 1;
    }
    write_mmio(device, base, &entry);
}

fn enable_msix(device: &mut RiscvSocDevice) {
    device.config_write(0x42, 2, 0x8000);
}

fn submit_dma(device: &mut RiscvSocDevice, host: u64, inner: u64, len: u32, op: u32, irq_en: bool) {
    write_mmio(device, DMA_HOST_ADDR_OFFSET, &host.to_le_bytes());
    write_mmio(device, DMA_INNER_ADDR_OFFSET, &inner.to_le_bytes());
    write_mmio(device, DMA_LEN_OFFSET, &len.to_le_bytes());
    write_mmio(device, DMA_OP_OFFSET, &op.to_le_bytes());
    let ctrl = DMA_CTRL_START | if irq_en { DMA_CTRL_IRQ_EN } else { 0 };
    write_mmio(device, DMA_CTRL_OFFSET, &ctrl.to_le_bytes());
    assert_eq!(read_u32(device, DMA_CTRL_OFFSET) & DMA_CTRL_START, 0);
}

fn wait_dma(device: &mut RiscvSocDevice) -> u32 {
    wait_until(|| {
        let status = read_u32(device, DMA_STATUS_OFFSET);
        status & (DMA_STATUS_DONE | DMA_STATUS_ERROR) != 0 && status & DMA_STATUS_BUSY == 0
    });
    read_u32(device, DMA_STATUS_OFFSET)
}

fn vector_count(recorder: &Arc<Recorder>, vector: u32) -> usize {
    recorder
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|desc| desc.vector == vector)
        .count()
}

fn pba(device: &mut RiscvSocDevice) -> u64 {
    read_u64(device, MSIX_PBA_OFFSET)
}

fn wait_for_done(device: &mut RiscvSocDevice) {
    wait_until(|| read_u64(device, WINDOW_OFFSET) == DONE_MAGIC);
}

fn queue_offset(queue: usize, field: u64) -> u64 {
    WINDOW_OFFSET + JOB_QUEUE_OFFSET + queue as u64 * JOB_QUEUE_STRIDE + field
}

#[allow(clippy::too_many_arguments)]
fn write_queue_job(
    device: &mut RiscvSocDevice,
    queue: usize,
    slot: u32,
    op: u32,
    src: u64,
    dst: u64,
    len: u64,
    cookie: u64,
) {
    let base = queue_offset(
        queue,
        JOB_QUEUE_DESC_OFFSET + u64::from(slot & 15) * JOB_DESC_BYTES,
    );
    let words = [src, dst, len, cookie, u64::from(op), 0, 0, 0];
    for (index, word) in words.iter().enumerate() {
        write_mmio(device, base + index as u64 * 8, &word.to_le_bytes());
    }
}

fn publish_queue(device: &mut RiscvSocDevice, queue: usize, tail: u32) {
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

fn read_completion(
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

fn wait_queue_completion(device: &mut RiscvSocDevice, queue: usize, target: u32) {
    wait_until(|| read_u32(device, queue_offset(queue, JOB_QUEUE_CMP_TAIL_OFFSET)) >= target);
}

#[allow(clippy::chunks_exact_to_as_chunks)]
fn sum_words(data: &[u8]) -> u64 {
    data.chunks_exact(8).fold(0u64, |sum, word| {
        sum.wrapping_add(u64::from_le_bytes(word.try_into().unwrap()))
    })
}

fn submit_inner(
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
    write_queue_job(device, queue, tail, op, src, dst, len, cookie);
    publish_queue(device, queue, tail + 1);
    wait_queue_completion(device, queue, cmp + 1);
    read_completion(device, queue, cmp)
}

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

#[test]
fn endpoint_virtio_sram_and_multifunction_header() {
    let recorder = Arc::new(Recorder::default());
    let mut device = test_device((1, 0, 11), recorder).unwrap();
    let sram = device.virtio_sram();
    assert_eq!(sram.base(), VIRTIO_SRAM_BASE);
    assert_eq!(sram.size(), VIRTIO_SRAM_SIZE as u64);
    sram.write_bulk(0x1000, b"virtio").unwrap();
    let mut data = [0u8; 6];
    sram.read_bulk(0x1000, &mut data).unwrap();
    assert_eq!(&data, b"virtio");

    assert_eq!(device.config_read(0x0e, 1) & 0x80, 0);
    device.set_multifunction();
    assert_eq!(device.config_read(0x0e, 1) & 0x80, 0x80);
}

fn inner_os_asset(kind: &str, addr: u64, data: Vec<u8>) -> LoadedBootAsset {
    LoadedBootAsset {
        kind: AssetKind::new(kind),
        path: PathBuf::from(format!("<test:{kind}>")),
        addr,
        data,
        digest: [0u8; 32],
    }
}

fn inner_os_asset_mut<'a>(ctx: &'a mut BootContext, kind: &str) -> &'a mut LoadedBootAsset {
    ctx.assets
        .iter_mut()
        .find(|asset| asset.kind.name() == kind)
        .expect("inner OS asset")
}

fn tiny_inner_os_boot_context() -> BootContext {
    BootContext {
        desc: BootDesc::default(),
        assets: vec![
            inner_os_asset(AssetKind::FIRMWARE, INNER_OS_FW_ADDR, vec![0u8; 4]),
            inner_os_asset(AssetKind::KERNEL, INNER_OS_KERNEL_ADDR, vec![0u8; 4]),
            inner_os_asset(AssetKind::DTB, INNER_OS_DTB_ADDR, vec![0u8; 4]),
            inner_os_asset(AssetKind::INITRD, INNER_OS_INITRD_ADDR, vec![0u8; 4]),
        ],
    }
}

#[test]
fn inner_os_uses_64m_and_limits_dma_to_the_shared_window() {
    let recorder = Arc::new(Recorder::default());
    let mut device = RiscvSocDevice::new_with_options(
        (1, 0, 7),
        recorder,
        RiscvSocOptions {
            inner_os: Some(Arc::new(tiny_inner_os_boot_context())),
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .unwrap();

    assert_eq!(
        device.inner_mem.size(),
        INNER_OS_DRAM_SIZE as u64,
        "inner OS mode must use 64 MiB of DRAM"
    );
    assert_eq!(
        read_u32(&mut device, DMA_INNER_SIZE_OFFSET),
        INNER_OS_DMA_INNER_SIZE
    );
    assert_eq!(
        read_u64(&mut device, DMA_CAPS_OFFSET) >> 32,
        u64::from(INNER_OS_DMA_INNER_SIZE)
    );
    assert_eq!(read_u64(&mut device, DMA_INNER_BASE_OFFSET), DMA_INNER_BASE);
}

#[test]
fn inner_os_places_preloaded_assets_at_their_boot_context_addresses() {
    let recorder = Arc::new(Recorder::default());
    let mut ctx = tiny_inner_os_boot_context();
    let shifted_kernel = INNER_OS_KERNEL_ADDR + 0x1000;
    inner_os_asset_mut(&mut ctx, AssetKind::FIRMWARE).data = b"fw".to_vec();
    let kernel = inner_os_asset_mut(&mut ctx, AssetKind::KERNEL);
    kernel.addr = shifted_kernel;
    kernel.data = b"kernel".to_vec();
    inner_os_asset_mut(&mut ctx, AssetKind::DTB).data = b"dtb".to_vec();
    inner_os_asset_mut(&mut ctx, AssetKind::INITRD).data = b"initrd".to_vec();
    let device = RiscvSocDevice::new_with_options(
        (1, 0, 10),
        recorder,
        RiscvSocOptions {
            inner_os: Some(Arc::new(ctx)),
            ..RiscvSocOptions::default()
        },
    )
    .unwrap();

    let cases: [(u64, &[u8]); 4] = [
        (INNER_OS_FW_ADDR, b"fw"),
        (shifted_kernel, b"kernel"),
        (INNER_OS_DTB_ADDR, b"dtb"),
        (INNER_OS_INITRD_ADDR, b"initrd"),
    ];
    for (addr, expected) in cases {
        let mut actual = vec![0u8; expected.len()];
        device
            .inner_mem
            .read_bytes(addr - INNER_DRAM_BASE, &mut actual)
            .unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn inner_os_rejects_images_that_overlap_or_do_not_fit() {
    let recorder: Arc<dyn MsiSender> = Arc::new(Recorder::default());
    let mut overlapping = tiny_inner_os_boot_context();
    inner_os_asset_mut(&mut overlapping, AssetKind::FIRMWARE).data =
        vec![0u8; (INNER_OS_KERNEL_ADDR - INNER_OS_FW_ADDR + 4) as usize];
    let error = RiscvSocDevice::new_with_options(
        (1, 0, 8),
        Arc::clone(&recorder),
        RiscvSocOptions {
            inner_os: Some(Arc::new(overlapping)),
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .err()
    .expect("overlapping images must be rejected");
    assert!(format!("{error}").contains("overlap"));

    let mut empty = tiny_inner_os_boot_context();
    inner_os_asset_mut(&mut empty, AssetKind::KERNEL)
        .data
        .clear();
    let error = RiscvSocDevice::new_with_options(
        (1, 0, 9),
        recorder,
        RiscvSocOptions {
            inner_os: Some(Arc::new(empty)),
            firmware: test_firmware(),
            ..RiscvSocOptions::default()
        },
    )
    .err()
    .expect("empty images must be rejected");
    assert!(format!("{error}").contains("empty"));
}

#[test]
fn inner_os_requires_all_preloaded_boot_assets() {
    let recorder: Arc<dyn MsiSender> = Arc::new(Recorder::default());
    let mut missing = tiny_inner_os_boot_context();
    missing
        .assets
        .retain(|asset| asset.kind.name() != AssetKind::KERNEL);
    let error = RiscvSocDevice::new_with_options(
        (1, 0, 11),
        recorder,
        RiscvSocOptions {
            inner_os: Some(Arc::new(missing)),
            ..RiscvSocOptions::default()
        },
    )
    .err()
    .expect("missing boot assets must be rejected");
    assert!(format!("{error}").contains("kernel"));
}
