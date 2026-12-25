//! Monitor evidence metadata and deterministic topology event recording.

use rhetsim_control::{
    BuiltPlatform, EvidenceMetadata, RunDir, RunOptions, SchedulerRuntime, Session,
};
use rhetsim_manifest::ManifestDocument;
use std::sync::Arc;
use tracing::{info, warn};

/// Build the session IP registry from startup-preloaded packages.
pub fn prepare_ip_session() -> Result<(rhetsim_ip::IpSession, Vec<rhetsim_ip::IpEvidence>), String>
{
    let reserved_kinds = crate::composition::catalog::base_known_kinds()
        .map_err(|error| format!("build IP reservation set: {error}"))?;
    let ip_session = crate::composition::plugins::build_ip_session(reserved_kinds)
        .map_err(|error| format!("open IP library: {error}"))?;
    let preloaded = ip_session.preloaded_records();
    Ok((ip_session, preloaded))
}

/// Session assembled from a realized platform and its preparation metadata.
pub struct AssembledSession {
    pub session: Session,
    pub console: Option<Arc<dyn rhetsim_core::host::ConsoleIo>>,
    pub console_log: Option<std::fs::File>,
}

/// Shared Session/IP/run-dir/console/metadata/runtime assembly for the
/// interactive monitor and deterministic replay paths.
#[allow(clippy::too_many_arguments)]
pub fn assemble_session(
    document: &ManifestDocument,
    built: BuiltPlatform,
    timeline: &rhetsim_core::time::TimelineHandle,
    options: &RunOptions,
    run_dir: RunDir,
    metadata: EvidenceMetadata,
    run_dir_label: &str,
    mute_console: bool,
    warn_console_log: bool,
) -> Result<AssembledSession, String> {
    let (ip_session, preloaded_ips) =
        prepare_ip_session().map_err(|error| format!("prepare IP session: {error}"))?;
    let console = super::console::find_console(&built.platform, crate::catalog().ok().as_ref());
    let mut session = Session::with_builtins_and_ip(ip_session);
    session.attach_catalog(built.catalog.clone());
    session.set_label(document.name());
    session.attach_timeline(timeline.clone());
    session.set_evidence_metadata(metadata.clone());
    session.set_run_dir(run_dir.clone()).map_err(|error| {
        format!(
            "create run directory '{}': {error}",
            run_dir.root().display()
        )
    })?;
    info!(target: "monitor", "{run_dir_label}: {}", run_dir.root().display());
    session.record_start_and_topology(document, &metadata, &built);
    session.record_preloaded_ips(&preloaded_ips);
    let console_log = match std::fs::File::create(run_dir.logs_dir().join("console.log")) {
        Ok(file) => Some(file),
        Err(error) if warn_console_log => {
            warn!(target: "console", "failed to create console log: {error}");
            None
        }
        Err(_) => None,
    };
    if let Some(console) = &console {
        console.set_console(false);
    }
    if mute_console {
        super::console::mute_console_output(&built.platform);
    }
    session.set_console_available(console.is_some());
    session.set_auto_finalize_evidence(false);
    session.attach_runtime(Box::new(SchedulerRuntime::new(built, options, 0)));
    Ok(AssembledSession {
        session,
        console,
        console_log,
    })
}

/// Digest of the document's expanded manifest for evidence metadata.
pub fn manifest_digest(document: &ManifestDocument) -> Option<String> {
    let expanded = crate::expand_document(document).ok()?;
    rhetsim_control::expanded_manifest_digest(&expanded)
}
