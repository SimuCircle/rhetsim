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
use rhetsim_core::error::{OmniError, OmniResult};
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
    fn validate(self) -> OmniResult<Self> {
        if self.schema_version != SCENARIO_SCHEMA_VERSION {
            return Err(OmniError::InvalidConfig(format!(
                "unsupported scenario schema_version {} (expected {})",
                self.schema_version, SCENARIO_SCHEMA_VERSION
            )));
        }
        let mut seen_markers = std::collections::BTreeSet::new();
        for marker in &self.markers {
            if marker.is_empty() {
                return Err(OmniError::InvalidConfig(
                    "scenario marker must not be empty".to_string(),
                ));
            }
            if marker.contains('\n') || marker.contains('\r') {
                return Err(OmniError::InvalidConfig(format!(
                    "scenario marker '{marker}' must be a single line"
                )));
            }
            if !seen_markers.insert(marker.as_str()) {
                return Err(OmniError::InvalidConfig(format!(
                    "scenario marker '{marker}' is declared more than once"
                )));
            }
        }
        let mut seen_ips = std::collections::BTreeSet::new();
        for spec in &self.ips {
            let Some((name, version)) = spec.split_once('@') else {
                return Err(OmniError::InvalidConfig(format!(
                    "scenario IP reference '{spec}' must have the form name@version"
                )));
            };
            if name.is_empty()
                || version.is_empty()
                || version.contains('@')
                || spec.chars().any(char::is_whitespace)
            {
                return Err(OmniError::InvalidConfig(format!(
                    "scenario IP reference '{spec}' must have the form name@version"
                )));
            }
            if !seen_ips.insert(spec.as_str()) {
                return Err(OmniError::InvalidConfig(format!(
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
        if let Some(paths) = std::env::var_os("RHETSIM_SCENARIOS") {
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
    pub fn parse_meta(source: &str) -> OmniResult<ScenarioMeta> {
        let value: toml::Value =
            toml::from_str(source).map_err(|error| OmniError::InvalidConfig(error.to_string()))?;
        match value.get("scenario") {
            None => Ok(ScenarioMeta::default()),
            Some(table) => table
                .clone()
                .try_into::<ScenarioMeta>()
                .map_err(|error: toml::de::Error| OmniError::InvalidConfig(error.to_string()))?
                .validate(),
        }
    }

    /// Load a scenario file into a resolved manifest source.
    pub fn load(path: &Path) -> OmniResult<ResolvedSource> {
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
                    .map_err(|error| OmniError::InvalidConfig(error.to_string()))?;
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
                        .map_err(|error| OmniError::InvalidConfig(error.to_string()))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rhetsim-scenario-{label}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn scenario_text(extra: &str) -> String {
        format!(
            r#"name = "scenario-test"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

{extra}
"#
        )
    }

    #[test]
    fn parses_metadata_and_defaults() {
        let meta = ScenarioProvider::parse_meta(&scenario_text(
            r#"[scenario]
schema_version = 1
description = "demo scenario"
markers = ["RHETSIM_INIT_OK", "DEMO_DONE"]
ips = ["acme-timer@1.2.0", "acme-uart@2.0.1"]

[scenario.run]
run_time_ns = 123456
quantum_ns = 1000
max_reboots = 2
"#,
        ))
        .unwrap();
        assert_eq!(meta.schema_version, SCENARIO_SCHEMA_VERSION);
        assert_eq!(meta.description.as_deref(), Some("demo scenario"));
        assert_eq!(meta.markers, vec!["RHETSIM_INIT_OK", "DEMO_DONE"]);
        assert_eq!(meta.ips, vec!["acme-timer@1.2.0", "acme-uart@2.0.1"]);
        assert_eq!(meta.run.run_time_ns, Some(123456));
        assert_eq!(meta.run.quantum_ns, Some(1000));
        assert_eq!(meta.run.max_reboots, Some(2));

        let default = ScenarioProvider::parse_meta(&scenario_text("")).unwrap();
        assert_eq!(default, ScenarioMeta::default());
        assert_eq!(default.schema_version, 1);
        assert!(default.run.run_time_ns.is_none());
    }

    #[test]
    fn rejects_unknown_metadata_and_schema_versions() {
        let unknown = ScenarioProvider::parse_meta(&scenario_text(
            r#"[scenario]
description = "demo"
unexpected = true
"#,
        ))
        .expect_err("unknown field");
        assert!(unknown.to_string().contains("unexpected"), "{unknown}");

        let version =
            ScenarioProvider::parse_meta(&scenario_text("[scenario]\nschema_version = 2\n"))
                .expect_err("schema version");
        assert!(version.to_string().contains("schema_version"), "{version}");

        for (extra, expected) in [
            ("[scenario]\nmarkers = [\"\"]\n", "marker must not be empty"),
            (
                "[scenario]\nmarkers = [\"A\", \"A\"]\n",
                "declared more than once",
            ),
            (
                "[scenario]\nmarkers = [\"A\\nB\"]\n",
                "must be a single line",
            ),
            (
                "[scenario]\nips = [\"acme-timer\"]\n",
                "must have the form name@version",
            ),
            (
                "[scenario]\nips = [\"acme-timer@\"]\n",
                "must have the form name@version",
            ),
            (
                "[scenario]\nips = [\"acme-timer@1.0@2\"]\n",
                "must have the form name@version",
            ),
            (
                "[scenario]\nips = [\"acme-timer@1.0\", \"acme-timer@1.0\"]\n",
                "declared more than once",
            ),
        ] {
            let error = ScenarioProvider::parse_meta(&scenario_text(extra))
                .expect_err("invalid scenario metadata");
            assert!(error.to_string().contains(expected), "{extra:?}: {error}");
        }
    }

    #[test]
    fn loads_manifest_with_scenario_metadata_and_asset_dir() {
        let dir = temp_dir("load");
        let path = dir.join("demo.toml");
        std::fs::write(&path, scenario_text("[scenario]\ndescription = \"demo\"\n")).unwrap();
        let resolved = ScenarioProvider::load(&path).unwrap();
        assert_eq!(resolved.document.name(), "scenario-test");
        assert_eq!(resolved.manifest_dir, dir);
        let meta = resolved.scenario.expect("scenario metadata");
        assert_eq!(meta.description.as_deref(), Some("demo"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn loads_layered_and_expanded_documents_with_metadata() {
        let dir = temp_dir("layered");
        std::fs::write(
            dir.join("machine.toml"),
            "name = \"layered-demo\"\nboard = \"board.toml\"\n[scenario]\ndescription = \"layered\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("board.toml"),
            "name = \"board\"\nsoc = \"soc.toml\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("soc.toml"),
            "name = \"soc\"\n[[units]]\nid = \"dram0\"\nkind = \"rhetsim-mem-dram\"\n[units.config]\nbase = 2147483648\nsize = 1048576\n",
        )
        .unwrap();
        let layered = ScenarioProvider::load(&dir.join("machine.toml")).unwrap();
        assert_eq!(layered.document.name(), "layered-demo");
        assert_eq!(
            layered.scenario.unwrap().description.as_deref(),
            Some("layered")
        );

        let expanded_path = dir.join("expanded.toml");
        std::fs::write(
            &expanded_path,
            "schema_version = 2\nname = \"expanded-demo\"\n[[domains]]\nid = \"root\"\n[scenario]\ndescription = \"expanded\"\n",
        )
        .unwrap();
        let expanded = ScenarioProvider::load(&expanded_path).unwrap();
        assert_eq!(expanded.document.name(), "expanded-demo");
        assert_eq!(
            expanded.scenario.unwrap().description.as_deref(),
            Some("expanded")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resolves_explicit_paths_and_bare_names() {
        let dir = temp_dir("resolve");
        let scenario_dir = dir.join("scenarios");
        std::fs::create_dir_all(&scenario_dir).unwrap();
        let path = scenario_dir.join("demo.toml");
        std::fs::write(&path, scenario_text("")).unwrap();

        assert_eq!(
            ScenarioProvider::resolve_path(path.to_str().unwrap()).unwrap(),
            path
        );
        let missing = ScenarioProvider::resolve_path("missing-scenario").expect_err("missing");
        assert!(missing.contains("missing-scenario"), "{missing}");
        let missing_path =
            ScenarioProvider::resolve_path("missing/file.toml").expect_err("missing path");
        assert!(missing_path.contains("not found"), "{missing_path}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
