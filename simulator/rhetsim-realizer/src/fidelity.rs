//! Fidelity resolution against a component's supported set.
//!
//! Explicit level names are strict: requesting a level the component does not
//! declare is an error. Presets (`fast`, `balanced`, `accurate`) are
//! preferences: they resolve to the nearest supported level at or below the
//! requested rank and record a warning, so a platform-wide `--fidelity` can be
//! applied to functional-only peripherals without failing the whole run.

use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_manifest::manifest::FidelityRequest;

fn supported_names(supported: &[FidelityLevel]) -> String {
    supported
        .iter()
        .map(|level| level.name())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Resolve a unit's requested fidelity against the component's supported set.
pub fn resolve_fidelity(
    id: &str,
    kind: &str,
    request: Option<FidelityRequest>,
    supported: &[FidelityLevel],
    warnings: &mut Vec<String>,
) -> OmniResult<FidelityLevel> {
    let Some(request) = request else {
        return Ok(supported
            .first()
            .copied()
            .unwrap_or(FidelityLevel::Functional));
    };
    let requested = request.level();
    if supported.contains(&requested) {
        return Ok(requested);
    }
    if request.is_preset() {
        let fallback = supported
            .iter()
            .copied()
            .filter(|level| *level <= requested)
            .max()
            .or_else(|| supported.first().copied())
            .unwrap_or(FidelityLevel::Functional);
        warnings.push(format!(
            "unit '{}' fidelity preset '{}' resolved to '{}' (component '{}' supports: {})",
            id,
            request.name(),
            fallback.name(),
            kind,
            supported_names(supported)
        ));
        return Ok(fallback);
    }
    Err(OmniError::InvalidConfig(format!(
        "unit '{}' requests fidelity '{}' ({}) but component '{}' supports: {}",
        id,
        request.name(),
        requested.name(),
        kind,
        supported_names(supported)
    )))
}
