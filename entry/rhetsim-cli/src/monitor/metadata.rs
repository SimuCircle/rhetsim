//! Monitor evidence metadata and deterministic topology event recording.

use rhetsim_control::{Audience, BuiltPlatform, EvidenceMetadata, Session};
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::sync::MutexExt;
use rhetsim_manifest::ManifestDocument;
use std::collections::BTreeMap;

/// Count live unit kinds in a realized platform for IP unload checks.
pub fn live_unit_kinds(platform: &rhetsim_realizer::Platform) -> BTreeMap<String, usize> {
    let mut kinds = BTreeMap::new();
    for unit in platform.all_units() {
        {
            let guard = unit.lock_or_recover();
            *kinds.entry(guard.kind().to_string()).or_insert(0) += 1;
        }
    }
    kinds
}

/// Build the session IP registry from startup-preloaded packages and the
/// realized platform's live unit kinds.
pub fn prepare_ip_session(
    built: Option<&BuiltPlatform>,
) -> Result<(rhetsim_ip::IpSession, Vec<rhetsim_ip::IpEvidence>), String> {
    let live_kinds = built
        .map(|built| live_unit_kinds(&built.platform))
        .unwrap_or_default();
    let reserved_kinds = crate::composition::catalog::base_known_kinds()
        .map_err(|error| format!("build IP reservation set: {error}"))?;
    let ip_session = crate::composition::plugins::build_ip_session(live_kinds, reserved_kinds)
        .map_err(|error| format!("open IP library: {error}"))?;
    let preloaded = ip_session.preloaded_records();
    Ok((ip_session, preloaded))
}

/// Record canonical startup events for preloaded IP packages.
pub fn record_preloaded_ips(session: &mut Session, records: &[rhetsim_ip::IpEvidence]) {
    for record in records {
        let detail = format!("{} origin=startup", record.event_detail());
        session.record_event_correlated("ip.loaded", "ip", detail.clone());
        session.emit_event("ip.loaded", Audience::Dev, Some(detail));
    }
}

/// Record the deterministic run-start and topology timeline events.
pub fn record_start_and_topology(
    session: &mut Session,
    document: &ManifestDocument,
    metadata: &EvidenceMetadata,
    built: &BuiltPlatform,
) {
    session.record_event_correlated(
        "session.start",
        "run",
        format!(
            "manifest={} source={} backend={} seed={} checker_mode={} replayable={}",
            document.name(),
            metadata.source.as_deref().unwrap_or("-"),
            metadata.backend.as_deref().unwrap_or("-"),
            metadata.seed,
            metadata.checker_mode.as_deref().unwrap_or("-"),
            metadata.replayable
        ),
    );
    session.record_event_correlated(
        "topology.platform",
        "topology",
        format!(
            "name={} domains={} units={} executable_units={} scopes={} boundaries={}",
            built.platform.name,
            built.platform.domains.len(),
            built.platform.all_units().len(),
            built.exec_units.len(),
            built.scopes.len(),
            built.platform.boundaries().len()
        ),
    );
    for domain in &built.platform.domains {
        session.record_event_correlated(
            "topology.domain",
            "topology",
            format!(
                "path={} units={}",
                domain.path.as_str(),
                domain.units.inner().all_units().len()
            ),
        );
    }
    for scope in &built.scopes {
        session.record_event_correlated(
            "topology.scope",
            "topology",
            format!(
                "id={} mode={} units={} exec_units={}",
                scope.id,
                scope.mode.name(),
                scope.units.len(),
                scope.exec_units
            ),
        );
    }
    if let Some(hotplug) = &built.hotplug {
        for slot in hotplug.snapshot().slots {
            session.record_event_correlated(
                "topology.slot",
                "topology",
                format!(
                    "id={} template={} presence={} power={} attention={} state={}",
                    slot.id,
                    slot.template,
                    slot.presence.name(),
                    slot.power.name(),
                    slot.attention.name(),
                    slot.state.name()
                ),
            );
        }
    }
}

pub fn manifest_digest(document: &ManifestDocument) -> Option<String> {
    let expanded = crate::expand_document(document).ok()?;
    let canonical = expanded.canonicalized().ok()?;
    let toml = canonical.to_toml().ok()?;
    Some(rhetsim_core::digest::sha256_prefixed(toml.as_bytes()))
}

pub fn checker_mode_name(mode: CheckerMode) -> &'static str {
    match mode {
        CheckerMode::Off => "off",
        CheckerMode::Warn => "warn",
        CheckerMode::Fail => "fail",
    }
}

#[allow(clippy::too_many_arguments)]
pub fn evidence_metadata(
    document: &ManifestDocument,
    built: &BuiltPlatform,
    checker_mode: CheckerMode,
    source: Option<&str>,
    seed: u64,
    run_time_ns: Option<u64>,
    quantum_ns: Option<u64>,
    max_reboots: u64,
) -> EvidenceMetadata {
    evidence_metadata_with_replayable(
        document,
        checker_mode,
        source,
        seed,
        run_time_ns,
        quantum_ns,
        max_reboots,
        built.is_replayable(),
    )
}

/// Build evidence metadata with an explicit replayability flag (used for
/// aborted batch runs where no realized platform is available).
#[allow(clippy::too_many_arguments)]
pub fn evidence_metadata_with_replayable(
    document: &ManifestDocument,
    checker_mode: CheckerMode,
    source: Option<&str>,
    seed: u64,
    run_time_ns: Option<u64>,
    quantum_ns: Option<u64>,
    max_reboots: u64,
    replayable: bool,
) -> EvidenceMetadata {
    let mut metadata = EvidenceMetadata {
        manifest_digest: manifest_digest(document),
        source: source.map(str::to_string),
        backend: Some("platform".to_string()),
        seed,
        checker_mode: Some(checker_mode_name(checker_mode).to_string()),
        run_time_ns,
        quantum_ns,
        max_reboots,
        replayable,
        component_pins: std::collections::BTreeMap::new(),
        env: std::collections::BTreeMap::new(),
    };
    metadata.component_pins.insert(
        "rhetsim".to_string(),
        crate::options_generated::BUILD_COMMIT.to_string(),
    );
    metadata.env.insert(
        "RHETSIM_BUILD_VERSION".to_string(),
        crate::options_generated::VERSION.to_string(),
    );
    metadata.env.insert(
        "RHETSIM_BUILD_COMMIT".to_string(),
        crate::options_generated::BUILD_COMMIT.to_string(),
    );
    metadata.env.insert(
        "RHETSIM_SIMULATOR_PIN".to_string(),
        crate::options_generated::SIMULATOR_PIN.to_string(),
    );
    metadata
}
