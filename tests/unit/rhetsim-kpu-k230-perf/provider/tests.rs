use rhetsim_kit::backend::timing::{FidelityLevel, TimingKind};
use rhetsim_kpu_k230_perf::provider::timing_kind_for;

#[test]
fn timing_kind_tracks_fidelity() {
    assert_eq!(
        timing_kind_for(FidelityLevel::Functional),
        TimingKind::Untimed
    );
    assert_eq!(
        timing_kind_for(FidelityLevel::Analytical),
        TimingKind::Loose
    );
    assert_eq!(timing_kind_for(FidelityLevel::Loose), TimingKind::Loose);
    assert_eq!(
        timing_kind_for(FidelityLevel::Approximate),
        TimingKind::CycleAccurate
    );
    assert_eq!(
        timing_kind_for(FidelityLevel::CycleAccurate),
        TimingKind::CycleAccurate
    );
}
