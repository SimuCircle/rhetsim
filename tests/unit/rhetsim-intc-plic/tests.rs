use rhetsim_core::irq::IrqLineSource;
use rhetsim_core::irq::IrqSink;
use rhetsim_core::mem::MemTarget;
use rhetsim_core::unit::{IrqSinkCapability, Unit, UnitExt};
use rhetsim_intc_plic::*;
use rhetsim_kit::mem::MemAccessSize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
#[test]
fn test_priority_read_write() {
    let plic = Plic::new("plic0", 32, 2, 0x0C00_0000);
    plic.write(4, MemAccessSize::U32, 7).unwrap(); // source 1 priority = 7
    assert_eq!(plic.read(4, MemAccessSize::U32).unwrap(), 7);
}

#[test]
fn test_raise_pending() {
    let plic = Plic::new("plic0", 32, 2, 0x0C00_0000);
    plic.raise(1).unwrap();
    let pending = plic.read(PENDING_BASE, MemAccessSize::U32).unwrap();
    assert_eq!(pending & 0x2, 0x2); // bit 1 set
}

#[test]
fn test_claim_complete() {
    let plic = Plic::new("plic0", 32, 2, 0x0C00_0000);

    // Set priority for source 1
    plic.write(4, MemAccessSize::U32, 5).unwrap();
    // Enable source 1 for context 0
    plic.write(ENABLE_BASE, MemAccessSize::U32, 0x2).unwrap(); // bit 1
                                                               // Set threshold to 0 for context 0
    plic.write(CONTEXT_BASE, MemAccessSize::U32, 0).unwrap();

    // Raise source 1
    plic.raise(1).unwrap();

    // Check pending_irq
    assert_eq!(plic.pending_irq(0), Some(1));

    // Claim
    let claimed = plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap();
    assert_eq!(claimed, 1);

    // After claim, should not be claimable again
    assert_eq!(plic.pending_irq(0), None);

    // Source deasserts while the interrupt is claimed, then complete.
    plic.lower(1).unwrap();
    plic.write(CONTEXT_BASE + 4, MemAccessSize::U32, 1).unwrap();

    // Pending should be cleared
    let pending = plic.read(PENDING_BASE, MemAccessSize::U32).unwrap();
    assert_eq!(pending & 0x2, 0);
}

#[test]
fn test_auto_complete_claim_keeps_a_level_source_claimable() {
    let plic = Plic::new("plic0", 32, 2, 0x0C00_0000);
    plic.set_auto_complete_claims(true);
    plic.write(4, MemAccessSize::U32, 1).unwrap();
    plic.write(ENABLE_BASE, MemAccessSize::U32, 0x2).unwrap();
    plic.raise(1).unwrap();

    // The vendor RT-Smart handler claims in a loop without completing.
    assert_eq!(plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 1);
    assert_eq!(plic.pending_irq(0), Some(1));
    assert_eq!(plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 1);

    // The line lowers only when the device clears it.
    plic.lower(1).unwrap();
    assert_eq!(plic.pending_irq(0), None);
    assert_eq!(plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 0);
}

#[test]
fn test_auto_complete_claim_ignores_smp_owner() {
    let plic = Plic::new("plic0", 32, 4, 0x0C00_0000);
    plic.set_auto_complete_claims(true);
    plic.set_smp_claim(true);
    plic.write(4, MemAccessSize::U32, 1).unwrap();
    plic.write(ENABLE_BASE, MemAccessSize::U32, 0x2).unwrap();
    plic.write(ENABLE_BASE + 2 * ENABLE_STRIDE, MemAccessSize::U32, 0x2)
        .unwrap();
    plic.raise(1).unwrap();

    // K230's shared mailbox group is claimed without completion by both
    // cores; an incomplete claim must not pin the source to one context.
    assert_eq!(plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 1);
    assert_eq!(
        plic.read(CONTEXT_BASE + 2 * CONTEXT_STRIDE + 4, MemAccessSize::U32)
            .unwrap(),
        1
    );
    assert_eq!(plic.pending_irq(0), Some(1));
    assert_eq!(plic.pending_irq(2), Some(1));
}

#[test]
fn test_level_reattach_after_complete() {
    let plic = Plic::new("plic0", 32, 2, 0x0C00_0000);
    plic.write(4, MemAccessSize::U32, 1).unwrap();
    plic.write(ENABLE_BASE, MemAccessSize::U32, 0x2).unwrap();
    plic.raise(1).unwrap();
    // Claim + complete while the source line is still asserted.
    assert_eq!(plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 1);
    plic.write(CONTEXT_BASE + 4, MemAccessSize::U32, 1).unwrap();

    // Level is still high, so the PLIC must present it again.
    assert_eq!(plic.pending_irq(0), Some(1));

    // Deasserting the source clears it.
    plic.lower(1).unwrap();
    assert_eq!(plic.pending_irq(0), None);
}

#[test]
fn test_context_line() {
    let plic = Arc::new(Plic::new("plic0", 32, 2, 0x0C00_0000));
    // Enable source 1 for context 1 only.
    plic.write(4, MemAccessSize::U32, 1).unwrap();
    plic.write(ENABLE_BASE + ENABLE_STRIDE, MemAccessSize::U32, 0x2)
        .unwrap();
    plic.raise(1).unwrap();

    let s_line = PlicContextLine::new(plic.clone(), 1);
    assert!(s_line.is_asserted());

    let m_line = PlicContextLine::new(plic, 0);
    assert!(!m_line.is_asserted());
}

#[test]
fn test_priority_ordering() {
    let plic = Plic::new("plic0", 32, 1, 0x0C00_0000);

    // Source 1 priority 3, source 2 priority 7
    plic.write(4, MemAccessSize::U32, 3).unwrap();
    plic.write(8, MemAccessSize::U32, 7).unwrap();

    // Enable both for context 0
    plic.write(ENABLE_BASE, MemAccessSize::U32, 0x6).unwrap(); // bits 1,2

    // Raise both
    plic.raise(1).unwrap();
    plic.raise(2).unwrap();

    // Should claim source 2 (higher priority)
    assert_eq!(plic.pending_irq(0), Some(2));
}

#[test]
fn test_threshold() {
    let plic = Plic::new("plic0", 32, 1, 0x0C00_0000);

    plic.write(4, MemAccessSize::U32, 3).unwrap(); // source 1 prio 3
    plic.write(ENABLE_BASE, MemAccessSize::U32, 0x2).unwrap();
    plic.raise(1).unwrap();

    // Threshold = 3 → source 1 (prio 3) should NOT fire (must be > threshold)
    plic.write(CONTEXT_BASE, MemAccessSize::U32, 3).unwrap();
    assert_eq!(plic.pending_irq(0), None);

    // Threshold = 2 → should fire
    plic.write(CONTEXT_BASE, MemAccessSize::U32, 2).unwrap();
    assert_eq!(plic.pending_irq(0), Some(1));
}

#[test]
fn test_irq_source_zero_reserved() {
    let plic = Plic::new("plic0", 32, 1, 0x0C00_0000);
    assert!(plic.raise(0).is_err());
}

#[test]
fn test_reset() {
    let mut plic = Plic::new("plic0", 32, 1, 0x0C00_0000);
    plic.write(4, MemAccessSize::U32, 7).unwrap();
    plic.raise(1).unwrap();
    plic.reset().unwrap();
    assert_eq!(plic.read(4, MemAccessSize::U32).unwrap(), 0);
    assert_eq!(plic.pending_irq(0), None);
}

#[test]
fn test_smp_claim_owner() {
    let plic = Plic::new("plic0", 32, 2, 0x0C00_0000);
    plic.set_smp_claim(true);
    plic.write(4, MemAccessSize::U32, 1).unwrap();
    plic.write(ENABLE_BASE, MemAccessSize::U32, 0x2).unwrap();
    plic.write(ENABLE_BASE + ENABLE_STRIDE, MemAccessSize::U32, 0x2)
        .unwrap();
    plic.raise(1).unwrap();

    // Context 0 claims the source; context 1 must not see it until the
    // completing context releases it.
    assert_eq!(plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 1);
    assert_eq!(plic.pending_irq(0), None);
    assert_eq!(plic.pending_irq(1), None);

    plic.write(CONTEXT_BASE + 4, MemAccessSize::U32, 1).unwrap();
    assert_eq!(
        plic.read(CONTEXT_BASE + CONTEXT_STRIDE + 4, MemAccessSize::U32)
            .unwrap(),
        1
    );
}

#[test]
fn test_smp_claim_concurrent() {
    use std::thread;

    let plic = Arc::new(Plic::new("plic0", 32, 2, 0x0C00_0000));
    plic.set_smp_claim(true);
    plic.write(4, MemAccessSize::U32, 1).unwrap();
    plic.write(ENABLE_BASE, MemAccessSize::U32, 0x2).unwrap();
    plic.write(ENABLE_BASE + ENABLE_STRIDE, MemAccessSize::U32, 0x2)
        .unwrap();
    plic.raise(1).unwrap();

    let mut handles = Vec::new();
    for ctx in 0..2usize {
        let plic = Arc::clone(&plic);
        handles.push(thread::spawn(move || {
            plic.read(
                CONTEXT_BASE + ctx as u64 * CONTEXT_STRIDE + 4,
                MemAccessSize::U32,
            )
            .unwrap()
        }));
    }
    let results: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|&&v| v == 1).count(), 1);
}

#[test]
fn test_wake_hook_fires() {
    use std::sync::atomic::AtomicUsize;

    let plic = Plic::new("plic0", 32, 1, 0x0C00_0000);
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    plic.set_wake_hook(Some(Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    })));
    plic.raise(1).unwrap();
    plic.write(4, MemAccessSize::U32, 1).unwrap();
    assert!(count.load(Ordering::Relaxed) >= 2);
    plic.set_wake_hook(None);
}
#[test]
fn sink_handle_shares_pending_state() {
    let plic = Plic::new("plic0", 64, 2, 0x0C00_0000);
    let sink = plic.capability_owned::<IrqSinkCapability>().expect("sink");
    sink.raise(10).unwrap();
    let pending = plic.read(PENDING_BASE, MemAccessSize::U32).unwrap();
    assert_eq!(pending & (1 << 10), 1 << 10);
    sink.lower(10).unwrap();
    let pending = plic.read(PENDING_BASE, MemAccessSize::U32).unwrap();
    assert_eq!(pending & (1 << 10), 0);
}

#[test]
fn highest_source_is_reachable_at_boundary_counts() {
    for num_sources in [32usize, 64, 128, 223, 1023] {
        let plic = Plic::new("plic0", num_sources, 1, 0x0C00_0000);
        let irq = num_sources as u32;
        let word = num_sources / 32;
        let bit = num_sources % 32;

        // Priority and enable are addressable for the highest source.
        plic.write(4 * irq as u64, MemAccessSize::U32, 5).unwrap();
        assert_eq!(plic.read(4 * irq as u64, MemAccessSize::U32).unwrap(), 5);
        plic.write(ENABLE_BASE + word as u64 * 4, MemAccessSize::U32, 1 << bit)
            .unwrap();
        assert_eq!(
            plic.read(ENABLE_BASE + word as u64 * 4, MemAccessSize::U32)
                .unwrap(),
            1 << bit,
            "num_sources={num_sources}"
        );

        plic.raise(irq).unwrap();
        assert_eq!(
            plic.read(PENDING_BASE + word as u64 * 4, MemAccessSize::U32)
                .unwrap(),
            1 << bit,
            "pending bit for highest source num_sources={num_sources}"
        );
        assert_eq!(plic.pending_irq(0), Some(irq), "num_sources={num_sources}");

        // Claim returns and clears the pending bit.
        assert_eq!(
            plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(),
            irq as u64,
            "num_sources={num_sources}"
        );
        assert_eq!(
            plic.read(PENDING_BASE + word as u64 * 4, MemAccessSize::U32)
                .unwrap(),
            0,
            "claim must clear pending for num_sources={num_sources}"
        );
        assert_eq!(plic.pending_irq(0), None);

        // Level still asserted: completion re-pends, then deassert clears.
        plic.write(CONTEXT_BASE + 4, MemAccessSize::U32, irq as u64)
            .unwrap();
        assert_eq!(
            plic.pending_irq(0),
            Some(irq),
            "re-pend num_sources={num_sources}"
        );
        plic.lower(irq).unwrap();
        assert_eq!(plic.pending_irq(0), None);
    }
}

#[test]
fn source_and_context_limits_are_validated_without_panics() {
    assert!(Plic::try_new("plic0", 0, 1, 0).is_err());
    assert!(Plic::try_new("plic0", 1024, 1, 0).is_err());
    assert!(Plic::try_new("plic0", 1023, 1, 0).is_ok());
    assert!(Plic::try_new("plic0", 1, 0, 0).is_err());
    assert!(Plic::try_new("plic0", 1, 15873, 0).is_err());

    // Direct construction clamps invalid counts instead of asserting.
    let plic = Plic::new("plic0", 0, 0, 0);
    assert_eq!(IrqSink::irq_count(&plic), 1);
}

#[test]
fn claim_clears_pending_and_level_repends_only_after_complete() {
    let plic = Plic::new("plic0", 32, 2, 0x0C00_0000);
    plic.write(4 * 5, MemAccessSize::U32, 3).unwrap();
    plic.write(ENABLE_BASE, MemAccessSize::U32, 1 << 5).unwrap();
    plic.raise(5).unwrap();
    assert_ne!(
        plic.read(PENDING_BASE, MemAccessSize::U32).unwrap() & (1 << 5),
        0
    );

    assert_eq!(plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 5);
    assert_eq!(
        plic.read(PENDING_BASE, MemAccessSize::U32).unwrap() & (1 << 5),
        0,
        "claim clears the pending bit visible through MMIO"
    );
    assert_eq!(plic.pending_irq(0), None);

    // Complete with the line still asserted re-pends; complete from another
    // context or with irq 0 is ignored.
    plic.write(CONTEXT_BASE + CONTEXT_STRIDE + 4, MemAccessSize::U32, 5)
        .unwrap();
    assert_eq!(plic.pending_irq(0), None);
    plic.write(CONTEXT_BASE + 4, MemAccessSize::U32, 0).unwrap();
    plic.write(CONTEXT_BASE + 4, MemAccessSize::U32, 99)
        .unwrap();
    assert_eq!(plic.pending_irq(0), None);
    plic.write(CONTEXT_BASE + 4, MemAccessSize::U32, 5).unwrap();
    assert_eq!(plic.pending_irq(0), Some(5));
    assert_ne!(
        plic.read(PENDING_BASE, MemAccessSize::U32).unwrap() & (1 << 5),
        0
    );

    plic.lower(5).unwrap();
    assert_eq!(
        plic.read(PENDING_BASE, MemAccessSize::U32).unwrap() & (1 << 5),
        0
    );
}

#[test]
fn level_withdraw_before_claim_clears_pending() {
    let plic = Plic::new("plic0", 32, 1, 0x0C00_0000);
    plic.write(4 * 3, MemAccessSize::U32, 2).unwrap();
    plic.write(ENABLE_BASE, MemAccessSize::U32, 1 << 3).unwrap();
    plic.raise(3).unwrap();
    assert_eq!(plic.pending_irq(0), Some(3));
    plic.lower(3).unwrap();
    assert_eq!(
        plic.read(PENDING_BASE, MemAccessSize::U32).unwrap() & (1 << 3),
        0
    );
    assert_eq!(plic.pending_irq(0), None);
}

#[test]
fn edge_pulse_is_latched_by_gateway_and_self_clears() {
    let plic = Plic::new("plic0", 32, 1, 0x0C00_0000);
    plic.write(4 * 7, MemAccessSize::U32, 4).unwrap();
    plic.write(ENABLE_BASE, MemAccessSize::U32, 1 << 7).unwrap();

    IrqSink::pulse(&plic, 7).unwrap();
    assert_eq!(
        plic.read(PENDING_BASE, MemAccessSize::U32).unwrap() & (1 << 7),
        1 << 7,
        "pulse must stay pending after raise+lower"
    );
    assert_eq!(plic.pending_irq(0), Some(7));
    assert_eq!(plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 7);
    assert_eq!(
        plic.read(PENDING_BASE, MemAccessSize::U32).unwrap() & (1 << 7),
        0,
        "claim clears the edge latch"
    );
    plic.write(CONTEXT_BASE + 4, MemAccessSize::U32, 7).unwrap();
    assert_eq!(
        plic.pending_irq(0),
        None,
        "complete must not re-pend an edge source"
    );
    // A later pulse is deliverable again.
    IrqSink::pulse(&plic, 7).unwrap();
    assert_eq!(plic.pending_irq(0), Some(7));

    // Edge pulses also self-clear under the K230 auto-complete quirk.
    let quirk = Plic::new("plic0", 32, 1, 0x0C00_0000);
    quirk.set_auto_complete_claims(true);
    quirk.write(4 * 7, MemAccessSize::U32, 4).unwrap();
    quirk
        .write(ENABLE_BASE, MemAccessSize::U32, 1 << 7)
        .unwrap();
    IrqSink::pulse(&quirk, 7).unwrap();
    assert_eq!(quirk.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 7);
    assert_eq!(quirk.pending_irq(0), None);
}

#[test]
fn edge_pulse_while_claimed_is_delivered_after_complete() {
    let plic = Plic::new("plic0", 32, 1, 0x0C00_0000);
    plic.write(4 * 2, MemAccessSize::U32, 3).unwrap();
    plic.write(ENABLE_BASE, MemAccessSize::U32, 1 << 2).unwrap();
    plic.raise(2).unwrap();
    assert_eq!(plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 2);

    // A new edge arrives while the source is claimed; it stays hidden until
    // completion and is not dropped.
    IrqSink::pulse(&plic, 2).unwrap();
    assert!(plic.pending_irq(0).is_none());
    plic.write(CONTEXT_BASE + 4, MemAccessSize::U32, 2).unwrap();
    assert_eq!(plic.pending_irq(0), Some(2));
    // The latched edge is delivered once; claim clears it and complete does
    // not re-pend when the line is not asserted.
    assert_eq!(plic.read(CONTEXT_BASE + 4, MemAccessSize::U32).unwrap(), 2);
    plic.lower(2).unwrap();
    plic.write(CONTEXT_BASE + 4, MemAccessSize::U32, 2).unwrap();
    assert_eq!(plic.pending_irq(0), None);
}

#[test]
fn priority_and_threshold_keep_only_three_bits() {
    let plic = Plic::new("plic0", 32, 1, 0x0C00_0000);
    plic.write(4, MemAccessSize::U32, 0xFF).unwrap();
    assert_eq!(plic.read(4, MemAccessSize::U32).unwrap(), 7);
    plic.write(CONTEXT_BASE, MemAccessSize::U32, 0xFF).unwrap();
    assert_eq!(plic.read(CONTEXT_BASE, MemAccessSize::U32).unwrap(), 7);

    plic.write(ENABLE_BASE, MemAccessSize::U32, 1 << 1).unwrap();
    plic.raise(1).unwrap();
    assert_eq!(
        plic.pending_irq(0),
        None,
        "priority 7 is not above threshold 7"
    );
    plic.write(CONTEXT_BASE, MemAccessSize::U32, 6).unwrap();
    assert_eq!(plic.pending_irq(0), Some(1));
}

#[test]
fn local_core_view_routes_core_context_pairs() {
    let plic = Plic::new("plic0", 32, 4, 0x0C00_0000);
    plic.set_local_core_view(true);
    plic.write(4, MemAccessSize::U32, 2).unwrap();
    // Core 1 accesses contexts 0/1 locally; they map to contexts 2/3.
    plic.write_from(ENABLE_BASE, MemAccessSize::U32, 1 << 1, 1)
        .unwrap();
    plic.raise(1).unwrap();
    assert_eq!(plic.pending_irq(0), None);
    assert_eq!(plic.pending_irq(2), Some(1));
    assert_eq!(
        plic.read_from(CONTEXT_BASE + 4, MemAccessSize::U32, 1)
            .unwrap(),
        1
    );
    assert_eq!(plic.pending_irq(2), None);
}

#[test]
fn plic_footprint_matches_documented_window_and_contexts() {
    let plic = Plic::new("plic0", 32, 8, 0x9200_0000);
    assert_eq!(plc_size(&plic), 0x40_0000);
    let large = Plic::new("plic0", 32, 600, 0x0c00_0000);
    assert_eq!(plc_size(&large), CONTEXT_BASE + 600 * CONTEXT_STRIDE);
}

fn plc_size(plic: &Plic) -> u64 {
    plic.size()
}
