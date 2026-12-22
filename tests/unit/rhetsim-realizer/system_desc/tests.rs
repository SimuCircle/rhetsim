use rhetsim_fdt::Fdt;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::system_desc::{
    PropValue, SystemDescCtx, SystemDescFormats, SystemDescSink, SystemDescUnit, SystemDescriber,
};
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentRole};
use rhetsim_manifest::load_from_file;
use rhetsim_manifest::manifest::{BusDesc, Manifest, UnitDesc};
use rhetsim_manifest::Expander;
use rhetsim_realizer::system_desc::{generate_dtb_tree, SystemDtbOptions};
use std::path::{Path, PathBuf};

fn reference(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../platforms/cpu")
        .join(path)
}

fn catalog() -> rhetsim_kit::ComponentCatalog {
    rhetsim_cli::catalog().expect("catalog")
}

fn options(model: &str) -> SystemDtbOptions {
    SystemDtbOptions {
        model: Some(model.to_string()),
        bootargs: None,
        initrd: None,
    }
}

fn build(path: &str) -> Fdt {
    let manifest = load_from_file(&reference(path)).expect("load manifest");
    generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,riscv-virt"))
        .unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn build_error(manifest: &Manifest) -> String {
    generate_dtb_tree(manifest, &catalog(), &options("rhetsim,riscv-virt"))
        .expect_err("expected DTB error")
        .to_string()
}

#[test]
fn builds_riscv_virt_tree() {
    let fdt = build("embedded/riscv-virt/machine.toml");
    assert_eq!(
        fdt.find("/").and_then(|root| root.string("compatible")),
        Some("riscv-virtio")
    );
    assert_eq!(
        fdt.find("/").and_then(|root| root.string("model")),
        Some("rhetsim,riscv-virt")
    );
    assert_eq!(
        fdt.find("/cpus/cpu@0")
            .and_then(|cpu| cpu.string("riscv,isa")),
        Some("rv64imafdc_zicsr_zifencei_zba_zbb_zbc_zbs_zbkc_zkt_zicbom_zicboz_zihintpause_svinval_svnapot_svpbmt_sstc_sscofpmf")
    );
    assert_eq!(
        fdt.find("/memory@80000000")
            .and_then(|memory| memory.cells("reg")),
        Some(vec![0, 0x8000_0000, 0, 0x0400_0000])
    );
    let plic = fdt.find("/soc/interrupt-controller@c000000").expect("plic");
    assert_eq!(plic.cells("riscv,ndev"), Some(vec![64]));
    let plic_phandle = plic.cells("phandle").expect("plic phandle")[0];
    let serial = fdt.find("/soc/serial@10000000").expect("serial");
    assert_eq!(serial.cells("interrupt-parent"), Some(vec![plic_phandle]));
    assert_eq!(serial.cells("interrupts"), Some(vec![10]));
    assert_eq!(serial.cells("clock-frequency"), Some(vec![3_686_400]));
    assert_eq!(serial.cells("reg-shift"), Some(vec![0]));
    assert_eq!(serial.cells("reg-io-width"), Some(vec![1]));
    assert_eq!(
        fdt.find("/chosen")
            .and_then(|chosen| chosen.string("stdout-path")),
        Some("/soc/serial@10000000")
    );
    assert_eq!(
        fdt.find("/chosen")
            .and_then(|chosen| chosen.cells("linux,initrd-start")),
        Some(vec![0, 0])
    );
    let clint = fdt.find("/soc/clint@2000000").expect("clint");
    assert_eq!(clint.string("compatible"), Some("riscv,clint0"));
    assert_eq!(clint.cells("reg"), Some(vec![0, 0x0200_0000, 0, 0x1_0000]));
    let cpu0_intc = fdt
        .find("/cpus/cpu@0/interrupt-controller")
        .expect("cpu0 intc");
    let intc_phandle = cpu0_intc.cells("phandle").expect("intc phandle")[0];
    let cpu1_intc = fdt
        .find("/cpus/cpu@1/interrupt-controller")
        .expect("cpu1 intc");
    let cpu1_phandle = cpu1_intc.cells("phandle").expect("intc1 phandle")[0];
    assert_eq!(
        clint.cells("interrupts-extended"),
        Some(vec![
            intc_phandle,
            3,
            intc_phandle,
            7,
            cpu1_phandle,
            3,
            cpu1_phandle,
            7
        ])
    );
    assert!(fdt.find("/test@100000").is_some());
    assert!(fdt.find("/poweroff").is_some());
    assert!(fdt.find("/reboot").is_some());
    // The virtio-mmio default node is absent when no virtio unit exists.
    assert!(fdt.find("/soc/virtio_mmio@10001000").is_none());
}

#[test]
fn builds_k230_uart_and_per_hart_isa() {
    let fdt = build("embedded/canmv-k230/machine.toml");
    assert!(fdt
        .find("/cpus/cpu@0")
        .and_then(|cpu| cpu.string("riscv,isa"))
        .unwrap_or("")
        .starts_with("rv64imafdc"));
    let big = fdt
        .find("/cpus/cpu@1")
        .and_then(|cpu| cpu.string("riscv,isa"))
        .unwrap_or("");
    assert!(big.starts_with("rv64imafdc_"), "{big}");
    assert!(
        !big.starts_with("rv64imafdcv"),
        "partial V is not advertised: {big}"
    );
    let uart = fdt.find("/soc/serial@91400000").expect("K230 uart0");
    assert_eq!(uart.cells("interrupts"), Some(vec![16]));
    assert_eq!(uart.cells("reg-shift"), Some(vec![2]));
    assert_eq!(uart.cells("reg-io-width"), Some(vec![4]));
    assert_eq!(
        fdt.find("/chosen")
            .and_then(|chosen| chosen.string("stdout-path")),
        Some("/soc/serial@91400000")
    );
}

#[test]
fn emits_virtio_mmio_nodes() {
    let mut manifest =
        load_from_file(&reference("embedded/riscv-virt/machine.toml")).expect("load");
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
    let mut connected = false;
    for bus in &mut manifest.buses {
        if let BusDesc::Irq { connections, .. } = bus {
            connections.push(rhetsim_manifest::manifest::IrqConnectionDesc {
                from: "virtio-blk0".to_string(),
                to: "plic0".to_string(),
                port: Some("irq".to_string()),
                irq: Some(1),
            });
            connected = true;
        }
    }
    if !connected {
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
    let fdt =
        generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,riscv-virt")).expect("tree");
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
    let fdt = build("embedded/riscv-virt/machine.toml");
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
        ("embedded/riscv-virt/machine.toml", "rv64imafdc"),
        ("embedded/visionfive2/machine.toml", "rv64gc"),
        ("embedded/c908/machine.toml", "rv64imafdc"),
    ] {
        let fdt = build(path);
        let isa = fdt
            .find("/cpus/cpu@0")
            .and_then(|cpu| cpu.string("riscv,isa"))
            .expect("isa");
        assert!(isa.starts_with(prefix), "{path}: {isa}");
    }
}

#[test]
fn builds_per_hart_isa_from_profiles() {
    let mut manifest = load_from_file(&reference("embedded/c908/machine.toml")).expect("load");
    let mut cpus: Vec<&mut UnitDesc> = manifest
        .units
        .iter_mut()
        .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
        .collect();
    assert_eq!(cpus.len(), 2);
    cpus[1].config["cpu_type"] = serde_json::Value::String("c908v".to_string());

    let fdt =
        generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,riscv-virt")).expect("tree");
    let cpu0 = fdt
        .find("/cpus/cpu@0")
        .and_then(|cpu| cpu.string("riscv,isa"))
        .expect("isa0");
    let cpu1 = fdt
        .find("/cpus/cpu@1")
        .and_then(|cpu| cpu.string("riscv,isa"))
        .expect("isa1");
    assert!(cpu0.starts_with("rv64imafdc_"), "{cpu0}");
    assert!(cpu1.starts_with("rv64imafdc_"), "{cpu1}");
    assert!(!cpu1.starts_with("rv64imafdcv_"), "{cpu1}");
    // c908v's partial V implementation is intentionally not advertised in
    // riscv,isa; both harts therefore carry the c908 ISA string.
    assert_eq!(cpu0, cpu1);
}

#[test]
fn domain_without_finisher_unit_omits_syscon_nodes() {
    let mut manifest =
        load_from_file(&reference("embedded/riscv-virt/machine.toml")).expect("load manifest");
    manifest
        .units
        .retain(|unit| unit.kind != "rhetsim-misc-sifive-test");
    let fdt =
        generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,riscv-virt")).expect("tree");
    assert!(fdt.find("/test@100000").is_none());
    assert!(fdt.find("/poweroff").is_none());
    assert!(fdt.find("/reboot").is_none());
    assert!(fdt.find("/cpus/cpu@0").is_some());
}

#[test]
fn chosen_carries_bootargs_and_initrd() {
    let manifest = load_from_file(&reference("embedded/riscv-virt/machine.toml")).expect("load");
    let fdt = generate_dtb_tree(
        &manifest,
        &catalog(),
        &SystemDtbOptions {
            model: Some("rhetsim,riscv-virt".to_string()),
            bootargs: Some("console=ttyS0".to_string()),
            initrd: Some((0x8100_0000, 0x8100_1000)),
        },
    )
    .expect("tree");
    let chosen = fdt.find("/chosen").expect("chosen");
    assert_eq!(chosen.string("bootargs"), Some("console=ttyS0"));
    assert_eq!(
        chosen.cells("linux,initrd-start"),
        Some(vec![0, 0x8100_0000])
    );
    assert_eq!(chosen.cells("linux,initrd-end"), Some(vec![0, 0x8100_1000]));
}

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
    generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,riscv-virt"))
        .expect("generated tree")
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
    assert!(fdt.find("/cpus/cpu-map/socket0/cluster0/core2").is_none());
    assert!(fdt.find("/cpus/cpu-map/cluster0").is_none());

    let cpu0_phandle = fdt
        .find("/cpus/cpu@0")
        .and_then(|cpu| cpu.cells("phandle"))
        .expect("cpu0 phandle")[0];
    assert_eq!(
        fdt.find("/cpus/cpu-map/socket0/cluster0/core0")
            .and_then(|core| core.cells("cpu")),
        Some(vec![cpu0_phandle])
    );
    let cpu2_phandle = fdt
        .find("/cpus/cpu@2")
        .and_then(|cpu| cpu.cells("phandle"))
        .expect("cpu2 phandle")[0];
    assert_eq!(
        fdt.find("/cpus/cpu-map/socket1/cluster0/core0")
            .and_then(|core| core.cells("cpu")),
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
        .and_then(|cpu| cpu.cells("phandle"))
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

#[test]
fn arm_cpu_describer_contributes_cpu_nodes() {
    let manifest: Manifest = toml::from_str(
        r#"
name = "arm-test"
[[units]]
id = "arm0"
kind = "rhetsim-cpu-arm"
"#,
    )
    .expect("manifest");
    let fdt = generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,arm-virt"))
        .expect("ARM CPU describer contributes DTB nodes");
    let cpu = fdt.find("/cpus/cpu@0").expect("cpu@0 node");
    assert_eq!(cpu.string("device_type"), Some("cpu"));
    assert_eq!(cpu.string("compatible"), Some("arm,cortex-a53"));
}

struct VirtualCpuDescriber;

impl SystemDescriber for VirtualCpuDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> RhetResult<()> {
        out.add_node("/")?;
        out.set_property("/", "compatible", PropValue::string("virtual,cpu"))?;
        out.add_node("/cpus")?;
        for (index, hart) in ctx.harts().into_iter().enumerate() {
            out.add_node(&format!("/cpus/cpu@{index}"))?;
            out.set_property(
                &format!("/cpus/cpu@{index}"),
                "reg",
                PropValue::cells(&[index as u32]),
            )?;
            out.set_property(
                &format!("/cpus/cpu@{index}"),
                "model",
                PropValue::string(&hart.id),
            )?;
        }
        Ok(())
    }
}

fn virtual_class() -> ComponentClass {
    ComponentClass::builder("test-virtual-cpu", ComponentCategory::Cpu)
        .explicit_caps(rhetsim_kit::unit::UnitCaps::EXECUTABLE)
        .roles(&[
            ComponentRole::Executable,
            ComponentRole::BootProtocol,
            ComponentRole::SystemDescriber,
        ])
        .system_describer(|_unit: &SystemDescUnit| Ok(Box::new(VirtualCpuDescriber)))
        .unit_factory(|_ctx| {
            Err(rhetsim_kit::error::RhetError::InvalidConfig(
                "virtual test class does not instantiate units".to_string(),
            ))
        })
        .build()
        .expect("virtual class")
}

#[test]
fn virtual_cpu_describer_works_without_platform_changes() {
    let mut catalog = rhetsim_kit::ComponentCatalog::new();
    catalog.insert(virtual_class()).expect("insert class");
    let manifest: Manifest = toml::from_str(
        r#"
name = "virtual"
[[units]]
id = "vcpu0"
kind = "test-virtual-cpu"
"#,
    )
    .expect("manifest");
    let tree =
        generate_dtb_tree(&manifest, &catalog, &options("virtual,board")).expect("virtual tree");
    let expanded = Expander::new().expand(&manifest).expect("expand");
    assert_eq!(expanded.domains.len(), 1);
    assert_eq!(
        tree.find("/").and_then(|root| root.string("compatible")),
        Some("virtual,cpu")
    );
    assert_eq!(
        tree.find("/cpus/cpu@0").and_then(|cpu| cpu.string("model")),
        Some("vcpu0")
    );
}

#[test]
fn external_plugin_mmio_without_describer_is_skipped_without_error() {
    let mut catalog = rhetsim_kit::ComponentCatalog::new();
    catalog.insert(virtual_class()).expect("insert class");
    let external = ComponentClass::builder("test-external-mmio", ComponentCategory::Io)
        .explicit_caps(rhetsim_kit::unit::UnitCaps::ADDRESSABLE)
        .roles(&[ComponentRole::MmioDevice])
        .source(rhetsim_kit::ComponentSource::External)
        .unit_factory(|_ctx| {
            Err(rhetsim_kit::error::RhetError::InvalidConfig(
                "virtual test class does not instantiate units".to_string(),
            ))
        })
        .build()
        .expect("external class");
    catalog.insert(external).expect("insert external class");
    let manifest: Manifest = toml::from_str(
        r#"
name = "virtual"
[[units]]
id = "vcpu0"
kind = "test-virtual-cpu"

[[units]]
id = "ext0"
kind = "test-external-mmio"
[units.config]
base = 0x1000
"#,
    )
    .expect("manifest");
    let tree = generate_dtb_tree(&manifest, &catalog, &options("virtual,board"))
        .expect("external class without describer must be skipped, not fail");
    assert!(tree.find("/soc/ext@1000").is_none());
}

#[test]
fn arm_platform_describer_emits_cpu_gic_and_timer_nodes() {
    let manifest: Manifest = toml::from_str(
        r#"
name = "arm-virtual-platform"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 0x80000000
size_mb = 64

[[units]]
id = "gic0"
kind = "rhetsim-intc-gicv3"
[units.config]
base = 0x08000000
num_cpus = 2

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-arm"
[units.config]
mem_base = 0x80000000

[[units]]
id = "cpu1"
kind = "rhetsim-cpu-arm"
[units.config]
mem_base = 0x80000000
cpu = "cortex-a72"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
[units.config]
base = 0x10000000

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["cpu0", "cpu1"]
targets = [
  { unit = "dram0", base = 0x80000000, size = 67108864 },
  { unit = "gic0", base = 0x08000000, size = 196608 },
  { unit = "uart0", base = 0x10000000, size = 4096 },
]

[[buses]]
kind = "irq"
id = "irq-bus"
connections = [{ from = "uart0", to = "gic0", irq = 33 }]
"#,
    )
    .expect("ARM manifest");
    let fdt = generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,arm-virt"))
        .expect("generate ARM platform DTB");
    assert_eq!(
        fdt.find("/").and_then(|root| root.string("compatible")),
        Some("arm,virt")
    );
    let gic = fdt
        .find("/soc/interrupt-controller@8000000")
        .expect("GICv3 node");
    assert_eq!(gic.string("compatible"), Some("arm,gic-v3"));
    assert!(gic.property("interrupt-controller").is_some());
    assert_eq!(gic.cells("#interrupt-cells"), Some(vec![3]));
    assert_eq!(
        gic.cells("reg"),
        Some(vec![0, 0x0800_0000, 0, 0x10000, 0, 0x0801_0000, 0, 0x40000])
    );
    let gic_phandle = gic.cells("phandle").expect("GIC phandle")[0];
    assert_ne!(gic_phandle, 0);

    let timer = fdt.find("/timer").expect("timer node");
    assert_eq!(timer.string("compatible"), Some("arm,armv8-timer"));
    assert!(timer.property("always-on").is_some());
    assert_eq!(timer.cells("interrupt-parent"), Some(vec![gic_phandle]));
    assert_eq!(
        timer.cells("interrupts"),
        Some(vec![1, 13, 4, 1, 14, 4, 1, 11, 4, 1, 10, 4])
    );

    let cpu0 = fdt.find("/cpus/cpu@0").expect("cpu@0");
    assert_eq!(cpu0.string("compatible"), Some("arm,cortex-a53"));
    assert_eq!(cpu0.string("enable-method"), Some("spin-table"));
    assert_eq!(cpu0.cells("reg"), Some(vec![0]));
    assert_eq!(cpu0.cells("cpu-release-addr"), Some(vec![0, 0x8000_1000]));
    let cpu1 = fdt.find("/cpus/cpu@1").expect("cpu@1");
    assert_eq!(cpu1.string("compatible"), Some("arm,cortex-a72"));
    assert_eq!(cpu1.string("enable-method"), Some("spin-table"));
    assert_eq!(cpu1.cells("reg"), Some(vec![1]));
    assert_eq!(cpu1.cells("cpu-release-addr"), Some(vec![0, 0x8000_1008]));
    assert_eq!(
        fdt.find("/memory@80000000")
            .and_then(|memory| memory.cells("reg")),
        Some(vec![0, 0x8000_0000, 0, 0x0400_0000])
    );
    let serial = fdt.find("/soc/serial@10000000").expect("serial node");
    assert_eq!(serial.cells("interrupt-parent"), Some(vec![gic_phandle]));
    assert_eq!(
        serial.cells("interrupts"),
        Some(vec![0, 1, 4]),
        "UART IRQ 33 encodes as GIC SPI 1 from the provider spec"
    );
}

#[test]
fn gic_describer_rejects_fewer_cpus_than_harts() {
    let manifest: Manifest = toml::from_str(
        r#"
name = "arm-gic-too-few-cpus"

[[units]]
id = "gic0"
kind = "rhetsim-intc-gicv3"
[units.config]
base = 0x08000000
num_cpus = 1

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-arm"
[units.config]
mem_base = 0x80000000

[[units]]
id = "cpu1"
kind = "rhetsim-cpu-arm"
[units.config]
mem_base = 0x80000000
"#,
    )
    .expect("manifest");
    let error = build_error(&manifest);
    assert!(
        error.contains("GICv3 'gic0' num_cpus 1 is smaller than the 2 CPU units"),
        "{error}"
    );
}

#[test]
fn multi_irq_unit_describes_every_line() {
    let manifest: Manifest = toml::from_str(
        r#"
name = "arm-multi-irq"

[[units]]
id = "gic0"
kind = "rhetsim-intc-gicv3"
[units.config]
base = 0x08000000
num_cpus = 1

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-arm"
[units.config]
mem_base = 0x80000000

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
[units.config]
base = 0x10000000

[[buses]]
kind = "irq"
id = "irq-bus"
connections = [
  { from = "uart0", to = "gic0", irq = 33 },
  { from = "uart0", to = "gic0", irq = 35 },
]
"#,
    )
    .expect("manifest");
    let fdt =
        generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,arm-multi")).expect("tree");
    let serial = fdt.find("/soc/serial@10000000").expect("serial");
    assert_eq!(
        serial.cells("interrupts"),
        Some(vec![0, 1, 4, 0, 3, 4]),
        "both routed lines are emitted as GIC specifiers"
    );
}

#[test]
fn arm_psci_enable_method_omits_spin_table_mailbox() {
    let manifest: Manifest = toml::from_str(
        r#"
name = "arm-psci"
[[units]]
id = "cpu0"
kind = "rhetsim-cpu-arm"
[units.config]
enable_method = "psci"
"#,
    )
    .expect("manifest");
    let fdt = generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,arm-psci"))
        .expect("generate DTB");
    let cpu = fdt.find("/cpus/cpu@0").expect("cpu@0");
    assert_eq!(cpu.string("enable-method"), Some("psci"));
    assert!(cpu.cells("cpu-release-addr").is_none());
}

#[test]
fn pci_dt_plic_interrupt_map_mask_and_ranges() {
    let mut manifest =
        load_from_file(&reference("embedded/riscv-virt/machine.toml")).expect("load manifest");
    manifest.units.push(UnitDesc {
        id: "pci0".to_string(),
        kind: "rhetsim-bus-pci".to_string(),
        template: None,
        backend: Default::default(),
        timing: Default::default(),
        fidelity: None,
        config: serde_json::json!({
            "ecam_base": 0x3000_0000u64,
            "ecam_size": 0x0100_0000u64,
            "mmio_base": 0x4000_0000u64,
            "mmio_size": 0x1000_0000u64,
            "intx_irq_base": 32,
        }),
        sub_units: Vec::new(),
        count: None,
        execution: None,
        depends_on: Vec::new(),
    });
    let fdt = generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,pci-plic")).expect("tree");
    let plic = fdt.find("/soc/interrupt-controller@c000000").expect("plic");
    let phandle = plic.cells("phandle").expect("plic phandle")[0];
    let pci = fdt.find("/pci@30000000").expect("PCI node");
    assert_eq!(pci.cells("#interrupt-cells"), Some(vec![1]));
    assert_eq!(pci.cells("interrupt-map-mask"), Some(vec![0xf800, 0, 0, 7]));
    let ranges = pci.cells("ranges").expect("ranges");
    assert_eq!(
        ranges,
        vec![0x0200_0000, 0, 0x4000_0000, 0, 0x4000_0000, 0, 0x1000_0000]
    );
    let map = pci.cells("interrupt-map").expect("interrupt-map");
    // 7 root ports x 4 INTx pins x (3 addr + 1 pin + 1 phandle + 1 PLIC cell).
    assert_eq!(map.len(), 7 * 4 * 6);
    assert_eq!(&map[0..6], &[0x2000, 0, 0, 1, phandle, 32]);
    assert_eq!(&map[6..12], &[0x2000, 0, 0, 2, phandle, 33]);
    assert_eq!(&map[24..30], &[0x4000, 0, 0, 1, phandle, 36]);
}

#[test]
fn pci_dt_gicv3_interrupt_specifiers_and_64bit_range() {
    let manifest: Manifest = toml::from_str(
        r#"
name = "arm-pci-dt"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 0x80000000
size_mb = 16

[[units]]
id = "gic0"
kind = "rhetsim-intc-gicv3"
[units.config]
base = 0x08000000
num_cpus = 1

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-arm"
[units.config]
mem_base = 0x80000000

[[units]]
id = "pci0"
kind = "rhetsim-bus-pci"
[units.config]
ecam_base = 0x30000000
ecam_size = 0x01000000
mmio_base = 0x40000000
mmio_size = 0x10000000
mmio64_base = 0x100000000
mmio64_size = 0x20000000
intx_irq_base = 32
"#,
    )
    .expect("ARM PCI manifest");
    let fdt = generate_dtb_tree(&manifest, &catalog(), &options("rhetsim,arm-pci")).expect("tree");
    let gic = fdt
        .find("/soc/interrupt-controller@8000000")
        .expect("GIC node");
    let phandle = gic.cells("phandle").expect("GIC phandle")[0];
    let pci = fdt.find("/pci@30000000").expect("PCI node");
    assert_eq!(pci.cells("#interrupt-cells"), Some(vec![1]));
    assert_eq!(pci.cells("interrupt-map-mask"), Some(vec![0xf800, 0, 0, 7]));
    let ranges = pci.cells("ranges").expect("ranges");
    assert_eq!(
        ranges,
        vec![
            0x0200_0000,
            0,
            0x4000_0000,
            0,
            0x4000_0000,
            0,
            0x1000_0000,
            0x4300_0000,
            1,
            0,
            1,
            0,
            0,
            0x2000_0000,
        ]
    );
    let map = pci.cells("interrupt-map").expect("interrupt-map");
    // 7 root ports x 4 pins x (3 addr + 1 pin + 1 phandle + 3 GIC cells).
    assert_eq!(map.len(), 7 * 4 * 8);
    // INTID 32 -> SPI 0 (type 0, number 0, level-high 4).
    assert_eq!(&map[0..8], &[0x2000, 0, 0, 1, phandle, 0, 0, 4]);
    // INTID 33 -> SPI 1.
    assert_eq!(&map[8..16], &[0x2000, 0, 0, 2, phandle, 0, 1, 4]);
}
