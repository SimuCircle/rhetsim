//! Session run directory and evidence bundle layout (A6).
//!
//! A complete run writes the bundle directly under the run directory:
//!
//! ```text
//! <run-dir>/
//! ├── evidence.json    # schema v1 + canonical SHA-256 digest + observed data
//! ├── timeline.jsonl   # canonical + observed events (A6.3)
//! ├── metrics.json     # written by metrics integration (A6.2)
//! ├── checker.json     # written by checker integration (A6.2)
//! ├── logs/            # guest/backend logs
//! └── report.md        # human-readable deterministic summary
//! ```
//!
//! Legacy skeleton bundles stored `evidence/evidence.json`; readers fall back
//! to that path when no top-level `evidence.json` exists.

pub use crate::evidence::EVIDENCE_SCHEMA_VERSION;
use crate::evidence::{self, ArtifactRecord, EvidenceInput};
use rhetsim_core::digest::sha256_prefixed;
use serde_json::Value;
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

    /// Final evidence document path.
    pub fn evidence_path(&self) -> PathBuf {
        self.root.join("evidence.json")
    }

    /// Canonical timeline path.
    pub fn timeline_path(&self) -> PathBuf {
        self.root.join("timeline.jsonl")
    }

    /// Metrics bundle path.
    pub fn metrics_path(&self) -> PathBuf {
        self.root.join("metrics.json")
    }

    /// Checker bundle path.
    pub fn checker_path(&self) -> PathBuf {
        self.root.join("checker.json")
    }

    /// Human-readable report path.
    pub fn report_path(&self) -> PathBuf {
        self.root.join("report.md")
    }

    /// Legacy skeleton evidence directory.
    pub fn evidence_dir(&self) -> PathBuf {
        self.root.join("evidence")
    }

    /// Legacy skeleton timeline directory.
    pub fn timeline_dir(&self) -> PathBuf {
        self.root.join("timeline")
    }

    /// Legacy skeleton evidence path (`evidence/evidence.json`).
    pub fn legacy_evidence_path(&self) -> PathBuf {
        self.evidence_dir().join("evidence.json")
    }

    /// Create the run directory and its log directory.
    pub fn ensure(&self) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        fs::create_dir_all(self.logs_dir())
    }

    /// Atomically write `metrics.json`.
    pub(crate) fn write_metrics(&self, text: &str) -> io::Result<PathBuf> {
        self.ensure()?;
        let path = self.metrics_path();
        write_atomic(&path, text.as_bytes())?;
        Ok(path)
    }

    /// Atomically write `checker.json`.
    pub(crate) fn write_checker(&self, text: &str) -> io::Result<PathBuf> {
        self.ensure()?;
        let path = self.checker_path();
        write_atomic(&path, text.as_bytes())?;
        Ok(path)
    }

    /// Atomically write `timeline.jsonl`.
    pub(crate) fn write_timeline(&self, text: &str) -> io::Result<PathBuf> {
        self.ensure()?;
        let path = self.timeline_path();
        write_atomic(&path, text.as_bytes())?;
        Ok(path)
    }

    /// Write the deterministic report and evidence bundle atomically.
    pub(crate) fn write_evidence_bundle(&self, input: &EvidenceInput<'_>) -> io::Result<PathBuf> {
        self.ensure()?;
        let mut artifacts = self.collect_artifacts()?;
        let report = evidence::report_markdown(input, &artifacts);
        let report_path = self.report_path();
        write_atomic(&report_path, report.as_bytes())?;
        artifacts.push(ArtifactRecord {
            path: "report.md".to_string(),
            bytes: report.len() as u64,
            sha256: sha256_prefixed(report.as_bytes()),
            observed: None,
        });
        artifacts.sort_by(|left, right| left.path.cmp(&right.path));
        let document = evidence::evidence_json(input, &artifacts).map_err(io::Error::other)?;
        let evidence_path = self.evidence_path();
        write_atomic(&evidence_path, document.as_bytes())?;
        Ok(evidence_path)
    }

    /// Read the active evidence document, falling back to the legacy path.
    ///
    /// Returns the resolved path and parsed JSON contents when a bundle
    /// exists.
    pub fn read_evidence_document(&self) -> io::Result<Option<(PathBuf, Value)>> {
        let path = if self.evidence_path().is_file() {
            self.evidence_path()
        } else if self.legacy_evidence_path().is_file() {
            self.legacy_evidence_path()
        } else {
            return Ok(None);
        };
        let text = fs::read_to_string(&path)?;
        let value: Value = serde_json::from_str(&text).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("parse evidence '{}': {error}", path.display()),
            )
        })?;
        Ok(Some((path, value)))
    }

    fn collect_artifacts(&self) -> io::Result<Vec<ArtifactRecord>> {
        let mut files = Vec::new();
        collect_files(&self.root, &self.root, &mut files)?;
        files.sort();
        let mut artifacts = Vec::with_capacity(files.len());
        for path in files {
            let relative = path
                .strip_prefix(&self.root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&path)?;
            if relative == "timeline.jsonl" {
                if let Some((canonical_bytes, canonical_sha256)) =
                    canonical_timeline_artifact(&bytes)
                {
                    artifacts.push(ArtifactRecord {
                        path: relative,
                        bytes: canonical_bytes,
                        sha256: canonical_sha256,
                        observed: Some((bytes.len() as u64, sha256_prefixed(&bytes))),
                    });
                    continue;
                }
            }
            if relative == "metrics.json" {
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    if crate::metrics::has_observed_samples(&value) {
                        if let Some((canonical_bytes, canonical_sha256)) =
                            crate::metrics::canonical_artifact_bytes(&value)
                        {
                            artifacts.push(ArtifactRecord {
                                path: relative,
                                bytes: canonical_bytes,
                                sha256: canonical_sha256,
                                observed: Some((bytes.len() as u64, sha256_prefixed(&bytes))),
                            });
                            continue;
                        }
                    }
                }
            }
            artifacts.push(ArtifactRecord {
                path: relative,
                bytes: bytes.len() as u64,
                sha256: sha256_prefixed(&bytes),
                observed: None,
            });
        }
        Ok(artifacts)
    }
}

fn canonical_timeline_artifact(bytes: &[u8]) -> Option<(u64, String)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    let header: Value = serde_json::from_str(lines.next()?).ok()?;
    let seed = header.get("seed")?.as_u64()?;
    let mut material = format!("seed={seed}\n");
    let mut observed = false;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line).ok()?;
        if value
            .get("observed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            observed = true;
            continue;
        }
        material.push_str(line);
        material.push('\n');
    }
    if !observed {
        return None;
    }
    Some((material.len() as u64, sha256_prefixed(material.as_bytes())))
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            // Legacy skeleton directories are not part of the A6 bundle.
            if relative == "evidence" || relative == "timeline" {
                continue;
            }
            collect_files(root, &path, out)?;
        } else if file_type.is_file() {
            if relative == "evidence.json" || relative == "report.md" || relative.ends_with(".tmp")
            {
                continue;
            }
            out.push(path);
        }
    }
    Ok(())
}

fn temp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = temp_path(path);
    let result = (|| -> io::Result<()> {
        {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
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
    fn run_dir_layout_uses_top_level_bundle_paths() {
        let root = std::env::temp_dir().join(format!(
            "rhetsim-control-run-dir-{}-{}",
            std::process::id(),
            line!()
        ));
        let run_dir = RunDir::new(&root);
        run_dir.ensure().unwrap();
        assert!(run_dir.logs_dir().is_dir());
        assert_eq!(run_dir.evidence_path(), root.join("evidence.json"));
        assert_eq!(run_dir.timeline_path(), root.join("timeline.jsonl"));
        assert_eq!(run_dir.metrics_path(), root.join("metrics.json"));
        assert_eq!(run_dir.checker_path(), root.join("checker.json"));
        assert_eq!(run_dir.report_path(), root.join("report.md"));
        assert!(!run_dir.evidence_path().exists());
        assert!(!run_dir.timeline_dir().exists());
        assert!(!run_dir.evidence_dir().exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_evidence_path_is_readable_as_fallback() {
        let root = std::env::temp_dir().join(format!(
            "rhetsim-control-run-dir-legacy-{}-{}",
            std::process::id(),
            line!()
        ));
        let run_dir = RunDir::new(&root);
        fs::create_dir_all(run_dir.evidence_dir()).unwrap();
        fs::write(
            run_dir.legacy_evidence_path(),
            r#"{"schema_version":1,"complete":false}"#,
        )
        .unwrap();
        let (path, value) = run_dir
            .read_evidence_document()
            .unwrap()
            .expect("legacy evidence");
        assert_eq!(path, run_dir.legacy_evidence_path());
        assert_eq!(value["complete"], Value::Bool(false));
        fs::write(
            run_dir.evidence_path(),
            r#"{"schema_version":1,"complete":true}"#,
        )
        .unwrap();
        let (path, value) = run_dir
            .read_evidence_document()
            .unwrap()
            .expect("top-level evidence");
        assert_eq!(path, run_dir.evidence_path());
        assert_eq!(value["complete"], Value::Bool(true));
        fs::remove_dir_all(root).unwrap();
    }
}
