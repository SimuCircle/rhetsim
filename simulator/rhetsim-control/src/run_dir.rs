//! Session run directory and minimal evidence bundle.
//!
//! The product Session writes logs, timeline and evidence under
//! `./rhetsim-runs/<session-id>/`. A6 will extend the bundle with metrics,
//! checker results and SHA-256 digests; this module provides the v1 skeleton
//! with an atomically written `evidence.json`.

use serde::Serialize;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Default root for product session run directories.
pub const DEFAULT_RUN_ROOT: &str = "rhetsim-runs";

/// Filesystem layout owned by one Session.
#[derive(Clone, Debug)]
pub struct RunDir {
    root: PathBuf,
}

impl RunDir {
    /// Use `root` as the session's run directory.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The default run directory for `session_id`:
    /// `./rhetsim-runs/<sanitized-session-id>/`.
    pub fn for_session(session_id: &str) -> Self {
        Self::new(Path::new(DEFAULT_RUN_ROOT).join(sanitize(session_id)))
    }

    /// Run directory root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Guest/backend log directory.
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Canonical timeline directory.
    pub fn timeline_dir(&self) -> PathBuf {
        self.root.join("timeline")
    }

    /// Evidence directory.
    pub fn evidence_dir(&self) -> PathBuf {
        self.root.join("evidence")
    }

    /// Final evidence bundle path.
    pub fn evidence_path(&self) -> PathBuf {
        self.evidence_dir().join("evidence.json")
    }

    /// Create the run directory and its subdirectories.
    pub fn ensure(&self) -> io::Result<()> {
        fs::create_dir_all(self.logs_dir())?;
        fs::create_dir_all(self.timeline_dir())?;
        fs::create_dir_all(self.evidence_dir())
    }

    /// Write `evidence.json` through a temporary file and rename.
    pub(crate) fn write_evidence(&self, input: &EvidenceInput<'_>) -> io::Result<PathBuf> {
        self.ensure()?;
        let body = EvidenceBody {
            schema_version: EVIDENCE_SCHEMA_VERSION,
            session: EvidenceSession {
                state: input.state,
                steps: input.steps,
                simulated_ns: input.simulated_ns,
                command_count: input.command_count,
                event_count: input.event_count,
            },
            manifest: EvidenceManifest {
                name: input.label.to_string(),
            },
            commands: input.commands.clone(),
            artifacts: input.artifacts.clone(),
        };
        let digest = format!(
            "fnv1a64:{:016x}",
            fnv1a64(
                serde_json::to_string(&body)
                    .map_err(io::Error::other)?
                    .as_bytes()
            )
        );
        let report = Evidence {
            body,
            digest_alg: "fnv1a64",
            digest,
        };
        let mut json = serde_json::to_string_pretty(&report).map_err(io::Error::other)?;
        json.push('\n');

        let path = self.evidence_path();
        let tmp = path.with_extension("json.tmp");
        {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp, &path)?;
        Ok(path)
    }
}

/// Evidence schema version written by this crate.
pub const EVIDENCE_SCHEMA_VERSION: u32 = 1;

/// Snapshot of session state handed to the run directory.
pub(crate) struct EvidenceInput<'a> {
    pub(crate) label: &'a str,
    pub(crate) state: &'static str,
    pub(crate) steps: u64,
    pub(crate) simulated_ns: Option<u64>,
    pub(crate) command_count: u64,
    pub(crate) event_count: u64,
    pub(crate) commands: Vec<EvidenceCommand>,
    pub(crate) artifacts: Vec<String>,
}

/// One applied command recorded in evidence.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct EvidenceCommand {
    pub(crate) request_id: u64,
    pub(crate) name: &'static str,
    pub(crate) ok: bool,
}

#[derive(Serialize)]
struct EvidenceBody {
    schema_version: u32,
    session: EvidenceSession,
    manifest: EvidenceManifest,
    commands: Vec<EvidenceCommand>,
    artifacts: Vec<String>,
}

#[derive(Serialize)]
struct EvidenceSession {
    state: &'static str,
    steps: u64,
    simulated_ns: Option<u64>,
    command_count: u64,
    event_count: u64,
}

#[derive(Serialize)]
struct EvidenceManifest {
    name: String,
}

#[derive(Serialize)]
struct Evidence {
    #[serde(flatten)]
    body: EvidenceBody,
    digest_alg: &'static str,
    digest: String,
}

/// FNV-1a 64-bit digest over compact canonical JSON.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn sanitize(session_id: &str) -> String {
    let mut out = String::with_capacity(session_id.len());
    for ch in session_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let out = out.trim_matches('.').to_string();
    if out.is_empty() {
        "session".to_string()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_are_sanitized() {
        assert_eq!(sanitize("demo manifest"), "demo_manifest");
        assert_eq!(sanitize("../escape"), "_escape");
        assert_eq!(sanitize(""), "session");
        assert_eq!(sanitize(".."), "session");
    }

    #[test]
    fn run_dir_layout_is_created() {
        let root = std::env::temp_dir().join(format!(
            "rhetsim-control-run-dir-{}-{}",
            std::process::id(),
            line!()
        ));
        let run_dir = RunDir::new(&root);
        run_dir.ensure().unwrap();
        assert!(run_dir.logs_dir().is_dir());
        assert!(run_dir.timeline_dir().is_dir());
        assert!(run_dir.evidence_dir().is_dir());
        assert!(!run_dir.evidence_path().exists());
        fs::remove_dir_all(root).unwrap();
    }
}
