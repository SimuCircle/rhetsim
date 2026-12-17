//! A7.3a — manifest-declared hotplug slots/templates validation.

use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_manifest::{
    load_from_str, ExpandedManifest, Expander, SlotBdf, SlotPowerState, SlotSpec, SlotTemplateDesc,
    SlotWindow, Validator,
};

const BASE: &str = r#"name = "slots-demo"
[[templates]]
id = "endpoint"
kind = "rhetsim-misc-hotplug-endpoint"
[[slots]]
id = "slot0"
template = "endpoint"
intx = 7
[slots.bdf]
bus = 1
device = 0
function = 0
[slots.window]
base = 0x10000000
size = 0x1000
"#;

fn parse_manifest(text: &str) -> rhetsim_manifest::Manifest {
    toml::from_str(text).expect("parse manifest")
}

fn validate_errors(text: &str) -> Vec<String> {
    let manifest = parse_manifest(text);
    let report = Validator::new().validate(&manifest).expect("validate");
    report.errors
}

#[test]
fn expands_and_validates_slot_manifest() {
    let manifest = load_from_str(BASE).expect("manifest");
    let report = Validator::new().validate(&manifest).expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);
    assert_eq!(manifest.slots.len(), 1);
    let expanded = Expander::new().expand(&manifest).expect("expand");
    assert_eq!(expanded.slots.len(), 1);
    assert_eq!(expanded.slot_templates.len(), 1);
    assert_eq!(
        expanded.slot_templates[0].kind,
        "rhetsim-misc-hotplug-endpoint"
    );
    let expanded_report = Validator::new()
        .validate_expanded(&expanded)
        .expect("validate expanded");
    assert!(expanded_report.is_ok(), "{:?}", expanded_report.errors);
}

#[test]
fn rejects_unknown_unreferenced_and_duplicate_slots() {
    let errors =
        validate_errors(&BASE.replace("template = \"endpoint\"", "template = \"missing\""));
    assert!(
        errors
            .iter()
            .any(|error| error.contains("unknown template 'missing'")),
        "{errors:?}"
    );

    let unreferenced = parse_manifest(
        r#"name = "unused"
[[templates]]
id = "unused-template"
kind = "rhetsim-misc-hotplug-endpoint"
[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#,
    );
    let report = Validator::new().validate(&unreferenced).expect("validate");
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("not referenced by any slot")),
        "{:?}",
        report.errors
    );
    assert!(Expander::new().expand(&unreferenced).is_err());

    let duplicate = format!("{BASE}\n[[slots]]\nid = \"slot0\"\ntemplate = \"endpoint\"\n");
    let errors = validate_errors(&duplicate);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("duplicate slot id 'slot0'")),
        "{errors:?}"
    );
}

#[test]
fn rejects_overlapping_resources() {
    let duplicate_bdf = format!(
        "{BASE}\n[[slots]]\nid = \"slot1\"\ntemplate = \"endpoint\"\nintx = 8\n[slots.bdf]\nbus = 1\ndevice = 0\nfunction = 0\n[slots.window]\nbase = 0x10002000\nsize = 0x1000\n"
    );
    let errors = validate_errors(&duplicate_bdf);
    assert!(
        errors.iter().any(|error| error.contains("share BDF")),
        "{errors:?}"
    );

    let duplicate_intx = format!(
        "{BASE}\n[[slots]]\nid = \"slot1\"\ntemplate = \"endpoint\"\nintx = 7\n[slots.bdf]\nbus = 1\ndevice = 1\nfunction = 0\n[slots.window]\nbase = 0x10002000\nsize = 0x1000\n"
    );
    let errors = validate_errors(&duplicate_intx);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("share INTx line 7")),
        "{errors:?}"
    );

    let overlapping_window = format!(
        "{BASE}\n[[slots]]\nid = \"slot1\"\ntemplate = \"endpoint\"\nintx = 8\n[slots.bdf]\nbus = 1\ndevice = 1\nfunction = 0\n[slots.window]\nbase = 0x10000800\nsize = 0x1000\n"
    );
    let errors = validate_errors(&overlapping_window);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("MMIO window overlaps")),
        "{errors:?}"
    );

    let zero = format!(
        "{BASE}\n[[slots]]\nid = \"slot1\"\ntemplate = \"endpoint\"\nintx = 8\n[slots.bdf]\nbus = 1\ndevice = 1\nfunction = 0\n[slots.window]\nbase = 0x10002000\nsize = 0\n"
    );
    let errors = validate_errors(&zero);
    assert!(
        errors.iter().any(|error| error.contains("size is zero")),
        "{errors:?}"
    );
}

#[test]
fn rejects_invalid_initial_power_and_catalog_template_kinds() {
    let bad_power = BASE.replace(
        "intx = 7\n",
        "intx = 7\ninitial_presence = false\ninitial_power = \"on\"\n",
    );
    let errors = validate_errors(&bad_power);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("initially absent but powered on")),
        "{errors:?}"
    );

    let manifest = load_from_str(BASE).expect("manifest");
    let expanded = Expander::new().expand(&manifest).expect("expand");
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_misc_hotplug_endpoint::hotplug_endpoint_class().expect("class"))
        .expect("insert");
    let report = Validator::new()
        .validate_expanded_with_catalog(&expanded, &catalog)
        .expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);

    let mut bad = expanded.clone();
    bad.slot_templates[0].config = serde_json::json!({"quiesce": "bogus"});
    let report = Validator::new()
        .validate_expanded_with_catalog(&bad, &catalog)
        .expect("validate");
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("invalid config")),
        "{:?}",
        report.errors
    );

    let mut manual = ExpandedManifest {
        schema_version: 2,
        name: "manual".to_string(),
        boot: Default::default(),
        domains: vec![rhetsim_manifest::DomainDesc {
            id: "root".to_string(),
            parent: None,
            execution: Default::default(),
            always_on: false,
            initial_power: Default::default(),
            wake: Vec::new(),
            boot: None,
            units: Vec::new(),
            buses: Vec::new(),
            shared_devices: None,
            clock: None,
        }],
        boundaries: Vec::new(),
        power_grants: Vec::new(),
        profile: None,
        slots: vec![SlotSpec {
            id: "slot0".to_string(),
            template: "endpoint".to_string(),
            domain: None,
            bdf: Some(SlotBdf {
                bus: 0,
                device: 0,
                function: 0,
            }),
            intx: Some(1),
            window: Some(SlotWindow {
                base: 0x2000_0000,
                size: 0x1000,
            }),
            initial_presence: false,
            initial_power: SlotPowerState::Off,
            guest_requests: false,
        }],
        slot_templates: vec![SlotTemplateDesc {
            id: "endpoint".to_string(),
            kind: "missing-kind".to_string(),
            backend: Default::default(),
            timing: Default::default(),
            fidelity: None,
            config: serde_json::Value::Null,
        }],
    };
    let report = Validator::new()
        .validate_expanded_with_catalog(&manual, &catalog)
        .expect("validate");
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("unknown component kind 'missing-kind'")),
        "{:?}",
        report.errors
    );
    manual.slot_templates[0].kind = "rhetsim-misc-hotplug-endpoint".to_string();
    manual.slot_templates[0].config = serde_json::Value::Null;
    let report = Validator::new()
        .validate_expanded_with_catalog(&manual, &catalog)
        .expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);
}

#[test]
fn validates_slot_domain_reference() {
    let valid = format!(
        "{}[[units]]\nid = \"dram0\"\nkind = \"rhetsim-mem-dram\"\n[units.config]\nbase = 2147483648\nsize = 1048576\n\n[[buses]]\nkind = \"mem\"\nid = \"sys-bus\"\ninitiators = []\n[[buses.targets]]\nunit = \"dram0\"\nbase = 2147483648\n",
        BASE.replace(
            "template = \"endpoint\"",
            "template = \"endpoint\"\ndomain = \"root\"",
        )
    );
    let valid = valid.as_str();
    let manifest = load_from_str(valid).expect("manifest");
    let report = Validator::new()
        .validate_expanded(&Expander::new().expand(&manifest).expect("expand"))
        .expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);

    let invalid = BASE.replace(
        "template = \"endpoint\"",
        "template = \"endpoint\"\ndomain = \"missing\"",
    );
    let manifest = load_from_str(&invalid).expect("manifest");
    let report = Validator::new()
        .validate_expanded(&Expander::new().expand(&manifest).expect("expand"))
        .expect("validate");
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("references unknown domain 'missing'")),
        "{:?}",
        report.errors
    );
}
