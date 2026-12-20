use rhetsim_kit::execution::*;

#[test]
fn inherit_resolves_to_parent() {
    let local = ExecutionBinding::Local(ExecutionScopeKind::HostDriven);
    assert_eq!(ExecutionBinding::Inherit.inherit_from(local), local);
    assert_eq!(local.inherit_from(ExecutionBinding::Passive), local);
    assert_eq!(
        ExecutionBinding::Passive.inherit_from(local),
        ExecutionBinding::Passive
    );
}

#[test]
fn resolve_prefers_unit_then_class() {
    let domain = ExecutionBinding::Local(ExecutionScopeKind::Deterministic);
    let class = ExecutionBinding::Local(ExecutionScopeKind::HostDriven);
    assert_eq!(
        ExecutionBinding::resolve(domain, Some(ExecutionBinding::Passive), class),
        ExecutionBinding::Passive
    );
    assert_eq!(
        ExecutionBinding::resolve(domain, None, class),
        ExecutionBinding::Local(ExecutionScopeKind::HostDriven)
    );
    assert_eq!(
        ExecutionBinding::resolve(domain, None, ExecutionBinding::Inherit),
        domain
    );
}

#[test]
fn explicit_unit_inherit_uses_domain_binding() {
    let domain = ExecutionBinding::Local(ExecutionScopeKind::FreeRunning);
    assert_eq!(
        ExecutionBinding::resolve(
            domain,
            Some(ExecutionBinding::Inherit),
            ExecutionBinding::Inherit
        ),
        domain
    );
}

#[test]
fn scope_kind_names_match_manifest_spelling() {
    assert_eq!(ExecutionScopeKind::Deterministic.name(), "deterministic");
    assert_eq!(ExecutionScopeKind::HostDriven.name(), "host_driven");
    assert_eq!(ExecutionScopeKind::FreeRunning.name(), "free_running");
}
