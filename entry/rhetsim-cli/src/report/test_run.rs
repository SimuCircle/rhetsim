//! Deterministic test-frontend run report (JSON + Markdown + FNV-1a64 digest).
//!
//! The report intentionally contains only execution metadata (no absolute
//! paths or host timestamps) so repeated identical runs produce the same
//! digest. A6 will extend this skeleton with SHA-256 evidence bundles.

use crate::cli::args::ParsedArgs;
use crate::cli::CliError;
use serde_json::{json, Value};
use std::fmt::Display;
use std::path::{Path, PathBuf};

/// Stable report identifier.
pub(crate) const REPORT_KIND: &str = "rhetsim-test-run";
/// Current report schema version.
pub(crate) const REPORT_SCHEMA_VERSION: u32 = 1;

/// Output paths requested by `--report-json` / `--report-md`.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReportPaths {
    pub(crate) json: Option<PathBuf>,
    pub(crate) md: Option<PathBuf>,
}

impl ReportPaths {
    /// Parse report flags from the command line.
    pub(crate) fn from_args(parsed: &ParsedArgs) -> Result<Option<Self>, CliError> {
        let json = report_path(parsed, "--report-json")?;
        let md = report_path(parsed, "--report-md")?;
        if json.is_none() && md.is_none() {
            Ok(None)
        } else {
            Ok(Some(Self { json, md }))
        }
    }
}

fn report_path(parsed: &ParsedArgs, flag: &str) -> Result<Option<PathBuf>, CliError> {
    match parsed.str(flag) {
        None => Ok(None),
        Some(value) if value.trim().is_empty() => {
            Err(CliError::usage(format!("{flag} requires a non-empty path")))
        }
        Some(value) => Ok(Some(PathBuf::from(value))),
    }
}

/// Deterministic facts collected while a test run executes.
#[derive(Clone, Debug)]
pub(crate) struct ReportContext {
    pub(crate) manifest: String,
    pub(crate) source: Option<&'static str>,
    pub(crate) route: Option<&'static str>,
    pub(crate) checker: Option<&'static str>,
    pub(crate) executed: bool,
    pub(crate) run_time_ns: Option<u64>,
    pub(crate) quantum_ns: Option<u64>,
    pub(crate) replay: Option<Value>,
}

impl ReportContext {
    /// Initialize a report context for a manifest.
    pub(crate) fn new(manifest: impl Into<String>) -> Self {
        Self {
            manifest: manifest.into(),
            source: None,
            route: None,
            checker: None,
            executed: false,
            run_time_ns: None,
            quantum_ns: None,
            replay: None,
        }
    }
}

/// Rendered report payloads with the shared canonical digest.
#[derive(Clone, Debug)]
pub(crate) struct RenderedReport {
    pub(crate) json: String,
    pub(crate) markdown: String,
}

/// Render JSON and Markdown reports for one run result.
pub(crate) fn render(
    context: &ReportContext,
    passed: bool,
    exit_code: i32,
) -> Result<RenderedReport, String> {
    let status = if exit_code == crate::cli::EXIT_SKIP_PARTIAL {
        "skipped"
    } else if passed {
        "passed"
    } else {
        "failed"
    };
    let mut body = json!({
        "report": REPORT_KIND,
        "schema_version": REPORT_SCHEMA_VERSION,
        "manifest": context.manifest,
        "source": context.source,
        "route": context.route,
        "checker": context.checker,
        "status": status,
        "exit_code": exit_code,
        "executed": context.executed,
        "run_time_ns": context.run_time_ns,
        "quantum_ns": context.quantum_ns,
    });
    if let Some(replay) = &context.replay {
        if let Some(object) = body.as_object_mut() {
            object.insert("replay".to_string(), replay.clone());
        }
    }
    let canonical =
        serde_json::to_string(&body).map_err(|error| format!("serialize report: {error}"))?;
    let digest = format!("fnv1a64:{:016x}", fnv1a64(canonical.as_bytes()));
    let mut report = body;
    if let Some(object) = report.as_object_mut() {
        object.insert("digest_alg".to_string(), json!("fnv1a64"));
        object.insert("digest".to_string(), json!(digest));
    }
    let mut json = serde_json::to_string_pretty(&report)
        .map_err(|error| format!("serialize report: {error}"))?;
    json.push('\n');
    let markdown = build_markdown(context, status, exit_code, &digest);
    Ok(RenderedReport { json, markdown })
}

/// Write the requested report files, creating parent directories as needed.
pub(crate) fn write(
    paths: &ReportPaths,
    context: &ReportContext,
    passed: bool,
    exit_code: i32,
) -> Result<RenderedReport, String> {
    let rendered = render(context, passed, exit_code)?;
    if let Some(path) = &paths.json {
        write_file(path, rendered.json.as_bytes())?;
    }
    if let Some(path) = &paths.md {
        write_file(path, rendered.markdown.as_bytes())?;
    }
    Ok(rendered)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create report directory '{}': {error}", parent.display()))?;
    }
    std::fs::write(path, bytes)
        .map_err(|error| format!("write test report '{}': {error}", path.display()))
}

fn display_optional<T: Display>(value: &Option<T>) -> String {
    value
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_else(|| "-".to_string())
}

fn build_markdown(context: &ReportContext, status: &str, exit_code: i32, digest: &str) -> String {
    let mut text = format!(
        "# RhetSim test report\n\n\
         - report: `{REPORT_KIND}`\n\
         - schema_version: {REPORT_SCHEMA_VERSION}\n\
         - manifest: `{}`\n\
         - source: {}\n\
         - route: {}\n\
         - checker: {}\n\
         - status: **{status}**\n\
         - exit_code: {exit_code}\n\
         - executed: {}\n\
         - run_time_ns: {}\n\
         - quantum_ns: {}\n\
         - digest_alg: `fnv1a64`\n\
         - digest: `{digest}`\n",
        context.manifest,
        display_optional(&context.source),
        display_optional(&context.route),
        display_optional(&context.checker),
        context.executed,
        display_optional(&context.run_time_ns),
        display_optional(&context.quantum_ns),
    );
    if let Some(replay) = &context.replay {
        text.push_str("\n## Replay\n\n");
        text.push_str(&serde_json::to_string_pretty(replay).unwrap_or_else(|_| "{}".to_string()));
        text.push('\n');
    }
    text
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> ReportContext {
        let mut context = ReportContext::new("demo");
        context.source = Some("scenario");
        context.route = Some("platform");
        context.checker = Some("off");
        context.executed = true;
        context.run_time_ns = Some(10000);
        context.quantum_ns = Some(1000000);
        context
    }

    #[test]
    fn report_is_deterministic_and_digested() {
        let rendered = render(&context(), true, 0).expect("render report");
        let payload: serde_json::Value = serde_json::from_str(&rendered.json).expect("report JSON");
        assert_eq!(payload["report"], REPORT_KIND);
        assert_eq!(payload["status"], "passed");
        assert_eq!(payload["digest_alg"], "fnv1a64");
        let digest = payload["digest"].as_str().expect("digest");
        let mut unsigned = payload.clone();
        let object = unsigned.as_object_mut().expect("object");
        object.remove("digest");
        object.remove("digest_alg");
        let canonical = serde_json::to_string(&unsigned).expect("canonical JSON");
        assert_eq!(
            digest,
            format!("fnv1a64:{:016x}", fnv1a64(canonical.as_bytes()))
        );

        let again = render(&context(), true, 0).expect("render again");
        assert_eq!(rendered.json, again.json);
        assert_eq!(rendered.markdown, again.markdown);

        let failed = render(&context(), false, 1).expect("render failed");
        let failed_payload: serde_json::Value =
            serde_json::from_str(&failed.json).expect("failed report JSON");
        let failed_digest = failed_payload["digest"].as_str().expect("digest");
        assert_ne!(digest, failed_digest);
        assert!(failed.markdown.contains("status: **failed**"));
        assert!(failed.markdown.contains(failed_digest));
    }
}
