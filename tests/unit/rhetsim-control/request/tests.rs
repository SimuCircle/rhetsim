use rhetsim_control::request::*;
use std::path::Path;
use std::path::PathBuf;

#[test]
fn machine_ref_round_trips() {
    let machine = MachineRef::from("riscv-virt");
    assert_eq!(machine.as_str(), "riscv-virt");
    assert_eq!(machine.to_string(), "riscv-virt");
}

#[test]
fn overrides_default_is_empty() {
    let overrides = Overrides::default();
    assert!(overrides.machine.is_empty());
    assert!(overrides.virtio_blk.is_empty());
    assert!(overrides.backend.is_none());
}

#[test]
fn request_carries_provider_and_overrides() {
    let request = Request::Quick {
        machine: MachineRef::new("canmv-k230"),
        overrides: Box::default(),
    };
    match request {
        Request::Quick { machine, .. } => assert_eq!(machine.as_str(), "canmv-k230"),
        _ => panic!("expected a quick request"),
    }
}
#[test]
fn quick_source_resolves_through_provider() {
    let registry = rhetsim_control::builtin_presets::default_registry();
    let source = ManifestSource::Quick {
        machine: MachineRef::new("virt"),
        overrides: Box::default(),
    };
    let resolved = source.resolve(&registry).unwrap();
    assert_eq!(resolved.document.name(), "riscv-virt");
    assert!(resolved.document.as_author().is_some());
    assert_eq!(resolved.manifest_dir, PathBuf::from("."));
}

#[test]
fn file_source_resolves_document_and_asset_dir() {
    let registry = rhetsim_control::builtin_presets::default_registry();
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../platforms/reference/embedded/riscv-virt/machine.toml");
    let resolved = ManifestSource::File(path.clone())
        .resolve(&registry)
        .unwrap();
    assert_eq!(resolved.document.name(), "riscv-virt");
    assert_eq!(resolved.manifest_dir, path.parent().unwrap());
}
