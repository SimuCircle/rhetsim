use rhetsim_core::time::ClockDomain;
use rhetsim_kit::execution::ExecutionScopeKind;
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::scope::*;

fn scope() -> ExecutionScope {
    ExecutionScope::new(
        3,
        ExecutionScopeKind::Deterministic,
        ScopeOrigin::Domain(DomainPath::root()),
    )
}

#[test]
fn lifecycle_transitions() {
    let scope = scope();
    assert_eq!(scope.state(), ExecutionScopeState::Created);
    scope.start().expect("start");
    assert!(scope.is_running());
    scope.pause().expect("pause");
    assert_eq!(scope.state(), ExecutionScopeState::Paused);
    scope.resume().expect("resume");
    assert!(scope.is_running());
    scope.stop().expect("stop");
    assert_eq!(scope.state(), ExecutionScopeState::Stopped);
    scope.restart().expect("restart");
    assert!(scope.is_running());
}

#[test]
fn restart_only_accepts_stopped() {
    let scope = scope();
    assert!(scope.restart().is_err());
    scope.start().expect("start");
    assert!(scope.restart().is_err());
}

#[test]
fn invalid_transitions_are_rejected() {
    let scope = scope();
    assert!(scope.pause().is_err());
    assert!(scope.resume().is_err());
    scope.start().expect("start");
    assert!(scope.start().is_err());
    assert!(scope.resume().is_err());
    scope.stop().expect("stop");
    assert!(scope.start().is_err());
    assert!(scope.stop().is_err());
}

#[test]
fn clock_follows_mode() {
    assert_eq!(scope().clock(), Some(ClockDomain::Sim));
    let host = ExecutionScope::new(
        0,
        ExecutionScopeKind::HostDriven,
        ScopeOrigin::Domain(DomainPath::root()),
    );
    assert_eq!(host.clock(), Some(ClockDomain::KvmHost));
    let free = ExecutionScope::new(
        0,
        ExecutionScopeKind::FreeRunning,
        ScopeOrigin::Domain(DomainPath::root()),
    );
    assert_eq!(free.clock(), Some(ClockDomain::Inner));
}

#[test]
fn clones_share_lifecycle_state() {
    let scope = scope();
    let clone = scope.clone();
    scope.start().expect("start");
    assert_eq!(clone.state(), ExecutionScopeState::Running);
    clone.pause().expect("pause via clone");
    assert_eq!(scope.state(), ExecutionScopeState::Paused);
    scope.resume().expect("resume original");
    assert_eq!(clone.state(), ExecutionScopeState::Running);
}

#[test]
fn bind_domain_dedupes() {
    let mut scope = scope();
    scope.bind_domain(DomainPath::root());
    scope.bind_domain(DomainPath::root());
    scope.bind_domain(DomainPath::new("dpu0"));
    assert_eq!(scope.domains().len(), 2);
}
