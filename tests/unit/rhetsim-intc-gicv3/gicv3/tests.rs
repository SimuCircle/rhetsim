use rhetsim_core::irq::{IrqController, IrqSink};
use rhetsim_core::mem::MemTarget;
use rhetsim_intc_gicv3::gicv3::*;
use rhetsim_kit::mem::MemAccessSize;

#[test]
fn spi_raise_and_acknowledge() {
    let gic = Gicv3::new("gic0", 1, 64, 0x0800_0000);
    // Enable Group 1 NS delivery and configure SPI 32 as Group 1.
    gic.gicd.write().unwrap().set_control(0x2);
    gic.gicd.write().unwrap().set_spi_group(32, true);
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
    // EOI while the level source is still asserted re-pends the SPI.
    gic.eoi(0, 32);
    assert_eq!(gic.pending_irq(0), Some(32));
    // Deasserting the line withdraws the pending level interrupt.
    gic.lower(32).unwrap();
    assert_eq!(gic.pending_irq(0), None);
}

#[test]
fn sgi_pending_and_ack() {
    let gic = Gicv3::new("gic0", 2, 32, 0x0800_0000);
    gic.gicd.write().unwrap().set_control(0x2);
    gic.giccs.write().unwrap()[0].set_group1_enabled(true);
    gic.giccs.write().unwrap()[0].set_pmr(0xFF);
    // Enable SGI 5 as Group 1 on CPU 0
    gic.gicrs[0].set_group(0xFFFF_FFFF);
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
    gic.gicd.write().unwrap().set_control(0x2);
    gic.giccs.write().unwrap()[0].set_group1_enabled(true);
    gic.giccs.write().unwrap()[0].set_pmr(0xFF);
    // SPI 32 prio 0x80, SPI 33 prio 0x20
    for intid in [32, 33] {
        gic.gicd.write().unwrap().set_spi_group(intid, true);
        gic.gicd.read().unwrap().set_spi_enable(intid, true);
        gic.gicd.read().unwrap().set_spi_target(intid, 0);
    }
    gic.gicd.read().unwrap().set_spi_priority(32, 0x80);
    gic.gicd.read().unwrap().set_spi_priority(33, 0x20);
    gic.pulse(32).unwrap();
    gic.pulse(33).unwrap();
    // SPI 33 has lower priority value → higher priority
    assert_eq!(gic.acknowledge(0), 33);
    gic.eoi(0, 33);
    assert_eq!(gic.acknowledge(0), 32);
    gic.eoi(0, 32);
}

#[test]
fn pmr_masks_low_priority() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    gic.gicd.write().unwrap().set_control(0x2);
    gic.gicd.write().unwrap().set_spi_group(32, true);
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
    use rhetsim_kit::unit::{Unit, UnitExt};

    let mut gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    let timer = gic
        .capability_owned::<rhetsim_kit::unit::TimerSourceCapability>()
        .expect("timer source");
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
    gic.write(0x6000 + 32 * 8, MemAccessSize::U64, 1u64 << 32)
        .unwrap();
    assert_eq!(gic.gicd.read().unwrap().spi_target(32), 1);
    assert_eq!(
        gic.read(0x6000 + 32 * 8, MemAccessSize::U64).unwrap(),
        1u64 << 32
    );
}

#[test]
fn sgi_send_private_irq_targets_affinity_and_broadcast() {
    let gic = Gicv3::new("gic0", 3, 32, 0x0800_0000);
    gic.gicd.write().unwrap().set_control(0x2);
    for cpu in 0..3 {
        gic.giccs.write().unwrap()[cpu].set_group1_enabled(true);
        gic.giccs.write().unwrap()[cpu].set_pmr(0xFF);
        gic.gicrs[cpu].set_group(0xFFFF_FFFF);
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

#[test]
fn iro_uter_affinity_is_in_high_word_and_routes_spi() {
    let gic = Gicv3::new("gic0", 2, 64, 0x0800_0000);
    // Group 1 NS + ARE_NS; readback must preserve non-enable CTLR bits.
    gic.write(0x0000, MemAccessSize::U32, 0x12).unwrap();
    assert_eq!(gic.read(0x0000, MemAccessSize::U32).unwrap(), 0x12);
    gic.write(0x0104, MemAccessSize::U32, 1).unwrap(); // enable SPI 32
    gic.write(0x0084, MemAccessSize::U32, 1).unwrap(); // SPI 32 -> Group 1
    assert!(gic.gicd.read().unwrap().is_spi_group1(32));
    assert_eq!(
        gic.read(0x0084, MemAccessSize::U32).unwrap(),
        1,
        "GICD_IGROUPR1 bit 0 selects Group 1 for SPI 32"
    );
    gic.write(0x0420, MemAccessSize::U8, 0x40).unwrap(); // priority
    for cpu in 0..2 {
        gic.giccs.write().unwrap()[cpu].set_group1_enabled(true);
        gic.giccs.write().unwrap()[cpu].set_pmr(0xFF);
    }

    let router = 0x6000 + 32 * 8;
    // Affinity is bits[63:32]: route SPI 32 to CPU 1.
    gic.write(router, MemAccessSize::U64, 1u64 << 32).unwrap();
    assert_eq!(gic.gicd.read().unwrap().spi_target(32), 1);
    assert_eq!(gic.read(router, MemAccessSize::U64).unwrap(), 1u64 << 32);
    // 32-bit accesses address the low (IRM) and high (affinity) halves.
    gic.write(router + 4, MemAccessSize::U32, 1).unwrap();
    assert_eq!(gic.gicd.read().unwrap().spi_target(32), 1);
    assert_eq!(gic.read(router + 4, MemAccessSize::U32).unwrap(), 1);

    gic.raise(32).unwrap();
    assert_eq!(gic.pending_irq(0), None);
    assert_eq!(gic.pending_irq(1), Some(32));
    assert_eq!(gic.acknowledge(0), 1023);
    assert_eq!(gic.acknowledge(1), 32);
    gic.lower(32).unwrap();
    gic.eoi(1, 32);
    assert_eq!(gic.pending_irq(1), None);
}

#[test]
fn gicd_ctlr_preserves_are_and_masks_reserved_bits() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    gic.write(0x0000, MemAccessSize::U32, 0x56).unwrap();
    assert_eq!(gic.read(0x0000, MemAccessSize::U32).unwrap(), 0x56);
    assert!(gic.gicd.read().unwrap().is_enabled());

    // Bit 3 is reserved; all writable control bits round-trip.
    gic.write(0x0000, MemAccessSize::U32, 0xFF).unwrap();
    assert_eq!(gic.read(0x0000, MemAccessSize::U32).unwrap(), 0xF7);

    // ARE alone does not enable any interrupt group.
    gic.write(0x0000, MemAccessSize::U32, 0x10).unwrap();
    assert_eq!(gic.read(0x0000, MemAccessSize::U32).unwrap(), 0x10);
    assert!(!gic.gicd.read().unwrap().is_enabled());
}

#[test]
fn cross_redistributor_and_distributor_priority_orders_globally() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    gic.gicd.write().unwrap().set_control(0x2);
    gic.gicd.write().unwrap().set_spi_group(32, true);
    gic.giccs.write().unwrap()[0].set_group1_enabled(true);
    gic.giccs.write().unwrap()[0].set_pmr(0xFF);
    gic.gicrs[0].set_group(0xFFFF_FFFF);
    gic.gicrs[0].set_enable(0, true);
    gic.gicrs[0].set_priority(0, 0x80);
    gic.gicd.read().unwrap().set_spi_enable(32, true);
    gic.gicd.read().unwrap().set_spi_priority(32, 0x20);
    gic.gicd.read().unwrap().set_spi_target(32, 0);

    // SPI 32 (0x20) outranks SGI 0 (0x80) even though GICR is checked too.
    gic.send_sgi(0, 0);
    gic.pulse(32).unwrap();
    assert_eq!(gic.acknowledge(0), 32);
    gic.eoi(0, 32);
    assert_eq!(gic.acknowledge(0), 0);
    gic.eoi(0, 0);

    // Reverse priorities: the redistributor SGI now wins.
    gic.gicrs[0].set_priority(0, 0x20);
    gic.gicd.read().unwrap().set_spi_priority(32, 0x80);
    gic.send_sgi(0, 0);
    gic.pulse(32).unwrap();
    assert_eq!(gic.acknowledge(0), 0);
    gic.eoi(0, 0);
    assert_eq!(gic.acknowledge(0), 32);
    gic.eoi(0, 32);
}

#[test]
fn level_spi_repends_after_eoi_and_withdraws_before_eoi() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    gic.configure_spi(32, 0x40, 0);
    gic.giccs.write().unwrap()[0].set_group1_enabled(true);
    gic.giccs.write().unwrap()[0].set_pmr(0xFF);

    gic.raise(32).unwrap();
    assert_eq!(gic.acknowledge(0), 32);
    gic.eoi(0, 32);
    assert_eq!(
        gic.pending_irq(0),
        Some(32),
        "level still asserted re-pends"
    );
    gic.lower(32).unwrap();
    assert_eq!(gic.pending_irq(0), None);
    assert_eq!(gic.acknowledge(0), 1023);

    // Deasserting the line while active prevents the EOI re-pend.
    gic.raise(32).unwrap();
    assert_eq!(gic.acknowledge(0), 32);
    gic.lower(32).unwrap();
    gic.eoi(0, 32);
    assert_eq!(gic.pending_irq(0), None);
    assert_eq!(gic.acknowledge(0), 1023);
}

#[test]
fn edge_pulse_on_gic_latches_pending_and_self_clears() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    gic.configure_spi(32, 0x40, 0);
    gic.giccs.write().unwrap()[0].set_group1_enabled(true);
    gic.giccs.write().unwrap()[0].set_pmr(0xFF);

    gic.pulse(32).unwrap();
    assert_eq!(gic.pending_irq(0), Some(32));
    assert_eq!(gic.acknowledge(0), 32);
    gic.eoi(0, 32);
    assert_eq!(gic.pending_irq(0), None);
    // A later pulse is deliverable again.
    gic.pulse(32).unwrap();
    assert_eq!(gic.pending_irq(0), Some(32));
}

#[test]
fn gicv3_validates_configuration_without_assertions() {
    assert!(Gicv3::try_new("gic0", 0, 64, 0x0800_0000).is_err());
    assert!(Gicv3::try_new("gic0", 257, 64, 0x0800_0000).is_err());
    assert!(Gicv3::try_new("gic0", 1, 989, 0x0800_0000).is_err());
    assert!(Gicv3::try_new("gic0", 1, 64, u64::MAX - 8).is_err());
    assert!(Gicv3::try_new("gic0", 1, 64, 0x0800_0000).is_ok());

    // Compatibility constructor clamps instead of asserting.
    let gic = Gicv3::new("gic0", 0, 989, 0);
    assert_eq!(gic.pending_irq(0), None);
}

#[test]
fn group_gating_blocks_mismatched_groups_for_spi_and_sgi() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    gic.giccs.write().unwrap()[0].set_group1_enabled(true);
    gic.giccs.write().unwrap()[0].set_pmr(0xFF);
    gic.gicd.read().unwrap().set_spi_enable(32, true);
    gic.gicd.read().unwrap().set_spi_priority(32, 0x40);
    gic.gicd.read().unwrap().set_spi_target(32, 0);
    gic.raise(32).unwrap();

    // GICD_CTLR disables all groups -> no delivery.
    assert_eq!(gic.pending_irq(0), None);
    assert_eq!(gic.acknowledge(0), 1023);

    // Group 1 enabled but SPI 32 is still Group 0 (IGROUPR reset).
    gic.gicd.write().unwrap().set_control(0x2);
    assert_eq!(gic.pending_irq(0), None);
    assert_eq!(gic.acknowledge(0), 1023);

    // Program SPI 32 into Group 1: now deliverable.
    gic.write(0x0084, MemAccessSize::U32, 1).unwrap();
    assert!(gic.gicd.read().unwrap().is_spi_group1(32));
    assert_eq!(gic.pending_irq(0), Some(32));
    assert_eq!(gic.acknowledge(0), 32);
    gic.eoi(0, 32);

    // Moving it back to Group 0 hides it while only Group 1 is enabled...
    gic.write(0x0084, MemAccessSize::U32, 0).unwrap();
    assert_eq!(gic.pending_irq(0), None);
    // ...and EnableGrp0 makes the Group 0 interrupt deliverable.
    gic.gicd.write().unwrap().set_control(0x1);
    assert_eq!(gic.pending_irq(0), Some(32));
    gic.acknowledge(0);
    gic.eoi(0, 32);
    gic.lower(32).unwrap();

    // SGI/PPI path also respects GICD_CTLR and GICR_IGROUPR0.
    gic.gicd.write().unwrap().set_control(0x2);
    gic.gicrs[0].set_enable(5, true);
    gic.gicrs[0].set_priority(5, 0x20);
    gic.send_sgi(0, 5);
    assert_eq!(
        gic.pending_irq(0),
        None,
        "group 0 while only group 1 enabled"
    );
    gic.gicrs[0].set_group(1 << 5);
    assert_eq!(gic.pending_irq(0), Some(5));
    gic.gicd.write().unwrap().set_control(0x2);
    assert_eq!(gic.pending_irq(0), Some(5));
    gic.gicd.write().unwrap().set_control(0);
    assert_eq!(gic.pending_irq(0), None, "SGI suppressed by GICD_CTLR=0");
    assert_eq!(gic.acknowledge(0), 1023);
    gic.gicd.write().unwrap().set_control(0x2);
    assert_eq!(gic.acknowledge(0), 5);
    gic.eoi(0, 5);
}

#[test]
fn gicd_typer_id_bits_match_configured_spi_count() {
    let gic = Gicv3::new("gic0", 1, 64, 0x0800_0000);
    let typer = gic.read(0x0004, MemAccessSize::U32).unwrap();
    assert_eq!((typer >> 19) & 0x1F, 6, "96 INTIDs need 7 ID bits");

    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    let typer = gic.read(0x0004, MemAccessSize::U32).unwrap();
    assert_eq!((typer >> 19) & 0x1F, 5, "64 INTIDs need 6 ID bits");

    let gic = Gicv3::new("gic0", 1, 988, 0x0800_0000);
    let typer = gic.read(0x0004, MemAccessSize::U32).unwrap();
    assert_eq!(typer & 0x1F, 31, "1020 INTIDs -> 32 ITLine words");
    assert_eq!((typer >> 19) & 0x1F, 9, "1020 INTIDs need 10 ID bits");
}

#[test]
fn u128_priority_access_is_rejected_without_panicking() {
    let gic = Gicv3::new("gic0", 1, 32, 0x0800_0000);
    assert!(matches!(
        gic.read(0x0400, MemAccessSize::U128),
        Err(rhetsim_core::error::RhetError::InvalidAccessSize(16))
    ));
    assert!(matches!(
        gic.write(0x0400, MemAccessSize::U128, 0),
        Err(rhetsim_core::error::RhetError::InvalidAccessSize(16))
    ));
    let sgi_base = GICD_SIZE + 0x10000;
    assert!(gic.read(sgi_base + 0x0400, MemAccessSize::U128).is_err());
    assert!(gic
        .write(sgi_base + 0x0400, MemAccessSize::U128, 0)
        .is_err());
}

#[test]
fn concurrent_acknowledge_claims_broadcast_spi_once() {
    use std::sync::Arc;
    let gic = Arc::new(Gicv3::new("gic0", 2, 32, 0x0800_0000));
    gic.gicd.write().unwrap().set_control(0x2);
    gic.gicd.write().unwrap().set_spi_group(32, true);
    gic.gicd.read().unwrap().set_spi_enable(32, true);
    gic.gicd.read().unwrap().set_spi_priority(32, 0x40);
    gic.gicd.read().unwrap().set_spi_route(32, 0, true); // broadcast (IRM)
    for cpu in 0..2 {
        gic.giccs.write().unwrap()[cpu].set_group1_enabled(true);
        gic.giccs.write().unwrap()[cpu].set_pmr(0xFF);
    }
    gic.pulse(32).unwrap();

    let mut handles = Vec::new();
    for cpu in 0..2 {
        let gic = Arc::clone(&gic);
        handles.push(std::thread::spawn(move || gic.acknowledge(cpu)));
    }
    let results: Vec<u32> = handles
        .into_iter()
        .map(|handle| handle.join().expect("ack thread"))
        .collect();
    let mut sorted = results.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, vec![32, 1023], "results: {results:?}");
}

#[test]
fn eoi_requires_active_owner_and_supports_eoimode_dir() {
    let gic = Gicv3::new("gic0", 2, 32, 0x0800_0000);
    gic.gicd.write().unwrap().set_control(0x2);
    gic.gicd.write().unwrap().set_spi_group(32, true);
    gic.gicd.read().unwrap().set_spi_enable(32, true);
    gic.gicd.read().unwrap().set_spi_priority(32, 0x40);
    gic.gicd.read().unwrap().set_spi_target(32, 0);
    for cpu in 0..2 {
        gic.giccs.write().unwrap()[cpu].set_group1_enabled(true);
        gic.giccs.write().unwrap()[cpu].set_pmr(0xFF);
    }
    gic.raise(32).unwrap();
    assert_eq!(gic.acknowledge(0), 32);
    assert!(gic.gicd.read().unwrap().is_spi_active(32));

    // A different hart cannot EOI another hart's active SPI.
    gic.eoi(1, 32);
    assert!(gic.gicd.read().unwrap().is_spi_active(32));
    assert_eq!(gic.pending_irq(0), None);

    // The owner's EOI deactivates and re-pends the still-asserted level.
    gic.eoi(0, 32);
    assert!(!gic.gicd.read().unwrap().is_spi_active(32));
    assert_eq!(gic.pending_irq(0), Some(32));
    // A second EOI for an inactive interrupt is ignored.
    gic.eoi(0, 32);
    assert!(!gic.gicd.read().unwrap().is_spi_active(32));

    // EOImode=1: EOIR1 only drops priority, ICC_DIR_EL1 deactivates.
    gic.lower(32).unwrap();
    gic.raise(32).unwrap();
    assert_eq!(gic.acknowledge(0), 32);
    gic.write_icc_reg(0, 0xC664, 2);
    assert_eq!(gic.read_icc_reg(0, 0xC664), 2);
    gic.raise(32).unwrap();
    gic.write_icc_reg(0, 0xC661, 32); // EOIR1
    assert!(gic.gicd.read().unwrap().is_spi_active(32));
    gic.write_icc_reg(0, 0xC659, 32); // DIR
    assert!(!gic.gicd.read().unwrap().is_spi_active(32));
    assert_eq!(gic.pending_irq(0), Some(32));

    // Invalid INTIDs and inactive SGIs are ignored safely.
    gic.eoi(0, 2000);
    gic.eoi(0, 3);
}

#[test]
fn gicv3_typed_config_rejects_typos_and_bad_ranges() {
    let class = rhetsim_intc_gicv3::gicv3_class().expect("GICv3 class");
    assert!(class
        .validate_config_value(&serde_json::json!({
            "num_cpus": 2,
            "num_irqs": 64,
            "base": 0x0800_0000u64
        }))
        .is_ok());
    assert!(class.validate_config_value(&serde_json::json!({})).is_ok());
    assert!(class
        .validate_config_value(&serde_json::json!({"num_cpu": 2}))
        .is_err());
    assert!(class
        .validate_config_value(&serde_json::json!({"num_cpus": "two"}))
        .is_err());
    assert!(class
        .validate_config_value(&serde_json::json!({"num_cpus": 0}))
        .is_err());
    assert!(class
        .validate_config_value(&serde_json::json!({"num_irqs": 989}))
        .is_err());
}
