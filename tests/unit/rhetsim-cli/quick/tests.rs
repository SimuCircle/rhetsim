use rhetsim_cli::quick::*;
use rhetsim_manifest::manifest::BusDesc;
use rhetsim_manifest::manifest::Manifest;

fn manifest_for(config: &QuickConfig) -> Result<Manifest, String> {
    let registry = rhetsim_control::builtin_presets::default_registry();
    let machine = rhetsim_control::MachineRef::new(config.machine.clone());
    let provider = registry
        .resolve(&machine)
        .map_err(|error| error.to_string())?;
    provider
        .build(&config.to_overrides())
        .map_err(|error| error.to_string())
}

#[test]
fn parses_sizes() {
    assert_eq!(parse_size("64M").unwrap(), 64 * 1024 * 1024);
    assert_eq!(parse_size("1G").unwrap(), 1024 * 1024 * 1024);
    assert_eq!(parse_size("65536K").unwrap(), 64 * 1024 * 1024);
    assert_eq!(parse_size("1048576").unwrap(), 1024 * 1024);
    assert!(parse_size("0").is_err());
    assert!(parse_size("abc").is_err());
}

#[test]
fn parses_quick_flags() {
    let args = vec![
        "rhetsim".to_string(),
        "-machine".to_string(),
        "virt".to_string(),
        "-m".to_string(),
        "128M".to_string(),
        "-smp=4".to_string(),
        "-kernel".to_string(),
        "Image".to_string(),
        "-bios".to_string(),
        "fw_jump.bin".to_string(),
        "-nographic".to_string(),
        "--dtb-out".to_string(),
        "out.dtb".to_string(),
    ];
    let config = parse(&args).expect("parse");
    assert_eq!(config.machine, "virt");
    assert_eq!(config.memory, Some(128 * 1024 * 1024));
    assert_eq!(config.smp, Some(4));
    assert_eq!(config.kernel.as_deref(), Some("Image"));
    assert_eq!(config.firmware.as_deref(), Some("fw_jump.bin"));
    assert!(config.nographic);
    assert_eq!(config.dtb_out.as_deref(), Some("out.dtb"));
    assert_eq!(
        rhetsim_control::builtin_presets::default_cpu_profile(
            &config.machine,
            config.cpu.as_deref()
        )
        .unwrap(),
        "virt"
    );
}

#[test]
fn scalar_options_take_the_last_occurrence() {
    let args = vec![
        "rhetsim".to_string(),
        "-machine".to_string(),
        "virt".to_string(),
        "-m".to_string(),
        "64M".to_string(),
        "--memory=128M".to_string(),
        "--firmware".to_string(),
        "first.bin".to_string(),
        "-bios".to_string(),
        "second.bin".to_string(),
    ];
    let config = parse(&args).expect("parse");
    assert_eq!(config.memory, Some(128 * 1024 * 1024));
    assert_eq!(config.firmware.as_deref(), Some("second.bin"));
}

#[test]
fn parses_virtio_blk_flags() {
    let args = vec![
        "rhetsim".to_string(),
        "-machine".to_string(),
        "virt".to_string(),
        "--virtio-blk".to_string(),
        "disk.img".to_string(),
        "--virtio-blk=other.qcow2".to_string(),
    ];
    let config = parse(&args).expect("parse");
    assert_eq!(config.virtio_blk, vec!["disk.img", "other.qcow2"]);
}

#[test]
fn manifest_attaches_virtio_blk_units() {
    let config = QuickConfig {
        virtio_blk: vec!["disk.img".to_string()],
        memory: Some(512 * 1024 * 1024),
        ..QuickConfig::default()
    };
    let manifest = manifest_for(&config).expect("manifest");
    let unit = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-io-virtio-blk")
        .expect("virtio-blk unit");
    assert_eq!(unit.config["backend"], "file");
    assert_eq!(unit.config["path"], "disk.img");
    let irq_connection = manifest
        .buses
        .iter()
        .find_map(|bus| match bus {
            BusDesc::Irq { connections, .. } => connections
                .iter()
                .find(|connection| connection.from == unit.id),
            _ => None,
        })
        .expect("virtio-blk irq connection");
    assert_eq!(irq_connection.irq, Some(1));
    let target = manifest
        .buses
        .iter()
        .find_map(|bus| match bus {
            BusDesc::Mem { targets, .. } => targets.iter().find(|target| target.unit == unit.id),
            _ => None,
        })
        .expect("bus target");
    assert_eq!(
        target.base,
        0x1000_1000u64 + rhetsim_virtio_api::VIRTIO_MMIO_SIZE
    );
}

#[test]
fn parses_inner_os_flags() {
    let args = vec![
        "rhetsim".to_string(),
        "-machine".to_string(),
        "x86-kvm".to_string(),
        "-kernel".to_string(),
        "bzImage".to_string(),
        "--riscv-soc".to_string(),
        "--inner-os".to_string(),
        "bundle".to_string(),
        "--inner-uart-log=bundle.log".to_string(),
    ];
    let config = parse(&args).expect("parse");
    assert_eq!(config.inner_os.as_deref(), Some("bundle"));
    assert_eq!(config.inner_uart_log.as_deref(), Some("bundle.log"));
}

#[test]
fn parses_riscv_soc_virtio_blk() {
    let args = vec![
        "rhetsim".to_string(),
        "-machine".to_string(),
        "x86-kvm".to_string(),
        "-kernel".to_string(),
        "bzImage".to_string(),
        "--riscv-soc".to_string(),
        "--riscv-soc-virtio-blk".to_string(),
    ];
    let config = parse(&args).expect("parse");
    assert!(config.riscv_soc_virtio_blk);
}

#[test]
fn parses_inner_uart_input() {
    let args = vec![
        "rhetsim".to_string(),
        "-machine".to_string(),
        "x86-kvm".to_string(),
        "-kernel".to_string(),
        "bzImage".to_string(),
        "--riscv-soc".to_string(),
        "--inner-os".to_string(),
        "bundle".to_string(),
        "--inner-uart-input".to_string(),
        "run/inner-uart.in".to_string(),
    ];
    let config = parse(&args).expect("parse");
    assert_eq!(
        config.inner_uart_input.as_deref(),
        Some("run/inner-uart.in")
    );
}

#[test]
fn parses_riscv_soc_vdpa() {
    let args = vec![
        "rhetsim".to_string(),
        "-machine".to_string(),
        "x86-kvm".to_string(),
        "-kernel".to_string(),
        "bzImage".to_string(),
        "--riscv-soc".to_string(),
        "--inner-os".to_string(),
        "bundle".to_string(),
        "--riscv-soc-vdpa".to_string(),
    ];
    let config = parse(&args).expect("parse");
    assert!(config.riscv_soc_vdpa);
}

#[test]
fn parses_riscv_soc_virtio_inner() {
    let args = vec![
        "rhetsim".to_string(),
        "-machine".to_string(),
        "x86-kvm".to_string(),
        "-kernel".to_string(),
        "bzImage".to_string(),
        "--riscv-soc".to_string(),
        "--inner-os".to_string(),
        "bundle".to_string(),
        "--riscv-soc-virtio-inner".to_string(),
    ];
    let config = parse(&args).expect("parse");
    assert!(config.riscv_soc_virtio_inner);
}

#[test]
fn builds_default_manifest() {
    let config = QuickConfig::default();
    let manifest = manifest_for(&config).expect("build");
    assert_eq!(manifest.name, "riscv-virt");
    assert_eq!(
        manifest
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
            .count(),
        2
    );
    let mem = manifest
        .buses
        .iter()
        .find_map(|bus| match bus {
            BusDesc::Mem { targets, .. } => Some(targets),
            _ => None,
        })
        .expect("mem bus");
    assert_eq!(mem.len(), 6);
    let dram = mem
        .iter()
        .find(|target| target.unit == "dram0")
        .expect("dram target");
    assert_eq!(dram.size, Some(64 * 1024 * 1024));
}

#[test]
fn validates_external_dtb_against_overrides() {
    let config = QuickConfig::default();
    let manifest = manifest_for(&config).expect("build");
    let catalog = rhetsim_cli::catalog().expect("catalog");
    let tree = rhetsim_realizer::system_desc::generate_dtb_tree(
        &manifest,
        &catalog,
        &rhetsim_realizer::system_desc::SystemDtbOptions {
            model: Some("rhetsim,riscv-virt".to_string()),
            bootargs: Some(rhetsim_control::builtin_presets::default_bootargs()),
            initrd: None,
        },
    )
    .expect("tree");
    validate_external_dtb(&manifest, &tree, &config).expect("matching DTB");

    let bad_memory = QuickConfig {
        memory: Some(128 * 1024 * 1024),
        ..QuickConfig::default()
    };
    assert!(validate_external_dtb(
        &manifest_for(&bad_memory).expect("manifest"),
        &tree,
        &bad_memory
    )
    .is_err());

    let bad_smp = QuickConfig {
        smp: Some(4),
        ..QuickConfig::default()
    };
    assert!(
        validate_external_dtb(&manifest_for(&bad_smp).expect("manifest"), &tree, &bad_smp).is_err()
    );
}

#[test]
fn cpu_aliases_resolve() {
    for (alias, expected) in [
        ("virt", "virt"),
        ("rv64imac", "virt"),
        ("advanced", "virt"),
        ("rhetsim-rv64-advanced", "virt"),
        ("u74", "u74"),
        ("sifive-u74", "u74"),
        ("c908", "c908"),
        ("c908-full", "c908"),
        ("thead-c908-full", "c908"),
        ("c908v", "c908v"),
        ("c908-v", "c908v"),
        ("thead-c908-v", "c908v"),
    ] {
        let config = QuickConfig {
            cpu: Some(alias.to_string()),
            ..QuickConfig::default()
        };
        assert_eq!(
            rhetsim_control::builtin_presets::default_cpu_profile(
                &config.machine,
                config.cpu.as_deref()
            )
            .unwrap(),
            expected
        );
    }
}

#[test]
fn parses_smp_with_sockets() {
    assert_eq!(parse_smp("4").unwrap(), (4, None));
    assert_eq!(parse_smp("cpus=4").unwrap(), (4, None));
    assert_eq!(parse_smp("4,sockets=2").unwrap(), (4, Some(2)));
    assert_eq!(parse_smp("cpus=4,sockets=2").unwrap(), (4, Some(2)));
    assert_eq!(parse_smp("4,sockets=1").unwrap(), (4, Some(1)));
    assert!(parse_smp("4,sockets=3").is_err());
    assert!(parse_smp("4,sockets=0").is_err());
    assert!(parse_smp("4,sockets=2,sockets=1").is_err());
    assert!(parse_smp("4,sockets=2,cores=2").is_err());
    assert!(parse_smp("4,bogus=2").is_err());
    assert!(parse_smp("0").is_err());
}

#[test]
fn assigns_sockets_in_manifest() {
    let config = parse(&[
        "rhetsim".to_string(),
        "--arch".to_string(),
        "riscv64".to_string(),
        "-smp".to_string(),
        "4,sockets=2".to_string(),
    ])
    .expect("parse");
    assert_eq!(config.sockets, Some(2));
    let manifest = manifest_for(&config).expect("build");
    let cpu_sockets: Vec<u64> = manifest
        .units
        .iter()
        .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
        .map(|unit| unit.config["socket"].as_u64().expect("socket"))
        .collect();
    assert_eq!(cpu_sockets, vec![0, 0, 1, 1]);
}

#[test]
fn default_manifest_has_no_socket_config() {
    let manifest = manifest_for(&QuickConfig::default()).expect("build");
    assert!(manifest
        .units
        .iter()
        .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
        .all(|unit| unit.config.get("socket").is_none()));
}

#[test]
fn quick_parse_requires_arch_or_machine() {
    let error = parse(&["rhetsim".to_string(), "-m".to_string(), "64M".to_string()])
        .expect_err("missing arch");
    assert!(
        error.to_string().contains("missing architecture"),
        "{error}"
    );
}

#[test]
fn arch_selects_default_machine_and_checks_compatibility() {
    let riscv = parse(&[
        "rhetsim".to_string(),
        "--arch".to_string(),
        "riscv64".to_string(),
    ])
    .expect("riscv arch");
    assert_eq!(riscv.machine, "riscv-virt");
    assert_eq!(riscv.arch.as_deref(), Some("riscv64"));

    let alias = parse(&[
        "rhetsim".to_string(),
        "--arch".to_string(),
        "rv64".to_string(),
    ])
    .expect("rv64 alias");
    assert_eq!(alias.machine, "riscv-virt");

    let x86 = parse(&[
        "rhetsim".to_string(),
        "--arch".to_string(),
        "x86_64".to_string(),
    ])
    .expect("x86 arch");
    assert_eq!(x86.machine, "x86-kvm");
    assert_eq!(x86.arch.as_deref(), Some("x86_64"));

    let explicit = parse(&[
        "rhetsim".to_string(),
        "-machine".to_string(),
        "virt".to_string(),
    ])
    .expect("explicit machine");
    assert_eq!(explicit.machine, "virt");
    assert!(explicit.arch.is_none());

    let error = parse(&[
        "rhetsim".to_string(),
        "--arch".to_string(),
        "x86_64".to_string(),
        "-machine".to_string(),
        "virt".to_string(),
    ])
    .expect_err("arch mismatch");
    assert!(
        error.to_string().contains("does not match machine"),
        "{error}"
    );

    let error = parse(&[
        "rhetsim".to_string(),
        "--arch".to_string(),
        "mips64".to_string(),
    ])
    .expect_err("unknown arch");
    assert!(
        error.to_string().contains("unknown architecture"),
        "{error}"
    );
}

#[test]
fn parses_riscv_soc_vf_net() {
    let args = vec![
        "rhetsim".to_string(),
        "-machine".to_string(),
        "x86-kvm".to_string(),
        "-kernel".to_string(),
        "bzImage".to_string(),
        "--riscv-soc-vf-net".to_string(),
        "user".to_string(),
    ];
    let config = parse(&args).expect("parse");
    assert_eq!(config.riscv_soc_vf_net.as_deref(), Some("user"));
}
