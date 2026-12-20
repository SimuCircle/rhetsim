use rhetsim_kit::DomainPath;
use rhetsim_kit::ExecutionScope;
use rhetsim_kit::ExecutionScopeState;
use rhetsim_kit::PowerAction;
use rhetsim_kit::{ExecutionScopeKind, ScopeOrigin};
use rhetsim_realizer::power_runtime::*;

fn scope() -> ExecutionScope {
    ExecutionScope::new(
        1,
        ExecutionScopeKind::Deterministic,
        ScopeOrigin::Domain(DomainPath::new("dpu0")),
    )
}

fn state(scopes: &[ExecutionScope]) -> ExecutionScopeState {
    scopes[0].state()
}

#[test]
fn scope_power_actions_follow_the_contract_mapping() {
    let mut scopes = vec![scope()];
    apply_scope_power(&mut scopes, 1, PowerAction::On).expect("first start");
    assert_eq!(state(&scopes), ExecutionScopeState::Running);

    apply_scope_power(&mut scopes, 1, PowerAction::Suspend).expect("suspend");
    assert_eq!(state(&scopes), ExecutionScopeState::Paused);
    apply_scope_power(&mut scopes, 1, PowerAction::Resume).expect("resume");
    assert_eq!(state(&scopes), ExecutionScopeState::Running);

    apply_scope_power(&mut scopes, 1, PowerAction::Off).expect("off");
    assert_eq!(state(&scopes), ExecutionScopeState::Stopped);
    apply_scope_power(&mut scopes, 1, PowerAction::On).expect("on");
    assert_eq!(state(&scopes), ExecutionScopeState::Running);

    apply_scope_power(&mut scopes, 1, PowerAction::Reset).expect("reset");
    assert_eq!(state(&scopes), ExecutionScopeState::Running);
}
