use rhetsim_core::irq::IrqLineSource;
use rhetsim_core::irq::IrqSink;
use rhetsim_core::mem::MemTarget;
use rhetsim_core::unit::Unit;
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
    let sink = Unit::as_irq_sink(&plic).expect("sink");
    sink.raise(10).unwrap();
    let pending = plic.read(PENDING_BASE, MemAccessSize::U32).unwrap();
    assert_eq!(pending & (1 << 10), 1 << 10);
    sink.lower(10).unwrap();
    let pending = plic.read(PENDING_BASE, MemAccessSize::U32).unwrap();
    assert_eq!(pending & (1 << 10), 0);
}
