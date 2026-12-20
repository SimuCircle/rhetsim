use rhetsim_core::irq::{IrqController, IrqSink};
use rhetsim_core::mem::MemTarget;
use rhetsim_intc_gicv3::gicv3::*;
use rhetsim_kit::mem::MemAccessSize;

#[test]
fn spi_raise_and_acknowledge() {
    let gic = Gicv3::new("gic0", 1, 64, 0x0800_0000);
    // Enable distributor
    gic.gicd.write().unwrap().set_enabled(true);
    // Enable SPI 32, priority 0x40, routed to CPU 0
    gic.gicd.read().unwrap().set_spi_enable(32, true);
    gic.gicd.read().unwrap().set_spi_priority(32, 0x40);
    gic.gicd.read().unwrap().set_spi_target(32, 0);
    // Enable CPU interface, PMR = 0xFF
    gic.giccs.write().unwrap()[0].set_group1_enabled(true);
    gic.giccs.write().unwrap()[0].set_pmr(0xFF);
    // Raise SPI 32
    gic.raise(32).unwrap();
    // Should be pending
    assert_eq!(gic.pending_irq(0), Some(32));
    // Acknowledge
    assert_eq!(gic.acknowledge(0), 32);
    // Now active, not pending
    assert_eq!(gic.pending_irq(0), None);
    // EOI
    gic.eoi(0, 32);
    // Should be fully cleared
    assert_eq!(gic.pending_irq(0), None);
}

#[test]
fn sgi_pending_and_ack() {
    let gic = Gicv3::new("gic0", 2, 32, 0x0800_0000);
    gic.giccs.write().unwrap()[0].set_group1_enabled(true);
    gic.giccs.write().unwrap()[0].set_pmr(0xFF);
    // Enable SGI 5 on CPU 0
    gic.gicrs[0].set_enable(5, true);
    gic.gicrs[0].set_priority(5, 0x20);
    // Send SGI
    gic.send_sgi(0, 5);
    assert_eq!(gic.pending_irq(0), Some(5));
    assert_eq!(gic.acknowledge(0), 5);
    assert_eq!(gic.pending_irq(0), None);
    gic.eoi(0, 5);
}

#[test]
fn priority_ordering() {
    let gic = Gicv3::new("gic0", 1, 64, 0x0800_0000);
    gic.gicd.write().unwrap().set_enabled(true);
    gic.giccs.write().unwrap()[0].set_group1_enabled(true);
    gic.giccs.write().unwrap()[0].set_pmr(0xFF);
    // SPI 32 prio 0x80, SPI 33 prio 0x20
    for intid in [32, 33] {
        gic.gicd.read().unwrap().set_spi_enable(intid, true);
        gic.gicd.read().unwrap().set_spi_target(intid, 0);
    }
    gic.gicd.read().unwrap().set_spi_priority(32, 0x80);
    gic.gicd.read().unwrap().set_spi_priority(33, 0x20);
    gic.raise(32).unwrap();
    gic.raise(33).unwrap();
    // SPI 33 has lower priority value → higher priority
    assert_eq!(gic.acknowledge(0), 33);
    gic.eoi(0, 33);
    assert_eq!(gic.acknowledge(0), 32);
    gic.eoi(0, 32);
}

#[test]
fn pmr_masks_low_priority() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    gic.gicd.write().unwrap().set_enabled(true);
    gic.giccs.write().unwrap()[0].set_group1_enabled(true);
    gic.giccs.write().unwrap()[0].set_pmr(0x40);
    gic.gicd.read().unwrap().set_spi_enable(32, true);
    gic.gicd.read().unwrap().set_spi_priority(32, 0x80);
    gic.gicd.read().unwrap().set_spi_target(32, 0);
    gic.raise(32).unwrap();
    // Priority 0x80 >= PMR 0x40 → masked
    assert_eq!(gic.pending_irq(0), None);
    assert_eq!(gic.acknowledge(0), 1023);
    // Lower priority value (higher priority)
    gic.gicd.read().unwrap().set_spi_priority(32, 0x20);
    assert_eq!(gic.pending_irq(0), Some(32));
}

#[test]
fn mem_mapped_gicd_enable() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    // Write GICD_CTLR to enable
    gic.write(0x0000, MemAccessSize::U32, 1).unwrap();
    assert_eq!(gic.read(0x0000, MemAccessSize::U32).unwrap(), 1);
    // Write GICD_ISENABLER1 (SPI 32..63)
    gic.write(0x0104, MemAccessSize::U32, 0x1).unwrap(); // enable SPI 32
    assert!(gic.gicd.read().unwrap().is_spi_enabled(32));
}

#[test]
fn mem_mapped_gicr_sgi() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    // GICR PE0 SGI_base = GICD_SIZE + 0x10000
    let sgi_base = GICD_SIZE + 0x10000;
    // Enable SGI 3 via GICR_ISENABLER0
    gic.write(sgi_base + 0x0100, MemAccessSize::U32, 1 << 3)
        .unwrap();
    assert!(gic.gicrs[0].is_enabled(3));
    // Set priority for SGI 3
    gic.write(sgi_base + 0x0400 + 3, MemAccessSize::U8, 0x30)
        .unwrap();
    assert_eq!(gic.gicrs[0].priority(3), 0x30);
}

#[test]
fn icc_sysreg_read_write() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    // Write ICC_PMR_EL1
    gic.write_icc_reg(0, 0xC230, 0xF0);
    assert_eq!(gic.read_icc_reg(0, 0xC230), 0xF0);
    // Write ICC_IGRPEN1_EL1
    gic.write_icc_reg(0, 0xC667, 1);
    assert_eq!(gic.read_icc_reg(0, 0xC667), 1);
}

#[test]
fn gicv3_exposes_shared_timer_source_and_resets_clock() {
    use rhetsim_kit::unit::Unit;

    let mut gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    let timer = gic.as_timer_source().expect("timer source");
    assert_eq!(timer.time_ticks(), 0);
    assert!(timer.shared_clock().is_some());
    timer.tick(7);
    assert_eq!(timer.time_ticks(), 7);
    timer.tick(3);
    assert_eq!(timer.time_ticks(), 10);
    assert_eq!(
        timer
            .shared_clock()
            .expect("clock")
            .load(std::sync::atomic::Ordering::Acquire),
        10
    );
    gic.reset().expect("reset GIC");
    assert_eq!(timer.time_ticks(), 0);
}

#[test]
fn mem_mapped_gicv3_linux_discovery_and_byte_lanes() {
    let gic = Gicv3::new("gic0", 1, 64, 0x0800_0000);
    // GICD_TYPER: IT_LINES low field plus 7-bit IDbits field.
    let typer = gic.read(0x0004, MemAccessSize::U32).unwrap();
    assert_eq!(typer & 0x1F, 2, "96 INTIDs -> 2 IT_LINES words");
    assert_eq!((typer >> 19) & 0x1F, 6, "7 identifier bits");
    assert_eq!(gic.read(0xFFE8, MemAccessSize::U8).unwrap(), 0x30);

    // GICR RD_base TYPER, WAKER and PIDR2.
    let r0 = GICD_SIZE;
    assert_eq!(
        gic.read(r0 + 0x0008, MemAccessSize::U64).unwrap(),
        1 << 4,
        "single redistributor is last"
    );
    gic.write(r0 + 0x0014, MemAccessSize::U32, 0).unwrap();
    assert_eq!(gic.read(r0 + 0x0014, MemAccessSize::U32).unwrap(), 0);
    assert_eq!(gic.read(r0 + 0xFFE8, MemAccessSize::U8).unwrap(), 0x30);

    // Byte-lane priority writes update every byte in the 32-bit lane.
    let sgi_base = GICD_SIZE + 0x10000;
    gic.write(sgi_base + 0x0400, MemAccessSize::U32, 0xA0B0_C0D0)
        .unwrap();
    assert_eq!(gic.gicrs[0].priority(0), 0xD0);
    assert_eq!(gic.gicrs[0].priority(1), 0xC0);
    assert_eq!(gic.gicrs[0].priority(2), 0xB0);
    assert_eq!(gic.gicrs[0].priority(3), 0xA0);
    assert_eq!(
        gic.read(sgi_base + 0x0400, MemAccessSize::U32).unwrap(),
        0xA0B0_C0D0
    );

    // GICR_IGROUPR0, enable, active and IROUTER routing.
    gic.write(sgi_base + 0x0080, MemAccessSize::U32, 0xFFFF_FFFF)
        .unwrap();
    assert_eq!(
        gic.read(sgi_base + 0x0080, MemAccessSize::U32).unwrap(),
        0xFFFF_FFFF
    );
    gic.write(sgi_base + 0x0100, MemAccessSize::U32, 1 << 5)
        .unwrap();
    assert!(gic.gicrs[0].is_enabled(5));
    gic.write(0x6000 + 32 * 8, MemAccessSize::U64, 1).unwrap();
    assert_eq!(gic.gicd.read().unwrap().spi_target(32), 1);
}

#[test]
fn sgi_send_private_irq_targets_affinity_and_broadcast() {
    let gic = Gicv3::new("gic0", 3, 32, 0x0800_0000);
    for cpu in 0..3 {
        gic.giccs.write().unwrap()[cpu].set_group1_enabled(true);
        gic.giccs.write().unwrap()[cpu].set_pmr(0xFF);
        for intid in 0..16 {
            gic.gicrs[cpu].set_enable(intid, true);
            gic.gicrs[cpu].set_priority(intid, 0x20);
        }
    }

    // Each redistributor advertises its affinity in GICR_TYPER and only the
    // final redistributor sets LAST.
    for cpu in 0..3usize {
        let typer_addr = GICD_SIZE + (cpu as u64) * 0x20000 + 0x0008;
        let expected = ((cpu as u64) << 32) | if cpu == 2 { 1 << 4 } else { 0 };
        assert_eq!(
            gic.read(typer_addr, MemAccessSize::U64).unwrap(),
            expected,
            "GICR_TYPER CPU{cpu}"
        );
    }

    // Directed SGI 7 to affinity 2 reaches only CPU2.
    gic.send_private_irq(0, 2, false, 7);
    assert_eq!(gic.pending_irq(0), None);
    assert_eq!(gic.pending_irq(1), None);
    assert_eq!(gic.pending_irq(2), Some(7));
    assert_eq!(gic.acknowledge(2), 7);
    gic.eoi(2, 7);

    // Unknown affinity and out-of-range SGI IDs are ignored.
    gic.send_private_irq(0, 9, false, 7);
    gic.send_private_irq(0, 1, false, 16);
    for cpu in 0..3 {
        assert_eq!(gic.pending_irq(cpu), None);
    }

    // Broadcast SGI 3 from CPU1 reaches every peer except the source.
    gic.send_private_irq(1, 0, true, 3);
    assert_eq!(gic.pending_irq(0), Some(3));
    assert_eq!(gic.pending_irq(1), None);
    assert_eq!(gic.pending_irq(2), Some(3));
    assert_eq!(gic.acknowledge(0), 3);
    gic.eoi(0, 3);
    assert_eq!(gic.acknowledge(2), 3);
    gic.eoi(2, 3);
    assert_eq!(gic.pending_irq(0), None);
    assert_eq!(gic.pending_irq(2), None);
}
