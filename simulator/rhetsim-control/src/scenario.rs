//! Scenario source (`CP-SC1`): a manifest with optional demo/run metadata.
//!
//! A scenario file is a regular author/layered/expanded manifest TOML file
//! plus an optional `[scenario]` table. The manifest stays the single source
//! for topology and boot assets; `[scenario]` carries user-facing metadata and
//! default execution options.
//!
//! ```toml
//! name = "demo"
//! [[units]]
//! id = "uart0"
//! kind = "rhetsim-io-uart"
//!
//! [scenario]
//! schema_version = 1
//! description = "minimal demo"
//! markers = ["RHETSIM_INIT_OK"]
//! ips = ["acme-timer@1.2.0"]
//!
//! [scenario.run]
//! run_time_ns = 1000
//! quantum_ns = 100
//! max_reboots = 0
//! ```
//!
//! `markers` are exact console-line checkpoints (CRLF stripped, first match
//! only); see `docs/architecture/platform-model.md`. `ips` locks external IP
//! package versions (`name@version`) that must be startup-loaded via `--ip`;
//! actual loaded versions/digests are recorded in evidence `ips`.

use crate::request::ResolvedSource;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_manifest::ManifestDocument;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Current scenario metadata schema version.
pub const SCENARIO_SCHEMA_VERSION: u32 = 1;

fn default_schema_version() -> u32 {
    SCENARIO_SCHEMA_VERSION
}

/// Default execution options declared by a scenario.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioRunDefaults {
    /// Default simulated duration in nanoseconds for platform sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_time_ns: Option<u64>,
    /// Default scheduler quantum in nanoseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantum_ns: Option<u64>,
    /// Default guest reboot budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_reboots: Option<u64>,
}

/// Scenario metadata carried by the optional `[scenario]` table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioMeta {
    /// Scenario metadata schema version (currently 1).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Human-readable scenario description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Expected guest console markers (demo/evidence metadata).
    ///
    /// Each entry is matched as an exact console line after stripping the
    /// trailing `\r`/`\n`; the first match records one canonical `boot.marker`
    /// event. Markers are checkpoints, not stop conditions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<String>,
    /// Required external IP package versions as `name@version`.
    ///
    /// v1 startup must load each package through `--ip name@version`; the run
    /// fails before realization when a required version is absent. Evidence
    /// `ips.loaded` records the actual loaded name/version/digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ips: Vec<String>,
    /// Default run options; CLI overrides win.
    #[serde(default)]
    pub run: ScenarioRunDefaults,
}

impl Default for ScenarioMeta {
    fn default() -> Self {
        Self {
            schema_version: SCENARIO_SCHEMA_VERSION,
            description: None,
            markers: Vec::new(),
            ips: Vec::new(),
            run: ScenarioRunDefaults::default(),
        }
    }
}

impl ScenarioMeta {
    fn validate(self) -> RhetResult<Self> {
        if self.schema_version != SCENARIO_SCHEMA_VERSION {
            return Err(RhetError::InvalidConfig(format!(
                "unsupported scenario schema_version {} (expected {})",
                self.schema_version, SCENARIO_SCHEMA_VERSION
            )));
        }
        if self.run.quantum_ns == Some(0) {
            return Err(RhetError::InvalidConfig(
                "scenario run quantum_ns must be greater than 0".to_string(),
            ));
        }
        let mut seen_markers = std::collections::BTreeSet::new();
        for marker in &self.markers {
            if marker.is_empty() {
                return Err(RhetError::InvalidConfig(
                    "scenario marker must not be empty".to_string(),
                ));
            }
            if marker.contains('\n') || marker.contains('\r') {
                return Err(RhetError::InvalidConfig(format!(
                    "scenario marker '{marker}' must be a single line"
                )));
            }
            if !seen_markers.insert(marker.as_str()) {
                return Err(RhetError::InvalidConfig(format!(
                    "scenario marker '{marker}' is declared more than once"
                )));
            }
        }
        let mut seen_ips = std::collections::BTreeSet::new();
        for spec in &self.ips {
            let Some((name, version)) = spec.split_once('@') else {
                return Err(RhetError::InvalidConfig(format!(
                    "scenario IP reference '{spec}' must have the form name@version"
                )));
            };
            if name.is_empty()
                || version.is_empty()
                || version.contains('@')
                || spec.chars().any(char::is_whitespace)
            {
                return Err(RhetError::InvalidConfig(format!(
                    "scenario IP reference '{spec}' must have the form name@version"
                )));
            }
            if !seen_ips.insert(spec.as_str()) {
                return Err(RhetError::InvalidConfig(format!(
                    "scenario IP reference '{spec}' is declared more than once"
                )));
            }
        }
        Ok(self)
    }
}

/// Scenario source resolution and loading.
pub struct ScenarioProvider;

impl ScenarioProvider {
    /// Resolve a CLI scenario argument to a file path.
    ///
    /// Arguments containing a path separator or an extension are paths. A
    /// bare name is looked up in `RHETSIM_SCENARIOS` (colon-separated
    /// directories), `./scenarios/<name>.toml`, `./scenarios/<name>`, and
    /// `./<name>.toml`.
    pub fn resolve_path(arg: &str) -> Result<PathBuf, String> {
        if arg.trim().is_empty() {
            return Err("empty scenario name".to_string());
        }
        let input = Path::new(arg);
        let looks_like_path = input.is_absolute()
            || arg.contains('/')
            || arg.contains('\\')
            || input.extension().is_some();
        if looks_like_path {
            if input.is_file() {
                return Ok(input.to_path_buf());
            }
            return Err(format!("scenario file not found: {arg}"));
        }
        if input.is_file() {
            return Ok(input.to_path_buf());
        }
        let mut searched = Vec::new();
        let mut directories = Vec::new();
        if let Some(paths) = std::env::var_os(rhetsim_core::diag::env::SCENARIOS) {
            directories.extend(std::env::split_paths(&paths));
        }
        directories.push(PathBuf::from("scenarios"));
        directories.push(PathBuf::from("."));
        for directory in directories {
            for candidate in [directory.join(format!("{arg}.toml")), directory.join(arg)] {
                if candidate.is_file() {
                    return Ok(candidate);
                }
                searched.push(candidate.display().to_string());
            }
        }
        Err(format!(
            "scenario '{arg}' not found (searched: {}); pass a scenario path or set RHETSIM_SCENARIOS",
            searched.join(", ")
        ))
    }

    /// Parse the optional `[scenario]` metadata from scenario TOML text.
    pub fn parse_meta(source: &str) -> RhetResult<ScenarioMeta> {
        let value: toml::Value =
            toml::from_str(source).map_err(|error| RhetError::InvalidConfig(error.to_string()))?;
        match value.get("scenario") {
            None => Ok(ScenarioMeta::default()),
            Some(table) => table
                .clone()
                .try_into::<ScenarioMeta>()
                .map_err(|error: toml::de::Error| RhetError::InvalidConfig(error.to_string()))?
                .validate(),
        }
    }

    /// Load a scenario file into a resolved manifest source.
    pub fn load(path: &Path) -> RhetResult<ResolvedSource> {
        let toml_source = match path.extension().and_then(|ext| ext.to_str()) {
            Some("toml") | None => Some(std::fs::read_to_string(path)?),
            _ => None,
        };
        let meta = match &toml_source {
            Some(source) => Self::parse_meta(source)?,
            None => ScenarioMeta::default(),
        };
        let document: ManifestDocument = match &toml_source {
            Some(source) => {
                let mut value: toml::Value = toml::from_str(source)
                    .map_err(|error| RhetError::InvalidConfig(error.to_string()))?;
                let is_expanded =
                    value.get("schema_version").is_some() || value.get("domains").is_some();
                if is_expanded {
                    // ExpandedManifest denies unknown fields; strip scenario metadata
                    // and load from the in-memory TOML string (expanded manifests do
                    // not resolve sibling layer files).
                    if let Some(table) = value.as_table_mut() {
                        table.remove("scenario");
                    }
                    let stripped = toml::to_string(&value)
                        .map_err(|error| RhetError::InvalidConfig(error.to_string()))?;
                    rhetsim_manifest::loader::load_document_from_str(&stripped)?.document
                } else {
                    rhetsim_manifest::loader::load_document_from_file(path)?.document
                }
            }
            None => rhetsim_manifest::loader::load_document_from_file(path)?.document,
        };
        let manifest_dir = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Ok(ResolvedSource {
            document,
            manifest_dir,
            scenario: Some(meta),
            boot_dtb: None,
        })
    }
}
