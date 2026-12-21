//! SR-IOV VF mailbox, virtio-net, IOMMU DMA and IRQ remap tests.

use super::*;
use crate::helpers::*;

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

    // FLR at the VF's PCIe Device Control (0xa8) resets device state,
    // clears PCI command/MSE, and self-clears the bit.
    device.sriov_vf_config_write(0, 0x04, 2, 0x2);
    assert_eq!(device.sriov_vf_config_read(0, 0x04, 2), 2);
    device.sriov_vf_config_write(0, 0xa8, 2, 0x8000);
    assert_eq!(device.sriov_vf_config_read(0, 0xa8, 2) & 0x8000, 0);
    assert_eq!(device.sriov_vf_config_read(0, 0x04, 2), 0);
    assert!(device.sriov_vf_mmio_read(0, 0x14, &mut status));
    assert_eq!(status[0], 0);

    // The host bridge routes the VF aperture to the virtio model only after
    // the VF enables memory decoding in the VF command register.
    device.sriov_vf_config_write(0, 0x04, 2, 0x2);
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
