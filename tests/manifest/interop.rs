//! A7.3b — external-domain and CXL/Chiplet boundary declarations.

use rhetsim_kit::{BoundaryCapabilities, BoundaryKind};
use rhetsim_manifest::{load_document_from_file, ExpandedManifest, ManifestDocument, Validator};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn reference(name: &str) -> ExpandedManifest {
    let path = repo_root()
        .join("tests/fixtures/manifests")
        .join(name)
        .join("manifest.toml");
    match load_document_from_file(&path)
        .expect("load reference manifest")
        .document
    {
        ManifestDocument::Expanded(expanded) => expanded,
        ManifestDocument::Author(_) => panic!("reference manifest must be expanded v2"),
    }
}

const BASE: &str = r#"schema_version = 2
name = "interop-bad"
[[domains]]
id = "root"
[[domains]]
id = "peer"
parent = "root"
execution = "passive"
[[boundaries]]
id = "b0"
kind = "external_domain"
owner = "platform"
[[boundaries.sides]]
domain = "root"
window_base = 0
window_size = 0
[[boundaries.sides]]
domain = "peer"
window_base = 0
window_size = 0
"#;

fn parse_expanded(text: &str) -> ExpandedManifest {
    toml::from_str(text).expect("parse expanded manifest")
}

fn validation_errors(text: &str) -> Vec<String> {
    let expanded = parse_expanded(text);
    Validator::new()
        .validate_expanded(&expanded)
        .expect("validate")
        .errors
}

#[test]
fn reference_manifests_validate_and_expose_declared_capabilities() {
    let dc3 = reference("dc3-cxl");
    let report = Validator::new().validate_expanded(&dc3).expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);
    assert!(report
        .warnings
        .iter()
        .any(|w| w.contains("declaration only in A7.3b")));
    assert_eq!(dc3.boundaries.len(), 3);
    let cxl_mem = dc3.boundary("cxl-mem0").expect("cxl-mem0");
    assert_eq!(cxl_mem.kind, BoundaryKind::Cxl);
    assert!(cxl_mem
        .capabilities()
        .contains(BoundaryCapabilities::ADDRESS_WINDOW));
    assert!(cxl_mem
        .capabilities()
        .contains(BoundaryCapabilities::COHERENCY));
    assert!(cxl_mem
        .capabilities()
        .contains(BoundaryCapabilities::DECLARATIVE_PATH));
    let cxl_dev = dc3.boundary("cxl-dev0").expect("cxl-dev0");
    assert!(!cxl_dev
        .capabilities()
        .contains(BoundaryCapabilities::COHERENCY));
    let ext = dc3.boundary("ext0").expect("ext0");
    assert_eq!(ext.kind, BoundaryKind::ExternalDomain);
    assert_eq!(ext.kind.name(), "external_domain");
    assert!(ext
        .capabilities()
        .contains(BoundaryCapabilities::ADDRESS_WINDOW));
    assert!(ext.capabilities().contains(BoundaryCapabilities::IRQ_ROUTE));
    assert!(ext
        .capabilities()
        .contains(BoundaryCapabilities::DECLARATIVE_PATH));
    let external = ext.external.as_ref().expect("external block");
    assert_eq!(external.adapter, "qemu");
    assert_eq!(external.protocol_version, 1);
    assert_eq!(external.windows.len(), 1);

    let chiplet = reference("chiplet-d2d");
    let report = Validator::new()
        .validate_expanded(&chiplet)
        .expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);
    let d2d = chiplet.boundary("d2d0").expect("d2d0");
    assert_eq!(d2d.kind, BoundaryKind::Chiplet);
    assert!(d2d
        .capabilities()
        .contains(BoundaryCapabilities::FABRIC_WINDOW));
    assert!(d2d.capabilities().contains(BoundaryCapabilities::COHERENCY));
    assert!(d2d.capabilities().contains(BoundaryCapabilities::QOS));
    let desc = d2d.chiplet.as_ref().expect("chiplet block");
    assert_eq!(desc.protocol, "ucie");
    assert_eq!(desc.links.len(), 1);

    let em2 = reference("em2-mcu-soc");
    let report = Validator::new().validate_expanded(&em2).expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);
    assert_eq!(em2.domains.len(), 2);
    let mbox = em2.boundary("mbox0").expect("mbox0");
    assert_eq!(mbox.kind, BoundaryKind::Channel);
    let noc = em2.boundary("noc0").expect("noc0");
    assert_eq!(noc.kind, BoundaryKind::FabricPort);
    assert!(noc.capabilities().contains(BoundaryCapabilities::QOS));
    let mpu = em2.boundary("mpu0").expect("mpu0");
    assert_eq!(mpu.kind, BoundaryKind::TranslationDomain);
}

#[test]
fn rejects_missing_or_invalid_external_blocks() {
    let errors = validation_errors(BASE);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("external_domain requires an external block")),
        "{errors:?}"
    );

    let unknown_adapter =
        format!("{BASE}[boundaries.external]\nadapter = \"bogus\"\nendpoint = \"stdio\"\n");
    let errors = validation_errors(&unknown_adapter);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("unknown external adapter 'bogus'")),
        "{errors:?}"
    );

    let no_endpoint = format!("{BASE}[boundaries.external]\nadapter = \"qemu\"\n");
    let errors = validation_errors(&no_endpoint);
    assert!(
        errors.iter().any(|e| e.contains("requires an endpoint")),
        "{errors:?}"
    );

    let test_double = format!("{BASE}[boundaries.external]\nadapter = \"test_double\"\n");
    let errors = validation_errors(&test_double);
    assert!(errors.is_empty(), "{errors:?}");

    let windows = format!(
        "{BASE}[boundaries.external]\nadapter = \"test_double\"\n[[boundaries.external.windows]]\nside = \"a\"\nbase = 0x1000\nsize = 0x1000\ntarget_base = 0\n[[boundaries.external.windows]]\nside = \"a\"\nbase = 0x1800\nsize = 0x1000\ntarget_base = 0\n"
    );
    let errors = validation_errors(&windows);
    assert!(
        errors.iter().any(|e| e.contains("overlaps another window")),
        "{errors:?}"
    );

    let zero = format!(
        "{BASE}[boundaries.external]\nadapter = \"test_double\"\n[[boundaries.external.windows]]\nside = \"a\"\nbase = 0x1000\nsize = 0\ntarget_base = 0\n"
    );
    let errors = validation_errors(&zero);
    assert!(errors.iter().any(|e| e.contains("zero size")), "{errors:?}");
}

fn with_boundary(kind: &str, block: &str) -> String {
    BASE.replace("kind = \"external_domain\"", &format!("kind = \"{kind}\"")) + block
}

#[test]
fn rejects_invalid_cxl_and_chiplet_blocks() {
    let missing = validation_errors(&with_boundary("cxl", ""));
    assert!(
        missing
            .iter()
            .any(|e| e.contains("cxl requires a cxl block")),
        "{missing:?}"
    );

    let no_protocol = validation_errors(&with_boundary(
        "cxl",
        "[boundaries.cxl]\nio = false\nmem = false\ncache = false\n",
    ));
    assert!(
        no_protocol
            .iter()
            .any(|e| e.contains("at least one of io, mem or cache")),
        "{no_protocol:?}"
    );

    let mem_no_hdm = validation_errors(&with_boundary("cxl", "[boundaries.cxl]\nmem = true\n"));
    assert!(
        mem_no_hdm
            .iter()
            .any(|e| e.contains("mem requires at least one hdm")),
        "{mem_no_hdm:?}"
    );

    let overlap = validation_errors(&with_boundary(
        "cxl",
        "[boundaries.cxl]\nmem = true\n[[boundaries.cxl.hdm]]\nside = \"a\"\nbase = 0x2000\nsize = 0x1000\ntarget_base = 0\n[[boundaries.cxl.hdm]]\nside = \"a\"\nbase = 0x2800\nsize = 0x1000\ntarget_base = 0\n",
    ));
    assert!(
        overlap
            .iter()
            .any(|e| e.contains("overlaps another window")),
        "{overlap:?}"
    );

    let chiplet_missing = validation_errors(&with_boundary("chiplet", ""));
    assert!(
        chiplet_missing
            .iter()
            .any(|e| e.contains("chiplet requires a chiplet block")),
        "{chiplet_missing:?}"
    );

    let chiplet_bad = validation_errors(&with_boundary(
        "chiplet",
        "[boundaries.chiplet]\nprotocol = \"\"\n",
    ));
    assert!(
        chiplet_bad
            .iter()
            .any(|e| e.contains("protocol must not be empty")),
        "{chiplet_bad:?}"
    );
    assert!(
        chiplet_bad.iter().any(|e| e.contains("at least one link")),
        "{chiplet_bad:?}"
    );

    let mismatch = validation_errors(&with_boundary(
        "cxl",
        "[boundaries.chiplet]\nprotocol = \"ucie\"\n",
    ));
    assert!(
        mismatch
            .iter()
            .any(|e| e.contains("'chiplet' block is not valid for kind 'cxl'")),
        "{mismatch:?}"
    );
}

#[test]
fn declarative_interop_boundaries_realize_as_test_doubles() {
    let text = r#"schema_version = 2
name = "interop-runtime"
[[domains]]
id = "root"
[[domains]]
id = "peer"
parent = "root"
execution = "passive"
[[boundaries]]
id = "ext0"
kind = "external_domain"
owner = "platform"
[[boundaries.sides]]
domain = "root"
window_base = 0
window_size = 0
[[boundaries.sides]]
domain = "peer"
window_base = 0
window_size = 0
[boundaries.external]
adapter = "test_double"
[[boundaries]]
id = "cxl0"
kind = "cxl"
owner = "platform"
[[boundaries.sides]]
domain = "root"
window_base = 0
window_size = 0
[[boundaries.sides]]
domain = "peer"
window_base = 0
window_size = 0
[boundaries.cxl]
io = true
mem = true
cache = true
[[boundaries.cxl.hdm]]
side = "a"
base = 0x40000000
size = 0x1000
target_base = 0
[[boundaries]]
id = "d2d0"
kind = "chiplet"
owner = "platform"
[[boundaries.sides]]
domain = "root"
window_base = 0
window_size = 0
[[boundaries.sides]]
domain = "peer"
window_base = 0
window_size = 0
[boundaries.chiplet]
protocol = "ucie"
coherency = true
[[boundaries.chiplet.links]]
side = "a"
base = 0x50000000
size = 0x1000
target_base = 0
"#;
    let expanded = parse_expanded(text);
    let catalog = rhetsim_kit::ComponentCatalog::new();
    let realizer = rhetsim_realizer::Realizer::with_catalog(Arc::new(catalog))
        .with_clock(rhetsim_kit::Clock::manual());
    let platform = realizer
        .realize_expanded(&expanded, Path::new("."))
        .expect("realize interop boundaries");
    let boundaries = platform.boundaries();
    assert_eq!(boundaries.len(), 3);
    let ext = boundaries
        .iter()
        .find(|boundary| boundary.id().as_str() == "ext0")
        .expect("ext0");
    assert_eq!(ext.kind(), BoundaryKind::ExternalDomain);
    assert!(ext
        .capabilities()
        .contains(BoundaryCapabilities::DECLARATIVE_PATH));
    let cxl = boundaries
        .iter()
        .find(|boundary| boundary.id().as_str() == "cxl0")
        .expect("cxl0");
    assert_eq!(cxl.kind(), BoundaryKind::Cxl);
    assert!(cxl.capabilities().contains(BoundaryCapabilities::COHERENCY));
    let d2d = boundaries
        .iter()
        .find(|boundary| boundary.id().as_str() == "d2d0")
        .expect("d2d0");
    assert_eq!(d2d.kind(), BoundaryKind::Chiplet);
    assert!(d2d.capabilities().contains(BoundaryCapabilities::COHERENCY));
}
