//! F1.9.1a — per-domain boot assets in the expanded v2 manifest.

use rhetsim_kit::registry::DomainPath;
use rhetsim_manifest::loader::load_document_from_str;
use rhetsim_manifest::{DomainView, ManifestDocument};

fn load_expanded(text: &str) -> rhetsim_manifest::ExpandedManifest {
    let loaded = load_document_from_str(text).expect("expanded manifest");
    match loaded.document {
        ManifestDocument::Expanded(expanded) => expanded,
        ManifestDocument::Author(_) => panic!("expected expanded manifest"),
    }
}

#[test]
fn domain_boot_roundtrips_through_toml() {
    let text = r#"
schema_version = 2
name = "domain-boot"
[[domains]]
id = "root"

[domains.boot]
firmware = "root.fw"
firmware_addr = 0x80000000

[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"

[domains.boot]
firmware = "dpu.fw"
firmware_addr = 0x90000000
"#;
    let expanded = load_expanded(text);
    assert_eq!(
        expanded
            .root()
            .and_then(|root| root.boot.as_ref())
            .and_then(|boot| boot.firmware.as_deref()),
        Some("root.fw")
    );
    assert_eq!(
        expanded.domains[1]
            .boot
            .as_ref()
            .and_then(|boot| boot.firmware.as_deref()),
        Some("dpu.fw")
    );

    let serialized = expanded.to_toml().expect("serialize");
    assert!(serialized.contains("[domains.boot]"));
    let reloaded = load_expanded(&serialized);
    assert_eq!(reloaded.domains.len(), 2);
    assert_eq!(
        reloaded.domains[0]
            .boot
            .as_ref()
            .and_then(|boot| boot.firmware.as_deref()),
        Some("root.fw")
    );
    assert_eq!(
        reloaded.domains[1]
            .boot
            .as_ref()
            .and_then(|boot| boot.firmware.as_deref()),
        Some("dpu.fw")
    );
}

#[test]
fn top_level_and_root_domain_boot_conflict() {
    let text = r#"
schema_version = 2
name = "double-boot"
[boot]
firmware = "top.fw"
[[domains]]
id = "root"

[domains.boot]
firmware = "root.fw"
"#;
    let error = load_document_from_str(text).expect_err("two boot authorities");
    assert!(
        error.to_string().contains("top-level") || error.to_string().contains("one place"),
        "{error}"
    );
}

#[test]
fn boot_desc_unknown_fields_are_rejected() {
    let text = r#"
schema_version = 2
name = "bogus-boot"
[[domains]]
id = "root"

[domains.boot]
firmware = "root.fw"
frimware_addr = 0x80000000
"#;
    let error = load_document_from_str(text).expect_err("unknown boot key");
    assert!(
        error.to_string().contains("unknown field") || error.to_string().contains("frimware"),
        "{error}"
    );
}

#[test]
fn address_only_boot_hints_are_allowed() {
    let text = r#"
schema_version = 2
name = "addr-hint"
[[domains]]
id = "root"

[domains.boot]
firmware_addr = 0x80000000
"#;
    let expanded = load_expanded(text);
    let boot = expanded
        .root()
        .and_then(|root| root.boot.as_ref())
        .expect("root domain boot");
    assert_eq!(boot.firmware, None);
    assert_eq!(boot.firmware_addr, Some(0x8000_0000));
}

#[test]
fn extra_boot_assets_are_open_and_roundtrip() {
    let text = r#"
schema_version = 2
name = "extra-assets"
[boot]
firmware = "root.fw"

[boot.extra_assets.fpga_bitstream]
path = "fpga.bin"
addr = 0x81000000

[boot.extra_assets.second_stage]
path = "stage2.bin"

[[domains]]
id = "root"
"#;
    let expanded = load_expanded(text);
    let boot = expanded.root_boot().expect("root boot");
    assert!(!boot.is_empty());
    let extra = boot
        .extra_assets
        .get("fpga_bitstream")
        .expect("extra asset");
    assert_eq!(extra.path.as_deref(), Some("fpga.bin"));
    assert_eq!(extra.addr, Some(0x8100_0000));
    let kinds: Vec<String> = boot
        .assets()
        .into_iter()
        .map(|asset| asset.kind.0)
        .collect();
    assert_eq!(
        kinds,
        vec![
            "firmware",
            "kernel",
            "initrd",
            "dtb",
            "fpga_bitstream",
            "second_stage",
        ]
    );

    let serialized = expanded.to_toml().expect("serialize");
    let reloaded = load_expanded(&serialized);
    let boot = reloaded.root_boot().expect("reloaded root boot");
    assert_eq!(
        boot.extra_assets
            .get("fpga_bitstream")
            .and_then(|extra| extra.addr),
        Some(0x8100_0000)
    );
    assert_eq!(
        boot.extra_assets
            .get("second_stage")
            .and_then(|extra| extra.path.as_deref()),
        Some("stage2.bin")
    );
}

#[test]
fn non_root_domains_never_inherit_top_level_boot() {
    let text = r#"
schema_version = 2
name = "no-inherit"
[boot]
firmware = "top.fw"
[[domains]]
id = "root"
[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"
"#;
    let expanded = load_expanded(text);
    let root = DomainView::root(&expanded).expect("root view");
    assert_eq!(
        root.boot().and_then(|boot| boot.firmware.as_deref()),
        Some("top.fw")
    );
    let child = DomainView::at(&expanded, &DomainPath::new("dpu0")).expect("child view");
    assert!(child.boot().is_none());
}

#[test]
fn root_manifest_carries_effective_root_boot() {
    let text = r#"
schema_version = 2
name = "root-manifest"
[[domains]]
id = "root"

[domains.boot]
firmware = "root.fw"
"#;
    let expanded = load_expanded(text);
    let flat = expanded.root_manifest().expect("root manifest");
    assert_eq!(flat.boot.firmware.as_deref(), Some("root.fw"));
}

#[test]
fn typed_sequence_and_empty_domain_boot() {
    let text = r#"
schema_version = 2
name = "warnings"
[[domains]]
id = "root"

[domains.boot]
firmware = "root.fw"
sequence = [{ step = "delay", steps = 10 }]

[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"

[domains.boot]
"#;
    let loaded = load_document_from_str(text).expect("manifest");
    let warnings = loaded.report.warnings.join("\n");
    assert!(!warnings.contains("sequence"), "{warnings}");
    assert!(warnings.contains("boot description is empty"), "{warnings}");
}

#[test]
fn domain_boot_memory_and_options_roundtrip() {
    let text = r#"
schema_version = 2
name = "x86-boot"
[[domains]]
id = "root"

[domains.boot]
route = "platform"
kernel = "vmlinuz"
append = "console=ttyS0"
mode = "protected32"
load_addr = 0x1000
entry = 0x1000
stack = 0x8000
memory = { base = 0, size = 16777216 }
acpi = true
console = true
max_exits = 0
"#;
    let expanded = load_expanded(text);
    let boot = expanded.root_boot().expect("root boot");
    assert_eq!(boot.route, Some(rhetsim_core::boot::BootRoute::Platform));
    assert_eq!(boot.kernel.as_deref(), Some("vmlinuz"));
    assert_eq!(boot.append.as_deref(), Some("console=ttyS0"));
    assert_eq!(boot.mode.as_deref(), Some("protected32"));
    assert_eq!(boot.load_addr, Some(0x1000));
    assert_eq!(boot.entry, Some(0x1000));
    assert_eq!(boot.stack, Some(0x8000));
    assert_eq!(
        boot.memory,
        Some(rhetsim_core::boot::MemoryDesc {
            base: 0,
            size: 16 * 1024 * 1024,
        })
    );
    assert_eq!(boot.acpi, Some(true));
    assert_eq!(boot.console, Some(true));
    assert_eq!(boot.max_exits, Some(0));

    let serialized = expanded.to_toml().expect("serialize");
    let reloaded = load_expanded(&serialized);
    let boot = reloaded.root_boot().expect("reloaded root boot");
    assert_eq!(
        boot.memory.map(|memory| memory.size),
        Some(16 * 1024 * 1024)
    );
    assert_eq!(boot.route, Some(rhetsim_core::boot::BootRoute::Platform));
}
