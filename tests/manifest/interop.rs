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
[[domains.buses]]
kind = "mem"
id = "root-sys"
initiators = []
targets = []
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
    assert!(ext.capabilities().contains(BoundaryCapabilities::SYNC));
    assert!(!ext.capabilities().contains(BoundaryCapabilities::IRQ_ROUTE));
    assert!(!ext
        .capabilities()
        .contains(BoundaryCapabilities::DECLARATIVE_PATH));
    let external = ext.external.as_ref().expect("external block");
    assert_eq!(external.adapter, "qemu");
    assert_eq!(external.protocol_version, 1);
    assert_eq!(external.windows.len(), 1);
    assert!(!dc3
        .boundaries
        .iter()
        .filter_map(|boundary| boundary.external.as_ref())
        .any(|external| external.adapter == "test_double" && external.protocol_version != 1));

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
fn realizer_rejects_external_domain_without_external_block() {
    let expanded = parse_expanded(BASE);
    let realizer =
        rhetsim_realizer::Realizer::with_catalog(Arc::new(rhetsim_kit::ComponentCatalog::new()))
            .with_clock(rhetsim_kit::Clock::manual());
    let error = match realizer.realize_expanded(&expanded, Path::new(".")) {
        Ok(_) => panic!("realizer must reject external_domain without an external block"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("external_domain requires an external block"),
        "{error}"
    );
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

    let composite_owner = BASE.replace(
        "owner = \"platform\"",
        "owner = \"composite\"\nowner_unit = \"soc0\"",
    ) + "[boundaries.external]\nadapter = \"test_double\"\n";
    let errors = validation_errors(&composite_owner);
    assert!(
        errors.iter().any(|e| {
            e.contains("requires owner = 'platform'") && e.contains("composite-owned")
        }),
        "{errors:?}"
    );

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
[[domains.buses]]
kind = "mem"
id = "root-sys"
initiators = []
targets = []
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
    assert!(ext.capabilities().contains(BoundaryCapabilities::SYNC));
    assert!(!ext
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

const BASE_WITH_BUS: &str = r#"schema_version = 2
name = "interop-bus"
[[domains]]
id = "root"
[[domains.units]]
id = "sink0"
kind = "mock-irq-sink"
[[domains.buses]]
kind = "mem"
id = "root-sys"
initiators = []
targets = []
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

fn qemu_window_external(extra: &str) -> String {
    format!(
        "{BASE_WITH_BUS}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"unix:/tmp/ext.sock\"\n{extra}[[boundaries.external.windows]]\nside = \"a\"\nbase = 0x100000000\nsize = 0x1000\ntarget_base = 0x2000\n"
    )
}

#[test]
fn validates_ext1_external_protocol_and_transport_rules() {
    let valid = qemu_window_external("");
    let expanded = parse_expanded(&valid);
    let report = Validator::new()
        .validate_expanded(&expanded)
        .expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);
    assert!(
        !report
            .warnings
            .iter()
            .any(|warning| warning.contains("external adapter") && warning.contains("A7.3b")),
        "{:?}",
        report.warnings
    );

    let test_double = parse_expanded(&format!(
        "{BASE}[boundaries.external]\nadapter = \"test_double\"\nendpoint = \"inproc\"\n"
    ));
    let report = Validator::new()
        .validate_expanded(&test_double)
        .expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);
    assert!(
        !report
            .warnings
            .iter()
            .any(|warning| warning.contains("external adapter") && warning.contains("A7.3b")),
        "{:?}",
        report.warnings
    );

    let irq_valid = format!(
        "{BASE_WITH_BUS}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"unix:/tmp/ext.sock\"\n[[boundaries.external.irqs]]\nid = \"irq0\"\nline = 3\nsink = \"sink0\"\nkind = \"edge\"\n"
    );
    let errors = validation_errors(&irq_valid);
    assert!(errors.is_empty(), "{errors:?}");

    let stdio_no_command = format!(
        "{BASE_WITH_BUS}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"stdio\"\n[[boundaries.external.windows]]\nside = \"a\"\nbase = 0x100000000\nsize = 0x1000\ntarget_base = 0x2000\n"
    );
    assert!(
        validation_errors(&stdio_no_command)
            .iter()
            .any(|e| e.contains("stdio endpoint requires a command")),
        "{:?}",
        validation_errors(&stdio_no_command)
    );

    let stdio_empty_command = format!(
        "{BASE_WITH_BUS}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"stdio\"\ncommand = []\n[[boundaries.external.windows]]\nside = \"a\"\nbase = 0x100000000\nsize = 0x1000\ntarget_base = 0x2000\n"
    );
    assert!(
        validation_errors(&stdio_empty_command)
            .iter()
            .any(|e| e.contains("command argv must not be empty")),
        "{:?}",
        validation_errors(&stdio_empty_command)
    );

    let inproc = qemu_window_external("")
        .replace("endpoint = \"unix:/tmp/ext.sock\"", "endpoint = \"inproc\"");
    assert!(
        validation_errors(&inproc)
            .iter()
            .any(|e| e.contains("does not support the inproc endpoint")),
        "{:?}",
        validation_errors(&inproc)
    );

    let bad_scheme = qemu_window_external("").replace(
        "endpoint = \"unix:/tmp/ext.sock\"",
        "endpoint = \"tcp:1234\"",
    );
    assert!(
        validation_errors(&bad_scheme)
            .iter()
            .any(|e| e.contains("unsupported external endpoint 'tcp:1234'")),
        "{:?}",
        validation_errors(&bad_scheme)
    );

    let empty_unix = qemu_window_external("")
        .replace("endpoint = \"unix:/tmp/ext.sock\"", "endpoint = \"unix:\"");
    assert!(
        validation_errors(&empty_unix)
            .iter()
            .any(|e| e.contains("unix endpoint path must not be empty")),
        "{:?}",
        validation_errors(&empty_unix)
    );

    let test_double_command =
        format!("{BASE}[boundaries.external]\nadapter = \"test_double\"\ncommand = [\"true\"]\n");
    assert!(
        validation_errors(&test_double_command)
            .iter()
            .any(|e| e.contains("test_double adapter must not declare command")),
        "{:?}",
        validation_errors(&test_double_command)
    );

    let test_double_unix = format!(
        "{BASE}[boundaries.external]\nadapter = \"test_double\"\nendpoint = \"unix:/tmp/x\"\n"
    );
    assert!(
        validation_errors(&test_double_unix)
            .iter()
            .any(|e| e.contains("test_double endpoint must be 'inproc'")),
        "{:?}",
        validation_errors(&test_double_unix)
    );

    for version in [0u32, 2] {
        let bad_version = qemu_window_external(&format!("protocol_version = {version}\n"));
        assert!(
            validation_errors(&bad_version)
                .iter()
                .any(|e| e.contains("protocol_version") && e.contains("expected 1")),
            "{:?}",
            validation_errors(&bad_version)
        );
    }

    let zero_timeout = qemu_window_external("timeout_ms = 0\n");
    assert!(
        validation_errors(&zero_timeout)
            .iter()
            .any(|e| e.contains("timeout_ms must be non-zero")),
        "{:?}",
        validation_errors(&zero_timeout)
    );

    let excessive_timeout = qemu_window_external("timeout_ms = 60001\n");
    assert!(
        validation_errors(&excessive_timeout)
            .iter()
            .any(|e| e.contains("timeout_ms must be <= 60000")),
        "{:?}",
        validation_errors(&excessive_timeout)
    );
    let max_timeout = qemu_window_external("timeout_ms = 60000\n");
    assert!(
        validation_errors(&max_timeout).is_empty(),
        "{:?}",
        validation_errors(&max_timeout)
    );

    let no_data_plane = format!(
        "{BASE_WITH_BUS}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"unix:/tmp/ext.sock\"\n"
    );
    assert!(
        validation_errors(&no_data_plane)
            .iter()
            .any(|e| e.contains("requires at least one window or irq")),
        "{:?}",
        validation_errors(&no_data_plane)
    );

    for (window, needle) in [
        (
            "base = 0x1800\nsize = 0x1000\ntarget_base = 0\n",
            "4 KiB aligned",
        ),
        (
            "base = 0x1000\nsize = 0x800\ntarget_base = 0\n",
            "4 KiB aligned",
        ),
        (
            "base = 0x1000\nsize = 0x1000\ntarget_base = 0x100\n",
            "4 KiB aligned",
        ),
    ] {
        let text = format!(
            "{BASE_WITH_BUS}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"unix:/tmp/ext.sock\"\n[[boundaries.external.windows]]\nside = \"a\"\n{window}"
        );
        assert!(
            validation_errors(&text).iter().any(|e| e.contains(needle)),
            "{window}: {:?}",
            validation_errors(&text)
        );
    }

    for (irq, needle) in [
        (
            "id = \"\"\nline = 1\nsink = \"sink0\"\n",
            "irq id must not be empty",
        ),
        (
            "id = \"irq0\"\nline = 1\nsink = \"\"\n",
            "sink must not be empty",
        ),
        (
            "id = \"irq0\"\nline = 1\nsink = \"missing\"\n",
            "is not a unit in side a domain",
        ),
        (
            "id = \"irq0\"\nline = 1\nsink = \"sink0\"\nkind = \"pulse\"\n",
            "must be level or edge",
        ),
    ] {
        let text = format!(
            "{BASE_WITH_BUS}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"unix:/tmp/ext.sock\"\n[[boundaries.external.irqs]]\n{irq}"
        );
        assert!(
            validation_errors(&text).iter().any(|e| e.contains(needle)),
            "{irq}: {:?}",
            validation_errors(&text)
        );
    }

    let duplicate_irq = format!(
        "{BASE_WITH_BUS}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"unix:/tmp/ext.sock\"\n[[boundaries.external.irqs]]\nid = \"irq0\"\nline = 1\nsink = \"sink0\"\n[[boundaries.external.irqs]]\nid = \"irq0\"\nline = 2\nsink = \"sink0\"\n"
    );
    assert!(
        validation_errors(&duplicate_irq)
            .iter()
            .any(|e| e.contains("is declared more than once")),
        "{:?}",
        validation_errors(&duplicate_irq)
    );
}

#[test]
fn validates_ext1_external_side_and_bus_rules() {
    let valid = qemu_window_external("");
    let non_passive_b = valid.replace("execution = \"passive\"", "");
    assert!(
        validation_errors(&non_passive_b)
            .iter()
            .any(|e| e.contains("side b domain 'peer' must be passive")),
        "{:?}",
        validation_errors(&non_passive_b)
    );

    let passive_a = valid.replace(
        "[[domains]]\nid = \"root\"\n",
        "[[domains]]\nid = \"root\"\nexecution = \"passive\"\n",
    );
    assert!(
        validation_errors(&passive_a)
            .iter()
            .any(|e| e.contains("side a domain 'root' must not be passive")),
        "{:?}",
        validation_errors(&passive_a)
    );

    let side_b_bus = valid.replace(
        "[[boundaries.sides]]\ndomain = \"peer\"\nwindow_base = 0",
        "[[boundaries.sides]]\ndomain = \"peer\"\nbus = \"root-sys\"\nwindow_base = 0",
    );
    assert!(
        validation_errors(&side_b_bus)
            .iter()
            .any(|e| e.contains("side b must not take bus/irq/irq_sink")),
        "{:?}",
        validation_errors(&side_b_bus)
    );

    let nonzero_window = valid.replace(
        "[[boundaries.sides]]\ndomain = \"root\"\nwindow_base = 0\nwindow_size = 0",
        "[[boundaries.sides]]\ndomain = \"root\"\nwindow_base = 0\nwindow_size = 0x1000",
    );
    assert!(
        validation_errors(&nonzero_window)
            .iter()
            .any(|e| e.contains("window_base = 0 and window_size = 0")),
        "{:?}",
        validation_errors(&nonzero_window)
    );

    let mut declarative = format!(
        "{}[boundaries.external]\nadapter = \"test_double\"\n",
        BASE.replacen(
            "owner = \"platform\"",
            "owner = \"platform\"\ndeclarative = true",
            1
        )
    );
    let errors = validation_errors(&declarative);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("uses declarative = true with kind 'external_domain'")),
        "{errors:?}"
    );
    declarative = declarative.replace("declarative = true", "");
    assert!(validation_errors(&declarative).is_empty());

    let two_buses = BASE_WITH_BUS.replace(
        "[[domains]]\nid = \"peer\"",
        "[[domains.buses]]\nkind = \"mem\"\nid = \"root-sys2\"\ninitiators = []\ntargets = []\n[[domains]]\nid = \"peer\"",
    );
    let ambiguous = format!(
        "{two_buses}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"unix:/tmp/ext.sock\"\n[[boundaries.external.windows]]\nside = \"a\"\nbase = 0x100000000\nsize = 0x1000\ntarget_base = 0x2000\n"
    );
    assert!(
        validation_errors(&ambiguous)
            .iter()
            .any(|e| e.contains("multiple memory buses; set `bus`")),
        "{:?}",
        validation_errors(&ambiguous)
    );
    let disambiguated = ambiguous.replace(
        "[[boundaries.sides]]\ndomain = \"root\"\n",
        "[[boundaries.sides]]\ndomain = \"root\"\nbus = \"root-sys\"\n",
    );
    let errors = validation_errors(&disambiguated);
    assert!(errors.is_empty(), "{errors:?}");

    let no_bus_base = BASE.replace(
        "[[domains.buses]]\nkind = \"mem\"\nid = \"root-sys\"\ninitiators = []\ntargets = []\n",
        "",
    );
    let no_bus = format!(
        "{no_bus_base}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"unix:/tmp/ext.sock\"\n[[boundaries.external.windows]]\nside = \"a\"\nbase = 0x100000000\nsize = 0x1000\ntarget_base = 0x2000\n"
    );
    assert!(
        validation_errors(&no_bus)
            .iter()
            .any(|e| e.contains("no memory bus")),
        "{:?}",
        validation_errors(&no_bus)
    );

    let wrong_bus = qemu_window_external("").replace(
        "[[boundaries.sides]]\ndomain = \"root\"\n",
        "[[boundaries.sides]]\ndomain = \"root\"\nbus = \"missing-bus\"\n",
    );
    assert!(
        validation_errors(&wrong_bus)
            .iter()
            .any(|e| e.contains("not a memory bus")),
        "{:?}",
        validation_errors(&wrong_bus)
    );

    let self_overlap = format!(
        "{BASE_WITH_BUS}[boundaries.external]\nadapter = \"qemu\"\nendpoint = \"unix:/tmp/ext.sock\"\n[[boundaries.external.windows]]\nside = \"a\"\nbase = 0x100000000\nsize = 0x1000\ntarget_base = 0x2000\n[[boundaries.external.windows]]\nside = \"b\"\nbase = 0x3000\nsize = 0x1000\ntarget_base = 0x100000800\n"
    );
    assert!(
        validation_errors(&self_overlap)
            .iter()
            .any(|e| e.contains("self-overlap")),
        "{:?}",
        validation_errors(&self_overlap)
    );
}

#[test]
fn external_domain_fixture_validates_with_windows_and_irqs() {
    let fixture = reference("external-domain");
    let report = Validator::new()
        .validate_expanded(&fixture)
        .expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);
    let ext = fixture.boundary("ext0").expect("ext0");
    assert_eq!(ext.kind, BoundaryKind::ExternalDomain);
    assert!(ext
        .capabilities()
        .contains(BoundaryCapabilities::ADDRESS_WINDOW));
    assert!(ext.capabilities().contains(BoundaryCapabilities::IRQ_ROUTE));
    let block = ext.external.as_ref().expect("external block");
    assert_eq!(block.adapter, "test_double");
    assert_eq!(block.windows.len(), 2);
    assert_eq!(block.irqs.len(), 1);
    assert_eq!(block.irqs[0].id, "irq0");
}

struct ProbeSinkUnit {
    id: rhetsim_core::unit::UnitId,
}

impl rhetsim_core::unit::Unit for ProbeSinkUnit {
    fn id(&self) -> &rhetsim_core::unit::UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "probe-sink"
    }
}

struct ProbeSink;

impl rhetsim_core::irq::IrqSink for ProbeSink {
    fn raise(&self, _irq_num: u32) -> rhetsim_core::error::RhetResult<()> {
        Ok(())
    }

    fn lower(&self, _irq_num: u32) -> rhetsim_core::error::RhetResult<()> {
        Ok(())
    }

    fn irq_count(&self) -> u32 {
        64
    }
}

rhetsim_kit::unit::unit_capabilities! {
    ProbeSinkUnit {
        irq_sink: |_this| {
            Some(Arc::new(ProbeSink))
        },
    }
}

#[test]
fn external_domain_platform_exposes_window_and_irq_bindings() {
    let mut catalog = rhetsim_kit::ComponentCatalog::new();
    let class = rhetsim_kit::class::ComponentClass::builder(
        "probe-sink",
        rhetsim_kit::class::ComponentCategory::Misc,
    )
    .version("0.1.0")
    .explicit_caps(rhetsim_core::unit::UnitCaps::IRQ_SINK)
    .fidelities(&[rhetsim_core::backend::timing::FidelityLevel::Functional])
    .models(&[rhetsim_kit::class::ModelDesc::new(
        "functional",
        rhetsim_core::backend::timing::FidelityLevel::Functional,
    )])
    .unit_factory(|ctx| {
        Ok(Box::new(ProbeSinkUnit { id: ctx.id.clone() }) as Box<dyn rhetsim_core::unit::Unit>)
    })
    .build()
    .expect("sink class");
    catalog.insert(class).expect("insert sink class");
    let text = r#"schema_version = 2
name = "external-data-plane"
[[domains]]
id = "root"
[[domains.units]]
id = "sink0"
kind = "probe-sink"
[[domains.buses]]
kind = "mem"
id = "root-sys"
initiators = []
targets = []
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
endpoint = "inproc"
[[boundaries.external.windows]]
side = "a"
base = 0x100000000
size = 0x1000
target_base = 0x2000
[[boundaries.external.irqs]]
id = "irq0"
line = 5
sink = "sink0"
kind = "level"
"#;
    let expanded = parse_expanded(text);
    let realizer = rhetsim_realizer::Realizer::with_catalog(Arc::new(catalog))
        .with_clock(rhetsim_kit::Clock::manual());
    let mut platform = realizer
        .realize_expanded(&expanded, Path::new("."))
        .expect("realize external data-plane platform");
    let ext = platform.boundary("ext0").expect("ext0");
    assert_eq!(ext.kind(), BoundaryKind::ExternalDomain);
    assert_eq!(
        ext.state(),
        rhetsim_kit::BoundaryState::Armed,
        "test_double boundary arms at realize"
    );
    assert!(ext
        .capabilities()
        .contains(BoundaryCapabilities::ADDRESS_WINDOW));
    assert!(ext.capabilities().contains(BoundaryCapabilities::IRQ_ROUTE));

    let bus = platform
        .root()
        .buses
        .mem_buses
        .get("root-sys")
        .expect("root-sys bus");
    bus.write(
        0x1_0000_0000,
        rhetsim_core::mem::MemAccessSize::U32,
        0x1234_5678,
        0,
        rhetsim_core::security::SecurityWorld::Normal,
    )
    .expect("window write through side-A bus");
    assert_eq!(
        bus.read(
            0x1_0000_0000,
            rhetsim_core::mem::MemAccessSize::U32,
            0,
            rhetsim_core::security::SecurityWorld::Normal,
        )
        .expect("window read through side-A bus"),
        0x1234_5678
    );
    let metrics = ext.metrics_snapshot();
    let metric = |name: &str| {
        metrics
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| *value)
            .unwrap_or(0)
    };
    assert_eq!(metric("mem_write"), 1);
    assert_eq!(metric("mem_read"), 1);
    assert_eq!(metric("handshake_ok"), 1);
    let evidence = ext.evidence().expect("external evidence");
    assert_eq!(evidence["adapter"], "test_double");
    assert_eq!(evidence["irqs"].as_array().unwrap().len(), 1);
    assert_eq!(evidence["windows"].as_array().unwrap().len(), 1);

    platform.sync_boundaries(10).expect("sync boundaries");
    assert_eq!(platform.next_boundary_event_ns(), None);
    assert_eq!(platform.boundaries().len(), 1);
    let control_metrics =
        rhetsim_control::metrics::collect_metrics(&platform, &std::collections::BTreeMap::new());
    assert!(control_metrics.document()["units"]
        .as_array()
        .unwrap()
        .iter()
        .any(|unit| unit["id"] == "boundary:ext0"));
}

#[test]
fn rejects_cross_boundary_external_window_aliases() {
    let cross_alias = r#"schema_version = 2
name = "cross-alias"
[[domains]]
id = "root"
[[domains.buses]]
kind = "mem"
id = "root-sys"
initiators = []
targets = []
[[domains]]
id = "peer-a"
parent = "root"
execution = "passive"
[[domains]]
id = "peer-b"
parent = "root"
execution = "passive"
[[boundaries]]
id = "ext-a"
kind = "external_domain"
owner = "platform"
[[boundaries.sides]]
domain = "root"
window_base = 0
window_size = 0
[[boundaries.sides]]
domain = "peer-a"
window_base = 0
window_size = 0
[boundaries.external]
adapter = "test_double"
[[boundaries.external.windows]]
side = "a"
base = 0x40000000
size = 0x1000
target_base = 0
[[boundaries.external.windows]]
side = "b"
base = 0x3000
size = 0x1000
target_base = 0x60000000
[[boundaries]]
id = "ext-b"
kind = "external_domain"
owner = "platform"
[[boundaries.sides]]
domain = "root"
window_base = 0
window_size = 0
[[boundaries.sides]]
domain = "peer-b"
window_base = 0
window_size = 0
[boundaries.external]
adapter = "test_double"
[[boundaries.external.windows]]
side = "a"
base = 0x50000000
size = 0x1000
target_base = 0
[[boundaries.external.windows]]
side = "b"
base = 0x5000
size = 0x1000
target_base = 0x40000000
"#;
    let errors = validation_errors(cross_alias);
    assert!(
        errors.iter().any(|e| e.contains("cross-boundary alias")),
        "{errors:?}"
    );

    let expanded = parse_expanded(cross_alias);
    let realizer =
        rhetsim_realizer::Realizer::with_catalog(Arc::new(rhetsim_kit::ComponentCatalog::new()))
            .with_clock(rhetsim_kit::Clock::manual());
    let error = match realizer.realize_expanded(&expanded, Path::new(".")) {
        Ok(_) => panic!("realizer must reject cross-boundary alias"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("cross-boundary alias"),
        "{error}"
    );
}

#[test]
fn external_adapter_and_endpoint_reject_surrounding_whitespace() {
    let adapter = format!(
        "{BASE}[boundaries.external]\nadapter = \" test_double \"\nendpoint = \"inproc\"\n"
    );
    let errors = validation_errors(&adapter);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("adapter must not have leading or trailing whitespace")),
        "{errors:?}"
    );
    let endpoint = format!(
        "{BASE}[boundaries.external]\nadapter = \"test_double\"\nendpoint = \" inproc \"\n"
    );
    let errors = validation_errors(&endpoint);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("endpoint must not have leading or trailing whitespace")),
        "{errors:?}"
    );
}
