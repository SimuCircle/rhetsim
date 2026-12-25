use rhetsim_control::manifest_overrides::{apply_boot_overrides, BootOverrides};
use rhetsim_kit::behavior::{class_has_attach, AttachRole};
use rhetsim_kit::ComponentCatalog;
use rhetsim_manifest::manifest::BusDesc;
use rhetsim_manifest::{BootDesc, ExpandedManifest};

fn catalog() -> ComponentCatalog {
    rhetsim_cli::catalog().expect("catalog")
}

fn expanded_manifest(with_sdhci: bool) -> ExpandedManifest {
    let mut units = String::from(
        r#"
[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[domains.units.config]
base = 0x80000000
size = 0x04000000

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
"#,
    );
    if with_sdhci {
        units.push_str(
            r#"
[[domains.units]]
id = "sdhci0"
kind = "rhetsim-io-sdhci"
"#,
        );
    }
    let text = format!(
        "schema_version = 2\nname = \"overrides\"\n\n[[domains]]\nid = \"root\"\n{units}\n\
         [[domains.buses]]\nkind = \"mem\"\nid = \"sys-bus\"\ninitiators = []\ntargets = []\n"
    );
    match rhetsim_manifest::load_document_from_str(&text)
        .expect("parse")
        .document
    {
        rhetsim_manifest::ManifestDocument::Expanded(expanded) => expanded,
        rhetsim_manifest::ManifestDocument::Author(_) => panic!("expected expanded"),
    }
}

#[test]
fn attach_metadata_resolves_device_classes_without_kind_checks() {
    let catalog = catalog();
    for (role, kind) in [
        (AttachRole::BlockMmio, "rhetsim-io-virtio-blk"),
        (AttachRole::NetMmio, "rhetsim-io-virtio-net"),
        (AttachRole::BlockPci, "rhetsim-io-virtio-blk-pci"),
        (AttachRole::NetPci, "rhetsim-io-virtio-net-pci"),
        (AttachRole::PciHost, "rhetsim-bus-pci"),
        (AttachRole::ImageSlot, "rhetsim-io-sdhci"),
    ] {
        let class = catalog.find_by_attach(role).expect("attach class");
        assert_eq!(class.kind, kind, "{}", role.name());
    }
    assert!(class_has_attach(
        Some(&catalog),
        "rhetsim-io-virtio-blk",
        AttachRole::BlockMmio
    ));
}

#[test]
fn boot_overrides_inject_units_through_catalog_classes() {
    let catalog = catalog();
    let mut expanded = expanded_manifest(true);
    let overrides = BootOverrides {
        memory: Some(0x0800_0000),
        sd_image: Some("card.img".to_string()),
        virtio_blk: vec!["disk.img".to_string()],
        virtio_net: true,
        net_backend: Some("null".to_string()),
        pci_virtio_blk: vec!["pci.img".to_string()],
        pci_virtio_net: true,
        pci_net_backend: Some("null".to_string()),
        ..BootOverrides::default()
    };
    apply_boot_overrides(&mut expanded, &overrides, &catalog).expect("override");
    let root = &expanded.domains[0];
    let dram = root.units.iter().find(|unit| unit.id == "dram0").unwrap();
    assert_eq!(dram.config["size"], 0x0800_0000u64);
    let sdhci = root.units.iter().find(|unit| unit.id == "sdhci0").unwrap();
    assert_eq!(sdhci.config["image"], "card.img");
    for (id, kind) in [
        ("virtio-blk0", "rhetsim-io-virtio-blk"),
        ("virtio-net0", "rhetsim-io-virtio-net"),
        ("pci0", "rhetsim-bus-pci"),
        ("pci-virtio-blk0", "rhetsim-io-virtio-blk-pci"),
        ("pci-virtio-net0", "rhetsim-io-virtio-net-pci"),
    ] {
        let unit = root
            .units
            .iter()
            .find(|unit| unit.id == id)
            .unwrap_or_else(|| panic!("missing {id}"));
        assert_eq!(unit.kind, kind, "{id}");
    }
    let irq = root
        .buses
        .iter()
        .find_map(|bus| match bus {
            BusDesc::Irq { connections, .. } => Some(connections),
            _ => None,
        })
        .expect("irq bus");
    assert!(irq
        .iter()
        .any(|connection| connection.from == "virtio-blk0"));
    assert!(irq
        .iter()
        .any(|connection| connection.from == "pci-virtio-net0"));
    for connection in irq {
        if connection.from.starts_with("virtio-") || connection.from.starts_with("pci-virtio-") {
            assert_eq!(
                connection.to, "plic0",
                "{} must target the external interrupt controller",
                connection.from
            );
        }
    }
    let mem = root
        .buses
        .iter()
        .find_map(|bus| match bus {
            BusDesc::Mem { targets, .. } => Some(targets),
            _ => None,
        })
        .expect("mem bus");
    assert!(mem.iter().any(|target| target.unit == "pci0"));
}

#[test]
fn empty_initrd_override_clears_manifest_default() {
    let catalog = catalog();
    let mut expanded = expanded_manifest(false);
    expanded.domains[0].boot = Some(BootDesc {
        initrd: Some("initramfs.cpio".to_string()),
        initrd_addr: Some(0x8300_0000),
        ..BootDesc::default()
    });
    let overrides = BootOverrides {
        initrd: Some(String::new()),
        ..BootOverrides::default()
    };
    apply_boot_overrides(&mut expanded, &overrides, &catalog).expect("override");
    let boot = expanded.domains[0].boot.as_ref().expect("boot");
    assert_eq!(boot.initrd, None);
    assert_eq!(boot.initrd_addr, None);
}

#[test]
fn boot_override_digest_and_expanded_digest_track_overrides() {
    assert_eq!(BootOverrides::default().digest(), None);

    let catalog = catalog();
    let base = expanded_manifest(true);
    let base_digest = rhetsim_cli::monitor::expanded_manifest_digest(&base).expect("base digest");

    let memory = BootOverrides {
        memory: Some(0x0800_0000),
        ..BootOverrides::default()
    };
    let memory_digest = memory.digest().expect("memory override digest");
    assert!(memory_digest.starts_with("sha256:"));
    let mut memory_manifest = base.clone();
    apply_boot_overrides(&mut memory_manifest, &memory, &catalog).expect("memory override");
    let memory_manifest_digest =
        rhetsim_cli::monitor::expanded_manifest_digest(&memory_manifest).expect("memory digest");
    assert_ne!(base_digest, memory_manifest_digest);
    assert_ne!(memory_digest, base_digest);

    let append = BootOverrides {
        append: Some("console=ttyS0".to_string()),
        ..BootOverrides::default()
    };
    let append_digest = append.digest().expect("append override digest");
    assert_ne!(memory_digest, append_digest);
    let mut append_manifest = base.clone();
    apply_boot_overrides(&mut append_manifest, &append, &catalog).expect("append override");
    let append_manifest_digest =
        rhetsim_cli::monitor::expanded_manifest_digest(&append_manifest).expect("append digest");
    assert_ne!(base_digest, append_manifest_digest);
    assert_ne!(memory_manifest_digest, append_manifest_digest);
}

#[test]
fn boot_overrides_require_an_irq_provider() {
    let catalog = catalog();
    for overrides in [
        BootOverrides {
            virtio_blk: vec!["disk.img".to_string()],
            ..BootOverrides::default()
        },
        BootOverrides {
            virtio_net: true,
            ..BootOverrides::default()
        },
        BootOverrides {
            pci_virtio_net: true,
            ..BootOverrides::default()
        },
    ] {
        let mut expanded = expanded_manifest(false);
        expanded.domains[0]
            .units
            .retain(|unit| unit.kind != "rhetsim-intc-plic");
        let error = apply_boot_overrides(&mut expanded, &overrides, &catalog)
            .expect_err("missing IRQ provider must fail closed");
        assert!(error.contains("IRQ provider"), "{error}");
    }
}
