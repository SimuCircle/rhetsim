use rhetsim_control::execute::*;
use rhetsim_kit::ExecutionScopeKind;

#[test]
fn replayable_requires_deterministic_scopes_and_no_host_paths() {
    let det = [ExecutionScopeKind::Deterministic];
    assert!(replayable_from_parts(det.into_iter(), false, false, false));
    assert!(!replayable_from_parts(det.into_iter(), true, false, false));
    assert!(!replayable_from_parts(det.into_iter(), false, true, false));
    assert!(!replayable_from_parts(det.into_iter(), false, false, true));

    let free = [
        ExecutionScopeKind::Deterministic,
        ExecutionScopeKind::FreeRunning,
    ];
    assert!(!replayable_from_parts(
        free.into_iter(),
        false,
        false,
        false
    ));
    let host = [ExecutionScopeKind::HostDriven];
    assert!(!replayable_from_parts(
        host.into_iter(),
        false,
        false,
        false
    ));
}
