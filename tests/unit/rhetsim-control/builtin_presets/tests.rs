use rhetsim_control::builtin_presets::*;
use rhetsim_control::machine_provider::MachineProvider;
use rhetsim_control::request::Overrides;
use rhetsim_control::request::{MachineRef, X86Overrides};
use rhetsim_core::error::RhetError;
use rhetsim_manifest::manifest::BootRoute;
use rhetsim_manifest::manifest::BusDesc;
use rhetsim_manifest::manifest::Manifest;

#[test]
fn aliases_resolve_to_canonical_names() {
    assert_eq!(canonical_name("virt").unwrap(), "riscv-virt");
    assert_eq!(canonical_name("canmv-k230").unwrap(), "canmv-k230");
    assert!(canonical_name("advanced").is_err());
    assert!(canonical_name("k230").is_err());
    assert!(canonical_name("missing").is_err());
}

#[test]
fn cpu_defaults_follow_the_machine() {
    assert_eq!(default_cpu_profile("virt", None).unwrap(), "virt");
    assert_eq!(default_cpu_profile("canmv-k230", None).unwrap(), "c908");
    assert_eq!(
        default_cpu_profile("canmv-k230", Some("c908-v")).unwrap(),
        "c908v"
    );
    assert_eq!(
        default_cpu_profile("canmv-k230", Some("k230")).unwrap(),
        "c908"
    );
}

fn provider_manifest(machine: &str, overrides: &Overrides) -> Manifest {
    default_registry()
        .resolve(&MachineRef::new(machine))
        .expect("provider")
        .build(overrides)
        .expect("manifest")
}

#[test]
fn quick_manifest_matches_the_preset_shape() {
    let manifest = provider_manifest("virt", &Overrides::default());
    assert_eq!(manifest.name, "riscv-virt");
    let cpus: Vec<_> = manifest
        .units
        .iter()
        .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
        .collect();
    assert_eq!(cpus.len(), 2);
    assert_eq!(cpus[0].config["cpu_type"].as_str(), Some("virt"));
    assert_eq!(cpus[0].config["mem_base"].as_u64(), Some(0x8000_0000));
}

#[test]
fn canmv_k230_preset_keeps_asymmetric_reference_config() {
    let manifest = provider_manifest("canmv-k230", &Overrides::default());
    assert_eq!(manifest.name, "canmv-k230");
    let cpus: Vec<_> = manifest
        .units
        .iter()
        .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
        .collect();
    assert_eq!(cpus.len(), 2);
    assert_eq!(cpus[0].config["cpu_type"].as_str(), Some("c908"));
    assert_eq!(cpus[1].config["cpu_type"].as_str(), Some("c908v"));
    let profile = manifest.profile.as_ref().expect("profile");
    assert_eq!(profile.name, "k230");
}

#[test]
fn overlay_memory_and_smp_are_applied() {
    let overrides = Overrides {
        memory: Some(128 * 1024 * 1024),
        smp: Some(4),
        ..Overrides::default()
    };
    let manifest = provider_manifest("canmv-k230", &overrides);
    assert_eq!(
        manifest
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
            .count(),
        4
    );
    let dram = manifest
        .units
        .iter()
        .find(|unit| unit.id == "dram0")
        .expect("DRAM unit");
    assert_eq!(dram.config["size"].as_u64(), Some(128 * 1024 * 1024));
    let clint = manifest
        .units
        .iter()
        .find(|unit| unit.id == "clint0")
        .expect("CLINT unit");
    assert_eq!(clint.config["num_harts"].as_u64(), Some(4));
    let plic = manifest
        .units
        .iter()
        .find(|unit| unit.id == "plic0")
        .expect("PLIC unit");
    assert_eq!(plic.config["num_contexts"].as_u64(), Some(8));
}

#[test]
fn x86_provider_is_registered() {
    let registry = default_registry();
    let provider = registry.resolve(&MachineRef::new("x86")).unwrap();
    assert_eq!(provider.name(), "x86-kvm");
    assert_eq!(provider.aliases(), &["x86"]);
    assert_eq!(provider.default_cpu(), None);
    assert!(!provider.description().is_empty());
}

#[test]
fn discovery_metadata_is_present_for_every_provider() {
    let registry = default_registry();
    let providers = registry.providers();
    assert_eq!(providers.len(), 4);
    for provider in providers {
        assert!(!provider.name().is_empty());
        assert!(!provider.description().is_empty(), "{}", provider.name());
    }
    let virt = registry.get("virt").expect("virt alias");
    assert_eq!(virt.default_cpu(), Some("virt"));
    assert_eq!(virt.description(), "RISC-V virt board (OpenSBI + Linux)");
}

#[test]
fn x86_manifest_maps_flat_payload() {
    let overrides = Overrides {
        x86: Some(X86Overrides {
            payload: Some("/tmp/hello.bin".into()),
            memory_size: Some(32 * 1024 * 1024),
            vcpus: Some(1),
            mode: Some("protected32".to_string()),
            console: Some(true),
            ..X86Overrides::default()
        }),
        ..Overrides::default()
    };
    let manifest = build_x86_manifest(&overrides, false).unwrap();
    assert_eq!(manifest.name, "x86-kvm");
    let cpu = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-cpu-x86")
        .expect("CPU unit");
    for kind in [
        "rhetsim-x86-kvm-service",
        "rhetsim-bus-pci",
        "rhetsim-x86-pm-timer",
        "rhetsim-x86-smi",
        "rhetsim-x86-s5",
        "rhetsim-x86-com1",
        "rhetsim-x86-cmos",
        "rhetsim-x86-reset",
        "rhetsim-x86-fw-cfg",
    ] {
        assert!(
            manifest.units.iter().any(|unit| unit.kind == kind),
            "missing x86 machine unit {kind}"
        );
    }
    assert_eq!(manifest.units.len(), 10);
    assert_eq!(manifest.boot.route, Some(BootRoute::Platform));
    assert_eq!(manifest.boot.kernel.as_deref(), Some("/tmp/hello.bin"));
    assert_eq!(manifest.boot.mode.as_deref(), Some("protected32"));
    assert_eq!(
        manifest.boot.memory.map(|memory| memory.size),
        Some(32 * 1024 * 1024)
    );
    assert_eq!(manifest.boot.console, Some(true));
    assert_eq!(cpu.kind, "rhetsim-cpu-x86");
    assert_eq!(cpu.config["harts"].as_u64(), Some(1));
    assert!(cpu.config.get("payload").is_none());
    assert!(cpu.config.get("memory_size").is_none());
}

#[test]
fn x86_manifest_declares_virtio_units_and_explicit_irq_routes() {
    let overrides = Overrides {
        x86: Some(X86Overrides {
            payload: Some("/tmp/hello.bin".into()),
            virtio_blk: vec!["disk.img".into()],
            virtio_iommu: true,
            virtio_console: true,
            virtio_rng: true,
            virtio_net: true,
            net_backend: Some("user".to_string()),
            ..X86Overrides::default()
        }),
        ..Overrides::default()
    };
    let manifest = build_x86_manifest(&overrides, false).unwrap();
    let units: Vec<_> = manifest
        .units
        .iter()
        .map(|unit| (unit.id.as_str(), unit.kind.as_str()))
        .collect();
    assert_eq!(
        units,
        vec![
            ("cpu0", "rhetsim-cpu-x86"),
            ("kvm-service0", "rhetsim-x86-kvm-service"),
            ("pci0", "rhetsim-bus-pci"),
            ("pm-timer0", "rhetsim-x86-pm-timer"),
            ("smi0", "rhetsim-x86-smi"),
            ("s5", "rhetsim-x86-s5"),
            ("com1", "rhetsim-x86-com1"),
            ("cmos0", "rhetsim-x86-cmos"),
            ("reset0", "rhetsim-x86-reset"),
            ("fw-cfg0", "rhetsim-x86-fw-cfg"),
            ("virtio-blk0", "rhetsim-io-virtio-blk-pci"),
            ("virtio-iommu0", "rhetsim-io-virtio-iommu-pci"),
            ("virtio-console0", "rhetsim-io-virtio-console-pci"),
            ("virtio-rng0", "rhetsim-io-virtio-rng-pci"),
            ("virtio-net0", "rhetsim-io-virtio-net-pci"),
        ]
    );
    let cpu = manifest
        .units
        .iter()
        .find(|unit| unit.id == "cpu0")
        .expect("CPU unit");
    for key in [
        "virtio_blk",
        "virtio_console",
        "virtio_rng",
        "virtio_net",
        "net_backend",
        "virtio_iommu",
    ] {
        assert!(cpu.config.get(key).is_none(), "unexpected cpu config.{key}");
    }
    let unit = |id: &str| {
        manifest
            .units
            .iter()
            .find(|unit| unit.id == id)
            .unwrap_or_else(|| panic!("unit {id}"))
    };
    assert_eq!(unit("virtio-blk0").config["host"], "cpu0");
    assert_eq!(unit("virtio-blk0").config["backend"], "file");
    assert_eq!(unit("virtio-blk0").config["path"], "disk.img");
    assert_eq!(unit("virtio-iommu0").config["host"], "cpu0");
    for id in ["virtio-console0", "virtio-rng0", "virtio-net0"] {
        assert_eq!(unit(id).config["host"], "cpu0");
        assert_eq!(unit(id).config["iommu"], "virtio-iommu0", "{id}");
    }
    assert_eq!(unit("virtio-net0").config["backend"], "user");
    assert_eq!(unit("kvm-service0").config["irqchip"], false);
    assert_eq!(unit("kvm-service0").config["pit"], false);
    assert_eq!(unit("pci0").config["host"], "cpu0");
    assert_eq!(unit("com1").config["base"], 0x3f8);
    assert_eq!(unit("com1").config["irq"], 4);
    assert_eq!(manifest.buses.len(), 1);
    let BusDesc::Irq { id, connections } = &manifest.buses[0] else {
        panic!("expected an IRQ bus");
    };
    assert_eq!(id, "pci-irq");
    let routes: Vec<_> = connections
        .iter()
        .map(|connection| {
            (
                connection.from.as_str(),
                connection.to.as_str(),
                connection.port.as_deref(),
                connection.irq,
            )
        })
        .collect();
    assert_eq!(
        routes,
        vec![
            ("virtio-blk0", "cpu0", Some("irq"), Some(16)),
            ("virtio-iommu0", "cpu0", Some("irq"), Some(17)),
            ("virtio-console0", "cpu0", Some("irq"), Some(18)),
            ("virtio-rng0", "cpu0", Some("irq"), Some(19)),
            ("virtio-net0", "cpu0", Some("irq"), Some(20)),
        ]
    );
}

#[test]
fn x86_manifest_defaults_virtio_net_to_null_backend() {
    let overrides = Overrides {
        x86: Some(X86Overrides {
            payload: Some("/tmp/hello.bin".into()),
            virtio_net: true,
            ..X86Overrides::default()
        }),
        ..Overrides::default()
    };
    let manifest = build_x86_manifest(&overrides, false).unwrap();
    let net = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-io-virtio-net-pci")
        .expect("virtio-net unit");
    assert_eq!(net.config["backend"], "null");
}

#[test]
fn x86_manifest_maps_dpu_endpoint_unit() {
    let overrides = Overrides {
        x86: Some(X86Overrides {
            payload: Some("/tmp/hello.bin".into()),
            virtio_blk: vec!["disk.img".into()],
            riscv_soc: true,
            riscv_soc_inner_os: Some("/tmp/inner".into()),
            riscv_soc_vdpa: true,
            riscv_soc_virtio_blk: true,
            ..X86Overrides::default()
        }),
        ..Overrides::default()
    };
    let manifest = build_x86_manifest(&overrides, false).unwrap();
    let dpu = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-dpu-sapphire")
        .expect("DPU endpoint unit");
    assert_eq!(dpu.id, "dpu");
    assert_eq!(dpu.config["host"], "cpu0");
    assert_eq!(dpu.config["inner_os"], "/tmp/inner");
    assert_eq!(dpu.config["virtio_inner"], true);
    assert_eq!(dpu.config["virtio_blk"], true);
    assert_eq!(dpu.config["vdpa"], true);
    assert_eq!(dpu.config["iommu"], "virtio-iommu0");
    let iommu = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-io-virtio-iommu-pci")
        .expect("virtio-iommu unit");
    assert_eq!(iommu.id, "virtio-iommu0");
    let cpu = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-cpu-x86")
        .expect("CPU unit");
    assert!(cpu.config.get("riscv_soc").is_none());
    let Some(BusDesc::Irq { connections, .. }) = manifest
        .buses
        .iter()
        .find(|bus| matches!(bus, BusDesc::Irq { .. }))
    else {
        panic!("IRQ bus");
    };
    assert!(connections
        .iter()
        .any(|connection| connection.from == "virtio-iommu0" && connection.irq == Some(17)));
}

#[test]
fn x86_manifest_requires_an_image() {
    let overrides = Overrides {
        x86: Some(X86Overrides::default()),
        ..Overrides::default()
    };
    assert!(build_x86_manifest(&overrides, false).is_err());
}

#[test]
fn x86_manifest_uses_bzimage_defaults_and_ignores_flat_fields() {
    let overrides = Overrides {
        smp: Some(2),
        x86: Some(X86Overrides {
            payload: Some("/tmp/hello.bin".into()),
            mode: Some("long64".to_string()),
            load_addr: Some(0x2000),
            ..X86Overrides::default()
        }),
        ..Overrides::default()
    };
    let manifest = build_x86_manifest(&overrides, true).unwrap();
    assert_eq!(
        manifest.boot.memory.map(|memory| memory.size),
        Some(DEFAULT_X86_BZIMAGE_MEMORY)
    );
    assert!(manifest.boot.mode.is_none());
    assert!(manifest.boot.load_addr.is_none());
    assert!(manifest.boot.entry.is_none());
    assert!(manifest.boot.stack.is_none());
    let cpu = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-cpu-x86")
        .expect("CPU unit");
    assert_eq!(cpu.config["harts"].as_u64(), Some(2));
}

#[test]
fn x86_manifest_flat_uses_flat_defaults_and_one_vcpu() {
    let overrides = Overrides {
        smp: Some(4),
        x86: Some(X86Overrides {
            payload: Some("/tmp/hello.bin".into()),
            ..X86Overrides::default()
        }),
        ..Overrides::default()
    };
    let manifest = build_x86_manifest(&overrides, false).unwrap();
    assert_eq!(
        manifest.boot.memory.map(|memory| memory.size),
        Some(DEFAULT_X86_MEMORY)
    );
    assert_eq!(manifest.boot.mode.as_deref(), Some("real16"));
    assert_eq!(manifest.boot.load_addr, Some(0x1000));
    assert_eq!(manifest.boot.entry, Some(0x1000));
    assert_eq!(manifest.boot.stack, Some(0x8000));
    let cpu = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-cpu-x86")
        .expect("CPU unit");
    assert_eq!(cpu.config["harts"].as_u64(), Some(1));
}

#[test]
fn x86_provider_classifies_bzimage_payload_and_reports_io_errors() {
    let dir = std::env::temp_dir().join(format!("rhetsim-x86-provider-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let payload = dir.join("bzimage.bin");
    let mut image = vec![0u8; 0x1000];
    image[0x1fe..0x200].copy_from_slice(&[0x55, 0xaa]);
    image[0x202..0x206].copy_from_slice(b"HdrS");
    std::fs::write(&payload, image).expect("write bzImage header");

    let overrides = Overrides {
        x86: Some(X86Overrides {
            payload: Some(payload),
            ..X86Overrides::default()
        }),
        ..Overrides::default()
    };
    let manifest = X86QuickProvider.build(&overrides).expect("manifest");
    assert_eq!(
        manifest.boot.memory.map(|memory| memory.size),
        Some(DEFAULT_X86_BZIMAGE_MEMORY)
    );

    let missing = dir.join("missing.bin");
    let overrides = Overrides {
        x86: Some(X86Overrides {
            payload: Some(missing),
            ..X86Overrides::default()
        }),
        ..Overrides::default()
    };
    let error = X86QuickProvider
        .build(&overrides)
        .expect_err("missing payload accepted");
    assert!(matches!(error, RhetError::Io(_)), "{error}");
    assert!(error.to_string().contains("read x86 payload"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn quick_topology_matches_reference_machines() {
    use std::collections::BTreeMap;
    use std::path::Path;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../platforms/cpu");
    let cases = [
        ("virt", "embedded/riscv-virt/machine.toml", None),
        ("canmv-k230", "embedded/canmv-k230/machine.toml", None),
        ("visionfive2", "embedded/visionfive2/machine.toml", None),
    ];
    let registry = default_registry();
    for (machine, path, cpu) in cases {
        let overrides = Overrides {
            cpu: cpu.map(str::to_string),
            ..Overrides::default()
        };
        let provider = registry
            .resolve(&MachineRef::new(machine))
            .expect("provider");
        let quick = provider.build(&overrides).expect("quick manifest");
        let reference = rhetsim_manifest::load_from_file(&root.join(path))
            .unwrap_or_else(|error| panic!("{machine}: reference: {error}"));
        let reference_units: BTreeMap<&str, &str> = reference
            .units
            .iter()
            .map(|unit| (unit.id.as_str(), unit.kind.as_str()))
            .collect();
        for unit in &quick.units {
            assert_eq!(
                reference_units.get(unit.id.as_str()).copied(),
                Some(unit.kind.as_str()),
                "{machine}: unit '{}' does not match the reference topology",
                unit.id
            );
        }
        let quick_cpu = quick
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-cpu-riscv")
            .expect("quick CPU");
        let reference_cpu = reference
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-cpu-riscv")
            .expect("reference CPU");
        assert_eq!(
            quick_cpu.config["cpu_type"], reference_cpu.config["cpu_type"],
            "{machine}: cpu_type"
        );
        assert_eq!(
            quick_cpu.config["mem_base"], reference_cpu.config["mem_base"],
            "{machine}: mem_base"
        );
        let quick_cpus = quick
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
            .count();
        let reference_cpus = reference
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
            .count();
        assert_eq!(quick_cpus, reference_cpus, "{machine}: CPU count");

        let ranges = |manifest: &Manifest| -> BTreeMap<String, (u64, u64)> {
            manifest
                .buses
                .iter()
                .find_map(|bus| match bus {
                    BusDesc::Mem { targets, .. } => Some(
                        targets
                            .iter()
                            .filter_map(|target| {
                                target
                                    .size
                                    .map(|size| (target.unit.clone(), (target.base, size)))
                            })
                            .collect(),
                    ),
                    _ => None,
                })
                .expect("memory bus")
        };
        let quick_ranges = ranges(&quick);
        let reference_ranges = ranges(&reference);
        for (unit, range) in &quick_ranges {
            assert_eq!(
                reference_ranges.get(unit),
                Some(range),
                "{machine}: memory target '{unit}'"
            );
        }
    }
}

#[test]
fn x86_manifest_plumbs_dpu_vf_net_and_enables_endpoint() {
    let overrides = Overrides {
        x86: Some(X86Overrides {
            payload: Some("/tmp/hello.bin".into()),
            riscv_soc_vf_net: Some("user".to_string()),
            ..X86Overrides::default()
        }),
        ..Overrides::default()
    };
    let manifest = build_x86_manifest(&overrides, false).unwrap();
    let dpu = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-dpu-sapphire")
        .expect("vf_net must enable the DPU endpoint");
    assert_eq!(dpu.config["vf_net"], "user");
    assert_eq!(dpu.config["host"], "cpu0");

    let bad = Overrides {
        x86: Some(X86Overrides {
            payload: Some("/tmp/hello.bin".into()),
            riscv_soc_vf_net: Some("bogus".to_string()),
            ..X86Overrides::default()
        }),
        ..Overrides::default()
    };
    let error = build_x86_manifest(&bad, false).expect_err("invalid vf_net backend");
    assert!(error.contains("invalid vf_net"), "{error}");
}
