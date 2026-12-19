use rhetsim_dtb::riscv::*;
use rhetsim_dtb::DtbOptions;
use rhetsim_dtb::RiscvProfileSource;
use rhetsim_fdt::Fdt;
use rhetsim_manifest::load_from_file;
use rhetsim_manifest::manifest::BusDesc;
use rhetsim_manifest::manifest::Manifest;
use rhetsim_manifest::manifest::UnitDesc;
use std::path::{Path, PathBuf};

fn reference(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../platforms/reference")
        .join(path)
}

fn build(path: &str) -> Fdt {
    let manifest = load_from_file(&reference(path)).expect("load manifest");
    let bytes = DtbBuilder::new(&manifest, &RiscvProfileSource)
        .expect("builder")
        .build()
        .expect("build DTB");
    Fdt::parse(&bytes).expect("parse generated DTB")
}

#[test]
fn builds_riscv_virt_tree() {
    let fdt = build("embedded/riscv-virt/machine.toml");
    assert_eq!(
        fdt.find("/cpus/cpu@0").expect("cpu0").string("riscv,isa"),
        Some("rv64imac")
    );
    assert_eq!(
        fdt.find("/memory@80000000").expect("memory").cells("reg"),
        Some(vec![0, 0x8000_0000, 0, 0x0400_0000])
    );
    let plic = fdt.find("/soc/interrupt-controller@c000000").expect("plic");
    assert_eq!(plic.cells("riscv,ndev"), Some(vec![64]));
    let serial = fdt.find("/soc/serial@10000000").expect("serial");
    let plic_phandle = plic.cells("phandle").expect("plic phandle")[0];
    assert_eq!(serial.cells("interrupt-parent"), Some(vec![plic_phandle]));
}

#[test]
fn include_test_false_omits_syscon_nodes() {
    let manifest =
        load_from_file(&reference("embedded/riscv-virt/machine.toml")).expect("load manifest");
    let default = DtbBuilder::new(&manifest, &RiscvProfileSource)
        .expect("builder")
        .build()
        .expect("default DTB");
    let default = Fdt::parse(&default).expect("parse default");
    assert!(default.find("/test@100000").is_some());

    let options = DtbOptions {
        include_test: false,
        ..DtbOptions::default()
    };
    let bytes = DtbBuilder::new(&manifest, &RiscvProfileSource)
        .expect("builder")
        .options(options)
        .build()
        .expect("child DTB");
    let fdt = Fdt::parse(&bytes).expect("parse child DTB");
    assert!(fdt.find("/cpus/cpu@0").is_some());
    assert!(fdt.find("/test@100000").is_none());
    assert!(fdt.find("/poweroff").is_none());
    assert!(fdt.find("/reboot").is_none());
}

#[test]
fn uart_uses_manifest_irq_and_reg_shift() {
    let manifest = load_from_file(&reference("embedded/canmv-k230/machine.toml")).expect("load");
    let bytes = DtbBuilder::new(&manifest, &RiscvProfileSource)
        .expect("builder")
        .build()
        .expect("build DTB");
    let fdt = Fdt::parse(&bytes).expect("parse");
    let uart = fdt.find("/soc/serial@91400000").expect("K230 uart0");
    assert_eq!(uart.cells("interrupts"), Some(vec![16]));
    assert_eq!(uart.cells("reg-shift"), Some(vec![2]));
    assert_eq!(uart.cells("reg-io-width"), Some(vec![4]));
}

#[test]
fn emits_virtio_mmio_nodes() {
    let mut manifest =
        load_from_file(&reference("server/riscv-virt-advanced/machine.toml")).expect("load");
    manifest.units.push(UnitDesc {
        id: "virtio-blk0".to_string(),
        kind: "rhetsim-io-virtio-blk".to_string(),
        template: None,
        backend: Default::default(),
        timing: Default::default(),
        fidelity: None,
        config: serde_json::json!({
            "backend": "file",
            "path": "disk.img",
        }),
        sub_units: Vec::new(),
        count: None,
        execution: None,
        depends_on: Vec::new(),
    });
    for bus in &mut manifest.buses {
        match bus {
            BusDesc::Mem { targets, .. } => {
                targets.push(rhetsim_manifest::manifest::MemTargetDesc {
                    unit: "virtio-blk0".to_string(),
                    base: 0x1000_1000,
                    size: Some(0x1000),
                    visible_to: None,
                });
            }
            BusDesc::Irq { connections, .. } => {
                connections.push(rhetsim_manifest::manifest::IrqConnectionDesc {
                    from: "virtio-blk0".to_string(),
                    to: "plic0".to_string(),
                    port: Some("irq".to_string()),
                    irq: Some(1),
                });
            }
            _ => {}
        }
    }
    if !manifest
        .buses
        .iter()
        .any(|bus| matches!(bus, BusDesc::Irq { .. }))
    {
        manifest.buses.push(BusDesc::Irq {
            id: "plic-irq".to_string(),
            connections: vec![rhetsim_manifest::manifest::IrqConnectionDesc {
                from: "virtio-blk0".to_string(),
                to: "plic0".to_string(),
                port: Some("irq".to_string()),
                irq: Some(1),
            }],
        });
    }
    let bytes = DtbBuilder::new(&manifest, &RiscvProfileSource)
        .expect("builder")
        .build()
        .expect("build DTB");
    let fdt = Fdt::parse(&bytes).expect("parse");
    let node = fdt
        .find("/soc/virtio_mmio@10001000")
        .expect("virtio-mmio node");
    assert_eq!(
        node.property("compatible")
            .and_then(|property| property.as_strings()),
        Some(vec!["virtio,mmio"])
    );
    assert_eq!(node.cells("reg"), Some(vec![0, 0x1000_1000, 0, 0x1000]));
    assert_eq!(node.cells("interrupts"), Some(vec![1]));
    let plic = fdt.find("/soc/interrupt-controller@c000000").expect("plic");
    let phandle = plic.cells("phandle").expect("plic phandle")[0];
    assert_eq!(node.cells("interrupt-parent"), Some(vec![phandle]));
}

#[test]
fn emits_syscon_reset_nodes() {
    let fdt = build("server/riscv-virt-advanced/machine.toml");
    let test = fdt.find("/test@100000").expect("test finisher node");
    assert_eq!(
        test.property("compatible")
            .and_then(|property| property.as_strings()),
        Some(vec!["sifive,test1", "sifive,test0", "syscon"])
    );
    assert_eq!(test.cells("reg"), Some(vec![0, 0x10_0000, 0, 0x1000]));
    let phandle = test.cells("phandle").expect("test phandle")[0];

    let poweroff = fdt.find("/poweroff").expect("poweroff node");
    assert_eq!(
        poweroff
            .property("compatible")
            .and_then(|property| property.as_strings()),
        Some(vec!["syscon-poweroff"])
    );
    assert_eq!(poweroff.cells("regmap"), Some(vec![phandle]));
    assert_eq!(poweroff.cells("offset"), Some(vec![0]));
    assert_eq!(poweroff.cells("value"), Some(vec![0x5555]));

    let reboot = fdt.find("/reboot").expect("reboot node");
    assert_eq!(
        reboot
            .property("compatible")
            .and_then(|property| property.as_strings()),
        Some(vec!["syscon-reboot"])
    );
    assert_eq!(reboot.cells("regmap"), Some(vec![phandle]));
    assert_eq!(reboot.cells("offset"), Some(vec![0]));
    assert_eq!(reboot.cells("value"), Some(vec![0x7777]));
}

#[test]
fn builds_every_profile() {
    for (path, prefix) in [
        ("server/riscv-virt-advanced/machine.toml", "rv64imafdc"),
        ("embedded/visionfive2/machine.toml", "rv64gc"),
        ("embedded/c908-full/machine.toml", "rv64imafdc"),
    ] {
        let fdt = build(path);
        let isa = fdt
            .find("/cpus/cpu@0")
            .expect("cpu0")
            .string("riscv,isa")
            .expect("isa");
        assert!(isa.starts_with(prefix), "{path}: {isa}");
    }
}

#[test]
fn builds_per_hart_isa_from_profiles() {
    let mut manifest = load_from_file(&reference("embedded/c908-full/machine.toml")).expect("load");
    let mut cpus: Vec<&mut UnitDesc> = manifest
        .units
        .iter_mut()
        .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
        .collect();
    assert_eq!(cpus.len(), 2);
    cpus[1].config["cpu_type"] = serde_json::Value::String("thead-c908-v".to_string());

    let bytes = DtbBuilder::new(&manifest, &RiscvProfileSource)
        .expect("builder")
        .build()
        .expect("build DTB");
    let fdt = Fdt::parse(&bytes).expect("parse");
    let cpu0 = fdt
        .find("/cpus/cpu@0")
        .expect("cpu0")
        .string("riscv,isa")
        .expect("isa0");
    let cpu1 = fdt
        .find("/cpus/cpu@1")
        .expect("cpu1")
        .string("riscv,isa")
        .expect("isa1");
    assert!(cpu0.starts_with("rv64imafdc_"), "{cpu0}");
    assert!(cpu1.starts_with("rv64imafdcv_"), "{cpu1}");
    assert_ne!(cpu0, cpu1);
}

#[test]
fn roundtrips_generated_tree() {
    let manifest = load_from_file(&reference("embedded/riscv-virt/machine.toml")).expect("load");
    let bytes = DtbBuilder::new(&manifest, &RiscvProfileSource)
        .expect("builder")
        .build()
        .expect("build");
    let parsed = Fdt::parse(&bytes).expect("parse");
    let again = parsed.to_bytes().expect("serialize");
    let parsed_again = Fdt::parse(&again).expect("parse again");
    assert_eq!(parsed, parsed_again);
    assert!(parsed.to_dts().contains("riscv,isa = \"rv64imac\""));
}

#[test]
fn patches_chosen_on_generated_tree() {
    let manifest = load_from_file(&reference("embedded/riscv-virt/machine.toml")).expect("load");
    let mut fdt = Fdt::parse(
        &DtbBuilder::new(&manifest, &RiscvProfileSource)
            .expect("builder")
            .build()
            .expect("build"),
    )
    .expect("parse");
    fdt.patch_chosen(&rhetsim_fdt::ChosenPatch {
        bootargs: Some("console=ttyS0".into()),
        initrd: Some((0x8100_0000, 0x8100_1000)),
    })
    .expect("patch");
    let chosen = fdt.find("/chosen").expect("chosen");
    assert_eq!(chosen.string("bootargs"), Some("console=ttyS0"));
    assert_eq!(
        chosen.cells("linux,initrd-start"),
        Some(vec![0, 0x8100_0000])
    );
}

/// Reference manifest with the CPU units replaced by `sockets.len()`
/// socket-assigned harts; CLINT/PLIC are widened to match.
fn socketed_manifest(sockets: &[u32]) -> Manifest {
    let mut manifest =
        load_from_file(&reference("embedded/riscv-virt/machine.toml")).expect("load manifest");
    let cpu_template = manifest
        .units
        .iter()
        .find(|unit| unit.kind == "rhetsim-cpu-riscv")
        .expect("cpu template")
        .clone();
    manifest
        .units
        .retain(|unit| unit.kind != "rhetsim-cpu-riscv");
    for (index, socket) in sockets.iter().enumerate() {
        let mut cpu = cpu_template.clone();
        cpu.id = format!("rv-core{index}");
        cpu.config["socket"] = serde_json::json!(*socket);
        manifest.units.push(cpu);
    }
    let cpu_count = sockets.len() as u64;
    for unit in &mut manifest.units {
        match unit.kind.as_str() {
            "rhetsim-intc-clint" => unit.config["num_harts"] = serde_json::json!(cpu_count),
            "rhetsim-intc-plic" => unit.config["num_contexts"] = serde_json::json!(cpu_count * 2),
            _ => {}
        }
    }
    manifest
}

fn build_with_sockets(sockets: &[u32]) -> Fdt {
    let manifest = socketed_manifest(sockets);
    let bytes = DtbBuilder::new(&manifest, &RiscvProfileSource)
        .expect("builder")
        .build()
        .expect("build DTB");
    Fdt::parse(&bytes).expect("parse generated DTB")
}

fn build_error(manifest: &Manifest) -> String {
    DtbBuilder::new(manifest, &RiscvProfileSource)
        .expect("builder")
        .build()
        .expect_err("expected DTB error")
        .to_string()
}

#[test]
fn rejects_undersized_clint_for_multiple_cpus() {
    let mut manifest = socketed_manifest(&[0, 0]);
    for unit in &mut manifest.units {
        if unit.kind == "rhetsim-intc-clint" {
            unit.config["num_harts"] = serde_json::json!(1);
        }
    }
    let error = build_error(&manifest);
    assert!(
        error.contains("CLINT num_harts 1 is smaller than the 2 CPU units"),
        "{error}"
    );
}

#[test]
fn rejects_undersized_plic_for_multiple_cpus() {
    let mut manifest = socketed_manifest(&[0, 0]);
    for unit in &mut manifest.units {
        if unit.kind == "rhetsim-intc-plic" {
            unit.config["num_contexts"] = serde_json::json!(2);
        }
    }
    let error = build_error(&manifest);
    assert!(
        error.contains("PLIC num_contexts 2 is smaller than 2 x 2 harts"),
        "{error}"
    );
}

#[test]
fn builds_multi_socket_cpu_map() {
    let fdt = build_with_sockets(&[0, 0, 1, 1]);
    for path in [
        "/cpus/cpu-map/socket0/cluster0/core0",
        "/cpus/cpu-map/socket0/cluster0/core1",
        "/cpus/cpu-map/socket1/cluster0/core0",
        "/cpus/cpu-map/socket1/cluster0/core1",
    ] {
        assert!(fdt.find(path).is_some(), "missing {path}");
    }
    // Core ids restart per socket and the socket nodes replace the
    // single-socket cluster directly under cpu-map.
    assert!(fdt.find("/cpus/cpu-map/socket0/cluster0/core2").is_none());
    assert!(fdt.find("/cpus/cpu-map/cluster0").is_none());

    let cpu0_phandle = fdt
        .find("/cpus/cpu@0")
        .expect("cpu0")
        .cells("phandle")
        .expect("cpu0 phandle")[0];
    assert_eq!(
        fdt.find("/cpus/cpu-map/socket0/cluster0/core0")
            .expect("socket0 core0")
            .cells("cpu"),
        Some(vec![cpu0_phandle])
    );
    let cpu2_phandle = fdt
        .find("/cpus/cpu@2")
        .expect("cpu2")
        .cells("phandle")
        .expect("cpu2 phandle")[0];
    assert_eq!(
        fdt.find("/cpus/cpu-map/socket1/cluster0/core0")
            .expect("socket1 core0")
            .cells("cpu"),
        Some(vec![cpu2_phandle])
    );
}

#[test]
fn single_socket_puts_cluster_under_cpu_map() {
    let fdt = build_with_sockets(&[0, 0]);
    assert!(fdt.find("/cpus/cpu-map/cluster0/core0").is_some());
    assert!(fdt.find("/cpus/cpu-map/cluster0/core1").is_some());
    assert!(fdt.find("/cpus/cpu-map/socket0").is_none());
}

#[test]
fn manifest_has_no_cpu_map() {
    let fdt = build("embedded/riscv-virt/machine.toml");
    assert!(fdt.find("/cpus/cpu-map").is_none());
    assert!(fdt
        .find("/cpus/cpu@0")
        .expect("cpu0")
        .cells("phandle")
        .is_none());
}

#[test]
fn rejects_partial_socket_assignment() {
    let mut manifest = socketed_manifest(&[0, 0]);
    let cpu = manifest
        .units
        .iter_mut()
        .find(|unit| unit.id == "rv-core1")
        .expect("rv-core1");
    cpu.config
        .as_object_mut()
        .expect("cpu config object")
        .remove("socket");
    let error = build_error(&manifest);
    assert!(error.contains("rv-core1"), "{error}");
    assert!(error.contains("has no 'socket'"), "{error}");
}

#[test]
fn rejects_non_contiguous_socket_ids() {
    let error = build_error(&socketed_manifest(&[0, 2, 0, 2]));
    assert!(error.contains("contiguously"), "{error}");
    assert!(error.contains("socket 1"), "{error}");
}

#[test]
fn rejects_non_integer_socket_id() {
    let mut manifest = socketed_manifest(&[0, 0]);
    let cpu = manifest
        .units
        .iter_mut()
        .find(|unit| unit.id == "rv-core0")
        .expect("rv-core0");
    cpu.config["socket"] = serde_json::json!("zero");
    let error = build_error(&manifest);
    assert!(error.contains("unsigned integer"), "{error}");
}
