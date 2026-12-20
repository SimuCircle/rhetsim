use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kpu_k230_perf::timing::*;
use rhetsim_kpu_k230_perf::work_counters::KpuWorkCounters;

#[test]
fn fidelity_presets() {
    assert_eq!(KpuTiming::for_fidelity(FidelityLevel::Functional), None);
    assert!(
        KpuTiming::for_fidelity(FidelityLevel::Analytical)
            .expect("analytical")
            .overlap
    );
    assert!(
        KpuTiming::for_fidelity(FidelityLevel::Loose)
            .expect("loose")
            .overlap
    );
    assert!(
        !KpuTiming::for_fidelity(FidelityLevel::Approximate)
            .expect("approximate")
            .overlap
    );
    assert!(
        !KpuTiming::for_fidelity(FidelityLevel::CycleAccurate)
            .expect("cycle accurate")
            .overlap
    );
}

#[test]
fn breakdown_decomposes_overlapping() {
    let timing = KpuTiming::default();
    let work = KpuWorkCounters {
        jobs: 2,
        macs: 204_800,
        l2_read_bytes: 200,
        l2_write_bytes: 56,
        ddr_read_bytes: 800,
        ..KpuWorkCounters::default()
    };
    let b = timing.account(&work);
    assert_eq!(b.jobs, 2);
    assert_eq!(b.ops, 204_800);
    assert_eq!(b.compute_ns, 1000, "204800 MAC at 204.8 MAC/ns");
    assert_eq!(b.memory_ns, 300, "2*100 ns latency + 800/8 ns");
    assert_eq!(b.core_ns, 1000);
    assert_eq!(b.overhead_ns, 100);
    assert_eq!(b.stall_ns, 0);
    assert_eq!(b.duration_ns, 1100);
    assert_eq!(b.duration_ns, b.core_ns + b.overhead_ns + b.stall_ns);
}

#[test]
fn serialized_is_the_upper_bound() {
    let overlap = KpuTiming::default().account(&KpuWorkCounters {
        jobs: 1,
        macs: 204_800,
        ddr_read_bytes: 800,
        ..KpuWorkCounters::default()
    });
    let serial = KpuTiming {
        overlap: false,
        ..KpuTiming::default()
    }
    .account(&KpuWorkCounters {
        jobs: 1,
        macs: 204_800,
        ddr_read_bytes: 800,
        ..KpuWorkCounters::default()
    });
    assert!(serial.duration_ns >= overlap.duration_ns);
    assert_eq!(
        serial.duration_ns,
        serial.core_ns + serial.overhead_ns + serial.stall_ns
    );
    assert_eq!(serial.core_ns, serial.compute_ns + serial.memory_ns);
}

#[test]
fn queue_backpressure_beyond_depth() {
    let timing = KpuTiming::default();
    let b = timing.account(&KpuWorkCounters {
        jobs: 66,
        ..KpuWorkCounters::default()
    });
    // memory = 66 * 100 ns latency; core (overlap) = memory.
    assert_eq!(b.memory_ns, 6600);
    assert_eq!(b.overhead_ns, 3300);
    assert_eq!(b.stall_ns, 200);
    assert_eq!(b.duration_ns, 10_100);
}

#[test]
fn zero_work_is_zero_time() {
    let b = KpuTiming::default().account(&KpuWorkCounters::default());
    assert_eq!(b.duration_ns, 0);
}

#[test]
fn calibration_is_integer_and_reports_error() {
    let timing = KpuTiming::default();
    let resnet = timing.calibrate(&CALIBRATION_NETWORKS[0]);
    assert_eq!(resnet.network, "resnet50");
    assert_eq!(resnet.target_fps, 85);
    assert_eq!(resnet.implied_gmac_s, 347);
    assert_eq!(resnet.modeled_fps_milli, 50_073);
    assert_eq!(resnet.error_permille, -410);

    let mobilenet = timing.calibrate(&CALIBRATION_NETWORKS[1]);
    assert_eq!(mobilenet.implied_gmac_s, 201);
    assert_eq!(mobilenet.modeled_fps_milli, 682_643);
    assert_eq!(mobilenet.error_permille, 18);

    let yolo = timing.calibrate(&CALIBRATION_NETWORKS[2]);
    assert_eq!(yolo.implied_gmac_s, 136);
    assert_eq!(yolo.modeled_fps_milli, 56_888);
    assert_eq!(yolo.error_permille, 497);
}
