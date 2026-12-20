use rhetsim_ai2d_k230_perf::prepare::Ai2dWorkCounters;
use rhetsim_ai2d_k230_perf::timing::*;
use rhetsim_kit::backend::timing::FidelityLevel;

fn workload() -> Ai2dWorkCounters {
    Ai2dWorkCounters {
        jobs: 15,
        output_pixels: 172_800,
        pad_pixels: 134_400,
        taps: 691_200,
        src_bytes: 277_560,
        dst_bytes: 307_200,
        dma_reads: 1_620,
        dma_writes: 1_350,
    }
}

#[test]
fn account_balances_and_orders_the_levels() {
    let balanced = Ai2dTiming::default().account(&workload());
    assert_eq!(balanced.px_ns, 108_000);
    assert_eq!(balanced.sram_ns, 9_137);
    assert_eq!(balanced.compute_ns, 108_000);
    assert_eq!(balanced.transfer_ns, 73_095);
    assert_eq!(balanced.memory_ns, 74_595);
    assert_eq!(balanced.core_ns, 108_000);
    assert_eq!(balanced.overhead_ns, 3_000);
    assert_eq!(balanced.stall_ns, 0);
    assert_eq!(balanced.duration_ns, 111_000);
    assert_eq!(
        balanced.duration_ns,
        balanced.core_ns + balanced.overhead_ns + balanced.stall_ns
    );

    let accurate = Ai2dTiming {
        overlap: false,
        ..Ai2dTiming::default()
    }
    .account(&workload());
    assert_eq!(accurate.core_ns, 182_595);
    assert_eq!(accurate.duration_ns, 185_595);
    assert!(accurate.duration_ns >= balanced.duration_ns);
}

#[test]
fn with_config_overrides_the_assumptions() {
    let config = serde_json::json!({
        "clock_hz": 1_000_000_000u64,
        "pixels_per_cycle": 4u64,
        "sram_bytes_per_ns": 128u64,
        "bandwidth_gbps": 16u64,
        "dma_latency_ns": 50u64,
        "tile_overhead_ns": 10u64,
    });
    let timing = Ai2dTiming::default().with_config(&config);
    assert_eq!(timing.clock_hz, 1_000_000_000);
    assert_eq!(timing.pixels_per_cycle, 4);
    assert_eq!(timing.sram_bytes_per_ns, 128);
    assert_eq!(timing.ddr_bytes_per_ns, 16);
    assert_eq!(timing.dma_latency_ns, 50);
    assert_eq!(timing.tile_overhead_ns, 10);
}

#[test]
fn fidelity_presets_toggle_overlap() {
    assert!(Ai2dTiming::for_fidelity(FidelityLevel::Functional).is_none());
    assert!(
        Ai2dTiming::for_fidelity(FidelityLevel::Loose)
            .expect("loose")
            .overlap
    );
    assert!(
        !Ai2dTiming::for_fidelity(FidelityLevel::Approximate)
            .expect("approximate")
            .overlap
    );
}
