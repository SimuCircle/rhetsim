use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_npu_selfdef::timing::*;

#[test]
fn gemm_accounts_for_macs_bytes_and_time() {
    let timing = NpuTiming::default();
    let breakdown = timing.gemm(16, 16, 16);
    assert_eq!(breakdown.macs, 16 * 16 * 16);
    assert_eq!(breakdown.bytes, 16 * 16 + 16 * 16 + 16 * 16 * 4);
    // 4096 MACs at 64 MACs/cycle == 64 cycles == 64 ns at 1 GHz.
    assert_eq!(breakdown.compute_ns, 64);
    // 1536 bytes / 25 B/ns, rounded up, plus 100 ns latency.
    assert_eq!(breakdown.memory_ns, 100 + 62);
    assert_eq!(breakdown.overhead_ns, 50);
    assert_eq!(breakdown.stall_ns, 0);
    assert_eq!(breakdown.duration_ns, 162 + 50);
}

#[test]
fn softmax_accounts_for_elements() {
    let timing = NpuTiming::default();
    let breakdown = timing.softmax(256);
    assert_eq!(breakdown.macs, 256 * 5);
    assert_eq!(breakdown.bytes, 256 * 8);
    assert_eq!(breakdown.compute_ns, 20);
    assert_eq!(breakdown.memory_ns, 100 + 82);
    assert_eq!(breakdown.duration_ns, 182 + 50);
}

#[test]
fn breakdown_adds_up_for_both_models() {
    for overlap in [true, false] {
        let timing = NpuTiming {
            overlap,
            ..NpuTiming::default()
        };
        let breakdown = timing.gemm(64, 64, 64);
        assert_eq!(
            breakdown.duration_ns,
            timing.core_ns(&breakdown) + breakdown.overhead_ns + breakdown.stall_ns
        );
    }
}

#[test]
fn overlap_is_not_slower_than_serial() {
    let base = NpuTiming::default();
    let serial = NpuTiming {
        overlap: false,
        ..base
    };
    assert!(base.gemm(64, 64, 64).duration_ns <= serial.gemm(64, 64, 64).duration_ns);
    assert!(base.softmax(256).duration_ns <= serial.softmax(256).duration_ns);
}

#[test]
fn sram_bandwidth_bounds_compute() {
    let timing = NpuTiming {
        sram_bytes_per_ns: 1,
        ..NpuTiming::default()
    };
    let breakdown = timing.gemm(16, 16, 16);
    assert_eq!(breakdown.compute_ns, breakdown.bytes);
    assert!(breakdown.compute_ns > 64);
}

#[test]
fn queue_backpressure_adds_one_latency() {
    let timing = NpuTiming::default();
    let queued_below = timing.gemm_queued(2, 2, 2, timing.queue_depth - 1);
    let queued_at = timing.gemm_queued(2, 2, 2, timing.queue_depth);
    let queued_above = timing.gemm_queued(2, 2, 2, timing.queue_depth + 7);
    assert_eq!(queued_below.stall_ns, 0);
    assert_eq!(queued_at.stall_ns, timing.dma_latency_ns);
    assert_eq!(queued_above.stall_ns, timing.dma_latency_ns);
    assert_eq!(
        queued_at.duration_ns,
        queued_below.duration_ns + timing.dma_latency_ns
    );
}

#[test]
fn fidelity_presets_select_timing() {
    assert!(NpuTiming::for_fidelity(FidelityLevel::Functional).is_none());
    let loose = NpuTiming::for_fidelity(FidelityLevel::Loose).expect("L2 timing");
    let approximate = NpuTiming::for_fidelity(FidelityLevel::Approximate).expect("L3 timing");
    assert!(loose.overlap);
    assert!(!approximate.overlap);
    assert!(approximate.gemm(64, 64, 64).duration_ns > loose.gemm(64, 64, 64).duration_ns);
}
