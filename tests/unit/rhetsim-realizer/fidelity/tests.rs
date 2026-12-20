use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::error::OmniResult;
use rhetsim_manifest::manifest::FidelityRequest;
use rhetsim_realizer::fidelity::*;

fn resolve(
    request: FidelityRequest,
    supported: &[FidelityLevel],
) -> (OmniResult<FidelityLevel>, Vec<String>) {
    let mut warnings = Vec::new();
    let result = resolve_fidelity("u0", "kind", Some(request), supported, &mut warnings);
    (result, warnings)
}

#[test]
fn explicit_level_must_be_supported() {
    let (result, warnings) = resolve(
        FidelityRequest::CycleAccurate,
        &[FidelityLevel::Functional, FidelityLevel::Loose],
    );
    assert!(result.is_err());
    assert!(warnings.is_empty());
    let message = result.unwrap_err().to_string();
    assert!(message.contains("cycle_accurate"), "{message}");
    assert!(message.contains("functional, loose"), "{message}");
}

#[test]
fn explicit_supported_level_wins() {
    let (result, warnings) = resolve(
        FidelityRequest::Loose,
        &[FidelityLevel::Functional, FidelityLevel::Loose],
    );
    assert_eq!(result.expect("resolve"), FidelityLevel::Loose);
    assert!(warnings.is_empty());
}

#[test]
fn preset_degrades_to_nearest_supported_level() {
    let (result, warnings) = resolve(
        FidelityRequest::Balanced,
        &[FidelityLevel::Functional, FidelityLevel::Analytical],
    );
    assert_eq!(result.expect("resolve"), FidelityLevel::Analytical);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("balanced"), "{}", warnings[0]);
    assert!(warnings[0].contains("analytical"), "{}", warnings[0]);
}

#[test]
fn preset_degrades_to_default_for_functional_only_components() {
    let (result, warnings) = resolve(FidelityRequest::Accurate, &[FidelityLevel::Functional]);
    assert_eq!(result.expect("resolve"), FidelityLevel::Functional);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("accurate"), "{}", warnings[0]);
}

#[test]
fn preset_at_a_supported_level_does_not_warn() {
    let (result, warnings) = resolve(
        FidelityRequest::Accurate,
        &[FidelityLevel::Functional, FidelityLevel::Approximate],
    );
    assert_eq!(result.expect("resolve"), FidelityLevel::Approximate);
    assert!(warnings.is_empty());
}

#[test]
fn absent_request_uses_the_class_default() {
    let mut warnings = Vec::new();
    let result = resolve_fidelity(
        "u0",
        "kind",
        None,
        &[FidelityLevel::Loose, FidelityLevel::Functional],
        &mut warnings,
    );
    assert_eq!(result.expect("resolve"), FidelityLevel::Loose);
    assert!(warnings.is_empty());
}

#[test]
fn empty_support_falls_back_to_functional() {
    let mut warnings = Vec::new();
    let result = resolve_fidelity("u0", "kind", None, &[], &mut warnings);
    assert_eq!(result.expect("resolve"), FidelityLevel::Functional);
}
