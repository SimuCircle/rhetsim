use rhetsim_control::execute::*;
use rhetsim_core::checker::CheckerMode;
use rhetsim_kit::{ComponentCatalog, ExecutionBinding, ExecutionScopeKind};
use rhetsim_manifest::{
    DomainDesc, ExpandedManifest, ExpandedUnit, ManifestDocument, EXPANDED_SCHEMA_VERSION,
};
use std::path::Path;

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

fn expanded_with(domains: Vec<DomainDesc>) -> ExpandedManifest {
    ExpandedManifest {
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "expanded-validation".to_string(),
        boot: Default::default(),
        domains,
        boundaries: Vec::new(),
        power_grants: Vec::new(),
        profile: None,
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
    }
}

fn build_expanded(expanded: ExpandedManifest) -> Result<BuiltPlatform, String> {
    build_platform(
        &ManifestDocument::Expanded(expanded),
        Path::new("."),
        CheckerMode::Off,
        None,
        ComponentCatalog::new(),
        None,
        None,
    )
}

#[test]
fn expanded_manifest_without_root_is_rejected() {
    let error = build_expanded(expanded_with(Vec::new()))
        .err()
        .expect("missing root must be rejected");
    assert!(error.contains("root"), "{error}");
}

#[test]
fn expanded_manifest_with_unknown_unit_kind_is_rejected() {
    let root = DomainDesc {
        id: "root".to_string(),
        parent: None,
        execution: ExecutionBinding::Inherit,
        always_on: false,
        boot: None,
        units: vec![ExpandedUnit {
            id: "bogus".to_string(),
            kind: "missing-kind".to_string(),
            backend: Default::default(),
            timing: Default::default(),
            fidelity: None,
            config: serde_json::json!({}),
            execution: None,
            depends_on: Vec::new(),
        }],
        buses: Vec::new(),
        initial_power: Default::default(),
        wake: Vec::new(),
        shared_devices: None,
        clock: None,
    };
    let error = build_expanded(expanded_with(vec![root]))
        .err()
        .expect("unknown unit kind must be rejected");
    assert!(
        error.contains("missing-kind") || error.contains("unknown"),
        "{error}"
    );
}
