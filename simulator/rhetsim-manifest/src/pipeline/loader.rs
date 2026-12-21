//! Loader — manifest parsing, layered composition and validation.

use crate::diagnostics::SourceIndex;
use crate::expanded::ExpandedManifest;
use crate::expander::Expander;
use crate::layers;
use crate::manifest::{BootDesc, Manifest};
use crate::validator::{ValidationReport, Validator};
use rhetsim_core::error::{RhetError, RhetResult};
use std::path::Path;

/// A manifest document as loaded from disk or a string.
#[derive(Debug, Clone)]
pub enum ManifestDocument {
    /// L0/L1 author manifest (flat or layered).
    Author(Manifest),
    /// L2 expanded v2 manifest with an explicit domain tree.
    Expanded(ExpandedManifest),
}

impl ManifestDocument {
    /// Platform name.
    pub fn name(&self) -> &str {
        match self {
            Self::Author(manifest) => &manifest.name,
            Self::Expanded(manifest) => &manifest.name,
        }
    }

    /// Effective boot description.
    pub fn boot(&self) -> Option<&BootDesc> {
        match self {
            Self::Author(manifest) => Some(&manifest.boot),
            Self::Expanded(manifest) => manifest.root_boot(),
        }
    }

    /// Expand an author manifest; pass an expanded manifest through.
    pub fn to_expanded(&self) -> RhetResult<ExpandedManifest> {
        match self {
            Self::Author(manifest) => Expander::new().expand(manifest),
            Self::Expanded(manifest) => Ok(manifest.clone()),
        }
    }

    /// Expand an author manifest (including composites) or pass an expanded
    /// manifest through with composite expansion applied.
    pub fn to_expanded_with_catalog(
        &self,
        catalog: &rhetsim_kit::ComponentCatalog,
    ) -> RhetResult<ExpandedManifest> {
        match self {
            Self::Author(manifest) => Expander::new().expand_with_catalog(manifest, catalog),
            Self::Expanded(manifest) => crate::composite::expand_composites(manifest, catalog),
        }
    }

    /// Author-manifest view, if this is an author document.
    pub fn as_author(&self) -> Option<&Manifest> {
        match self {
            Self::Author(manifest) => Some(manifest),
            Self::Expanded(_) => None,
        }
    }

    /// Expanded-manifest view, if this is an expanded document.
    pub fn as_expanded(&self) -> Option<&ExpandedManifest> {
        match self {
            Self::Author(_) => None,
            Self::Expanded(manifest) => Some(manifest),
        }
    }
}

/// A loaded document plus any validation warnings.
#[derive(Debug, Clone)]
pub struct LoadedDocument {
    /// Parsed document.
    pub document: ManifestDocument,
    /// Validation warnings (errors are returned as `Err`).
    pub report: ValidationReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DocumentKind {
    Author,
    Layered,
    Expanded,
}

fn classify_toml(value: &toml::Value) -> RhetResult<DocumentKind> {
    let expanded = value.get("schema_version").is_some() || value.get("domains").is_some();
    let layered = layers::is_layered_toml(value);
    if expanded && layered {
        return Err(RhetError::InvalidConfig(
            "manifest mixes expanded top-level keys (schema_version/domains) with layered keys (soc/board/devices/arch)"
                .into(),
        ));
    }
    if expanded {
        if value.get("units").is_some() || value.get("templates").is_some() {
            return Err(RhetError::InvalidConfig(
                "expanded manifests declare units inside [[domains]], not at the top level".into(),
            ));
        }
        return Ok(DocumentKind::Expanded);
    }
    if value.get("boundaries").is_some() {
        return Err(RhetError::InvalidConfig(
            "boundaries require an expanded v2 manifest (schema_version = 2 with [[domains]])"
                .into(),
        ));
    }
    if value.get("power_grants").is_some() {
        return Err(RhetError::InvalidConfig(
            "power_grants require an expanded v2 manifest (schema_version = 2 with [[domains]])"
                .into(),
        ));
    }
    if layered {
        return Ok(DocumentKind::Layered);
    }
    Ok(DocumentKind::Author)
}

fn classify_json(value: &serde_json::Value) -> RhetResult<DocumentKind> {
    let expanded = value.get("schema_version").is_some() || value.get("domains").is_some();
    let layered = value.get("soc").is_some()
        || value.get("board").is_some()
        || value.get("devices").is_some()
        || value.get("arch").is_some();
    if expanded && layered {
        return Err(RhetError::InvalidConfig(
            "manifest mixes expanded top-level keys (schema_version/domains) with layered keys (soc/board/devices/arch)"
                .into(),
        ));
    }
    if layered {
        return Err(RhetError::InvalidConfig(
            "layered manifests must be TOML documents".into(),
        ));
    }
    if expanded {
        if value.get("units").is_some() || value.get("templates").is_some() {
            return Err(RhetError::InvalidConfig(
                "expanded manifests declare units inside domains, not at the top level".into(),
            ));
        }
        return Ok(DocumentKind::Expanded);
    }
    if value.get("boundaries").is_some() {
        return Err(RhetError::InvalidConfig(
            "boundaries require an expanded v2 manifest (schema_version = 2 with domains)".into(),
        ));
    }
    if value.get("power_grants").is_some() {
        return Err(RhetError::InvalidConfig(
            "power_grants require an expanded v2 manifest (schema_version = 2 with domains)".into(),
        ));
    }
    Ok(DocumentKind::Author)
}

fn parse_expanded_toml(content: &str) -> RhetResult<ExpandedManifest> {
    let manifest: ExpandedManifest =
        toml::from_str(content).map_err(|error| RhetError::InvalidConfig(error.to_string()))?;
    Ok(manifest)
}

fn parse_expanded_json(content: &str) -> RhetResult<ExpandedManifest> {
    serde_json::from_str(content).map_err(|error| RhetError::InvalidConfig(error.to_string()))
}

fn expand_toml_document(
    content: &str,
    kind: DocumentKind,
) -> RhetResult<(ManifestDocument, ValidationReport)> {
    let validator = Validator::new();
    match kind {
        DocumentKind::Expanded => {
            let manifest = parse_expanded_toml(content)?;
            let report = validator.validate_expanded(&manifest)?;
            Ok((ManifestDocument::Expanded(manifest), report))
        }
        DocumentKind::Layered => Err(RhetError::InvalidConfig(
            "layered manifests reference files and must be loaded from a path".into(),
        )),
        DocumentKind::Author => {
            let manifest: Manifest = toml::from_str(content)
                .map_err(|error| RhetError::InvalidConfig(error.to_string()))?;
            let report = validator.validate(&manifest)?;
            Ok((ManifestDocument::Author(manifest), report))
        }
    }
}

fn expand_json_document(
    content: &str,
    kind: DocumentKind,
) -> RhetResult<(ManifestDocument, ValidationReport)> {
    let validator = Validator::new();
    match kind {
        DocumentKind::Expanded => {
            let manifest = parse_expanded_json(content)?;
            let report = validator.validate_expanded(&manifest)?;
            Ok((ManifestDocument::Expanded(manifest), report))
        }
        DocumentKind::Layered => Err(RhetError::InvalidConfig(
            "layered manifests reference files and must be TOML loaded from a path".into(),
        )),
        DocumentKind::Author => {
            let manifest = from_json(content)?;
            let report = validator.validate(&manifest)?;
            Ok((ManifestDocument::Author(manifest), report))
        }
    }
}

fn ensure_document_valid(
    report: ValidationReport,
    document: ManifestDocument,
) -> RhetResult<LoadedDocument> {
    if report.is_ok() {
        Ok(LoadedDocument { document, report })
    } else {
        Err(RhetError::InvalidConfig(report.errors.join("; ")))
    }
}

/// Load an author or expanded manifest document from a file.
pub fn load_document_from_file(path: &Path) -> RhetResult<LoadedDocument> {
    let content = std::fs::read_to_string(path)?;
    let validator = Validator::new();
    let mut sources = SourceIndex::new();
    sources.push(path.display().to_string(), &content);
    match path.extension().and_then(|e| e.to_str()) {
        Some("json") => {
            let value: serde_json::Value = serde_json::from_str(&content).map_err(|error| {
                sources.annotate_error(RhetError::InvalidConfig(error.to_string()))
            })?;
            let kind = classify_json(&value).map_err(|error| sources.annotate_error(error))?;
            let (document, mut report) = expand_json_document(&content, kind)
                .map_err(|error| sources.annotate_error(error))?;
            sources.annotate_report(&mut report);
            ensure_document_valid(report, document)
        }
        Some("toml") | None => {
            let value: toml::Value = toml::from_str(&content).map_err(|error| {
                sources.annotate_error(RhetError::InvalidConfig(error.to_string()))
            })?;
            let kind = classify_toml(&value).map_err(|error| sources.annotate_error(error))?;
            if kind == DocumentKind::Layered {
                let resolved = layers::load_layered(path)?;
                let mut report = validator.validate_layered(&resolved)?;
                resolved.sources.annotate_report(&mut report);
                return ensure_document_valid(report, ManifestDocument::Author(resolved.manifest));
            }
            let (document, mut report) = expand_toml_document(&content, kind)
                .map_err(|error| sources.annotate_error(error))?;
            sources.annotate_report(&mut report);
            ensure_document_valid(report, document)
        }
        Some(ext) => Err(RhetError::InvalidConfig(format!(
            "{}: unsupported manifest format: .{ext}",
            path.display()
        ))),
    }
}

/// Load an author or expanded manifest document from a string.
pub fn load_document_from_str(s: &str) -> RhetResult<LoadedDocument> {
    let mut sources = SourceIndex::new();
    sources.push("<manifest>", s);
    match toml::from_str::<toml::Value>(s) {
        Ok(value) => {
            let kind = classify_toml(&value).map_err(|error| sources.annotate_error(error))?;
            if kind == DocumentKind::Layered {
                let validator = Validator::new();
                let resolved = layers::load_layered_from_str(s)?;
                let mut report = validator.validate_layered(&resolved)?;
                resolved.sources.annotate_report(&mut report);
                return ensure_document_valid(report, ManifestDocument::Author(resolved.manifest));
            }
            let (document, mut report) =
                expand_toml_document(s, kind).map_err(|error| sources.annotate_error(error))?;
            sources.annotate_report(&mut report);
            ensure_document_valid(report, document)
        }
        Err(toml_error) => match serde_json::from_str::<serde_json::Value>(s) {
            Ok(value) => {
                let kind = classify_json(&value).map_err(|error| sources.annotate_error(error))?;
                let (document, mut report) =
                    expand_json_document(s, kind).map_err(|error| sources.annotate_error(error))?;
                sources.annotate_report(&mut report);
                ensure_document_valid(report, document)
            }
            Err(json_error) => Err(RhetError::InvalidConfig(format!(
                "not a TOML or JSON manifest: TOML: {toml_error}; JSON: {json_error}"
            ))),
        },
    }
}

/// Load a flat manifest or resolve a layered machine composition.
///
/// Expanded v2 documents must be loaded with [`load_document_from_file`].
pub fn load_from_file(path: &Path) -> RhetResult<Manifest> {
    load_from_file_with_report(path).map(|(manifest, _)| manifest)
}

/// Like [`load_from_file`], but also returns validation warnings.
pub fn load_from_file_with_report(path: &Path) -> RhetResult<(Manifest, ValidationReport)> {
    let loaded = load_document_from_file(path)?;
    match loaded.document {
        ManifestDocument::Author(manifest) => Ok((manifest, loaded.report)),
        ManifestDocument::Expanded(_) => Err(RhetError::InvalidConfig(
            "expanded v2 manifest must be loaded with load_document_from_file".into(),
        )),
    }
}

/// Parse an in-memory flat author manifest. Layered compositions reference
/// files and therefore require [`load_from_file`]; expanded v2 documents
/// require [`load_document_from_str`].
pub fn load_from_str(s: &str) -> RhetResult<Manifest> {
    let loaded = load_document_from_str(s)?;
    match loaded.document {
        ManifestDocument::Author(manifest) => Ok(manifest),
        ManifestDocument::Expanded(_) => Err(RhetError::InvalidConfig(
            "expanded v2 manifest must be loaded with load_document_from_str".into(),
        )),
    }
}

pub fn from_json(s: &str) -> RhetResult<Manifest> {
    serde_json::from_str(s).map_err(|e| RhetError::InvalidConfig(e.to_string()))
}

pub fn to_json(m: &Manifest) -> RhetResult<String> {
    serde_json::to_string_pretty(m).map_err(|e| RhetError::InvalidConfig(e.to_string()))
}

pub fn from_toml(s: &str) -> RhetResult<Manifest> {
    toml::from_str(s).map_err(|e| RhetError::InvalidConfig(e.to_string()))
}

pub fn to_toml(m: &Manifest) -> RhetResult<String> {
    toml::to_string(m).map_err(|e| RhetError::InvalidConfig(e.to_string()))
}
