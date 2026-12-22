//! F1.9.1b — pure boot asset planning and active-child policy.

use rhetsim_core::unit::UnitCaps;
use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::{
    ComponentBehavior, ComponentCategory, ComponentClass, ComponentRole, MemoryBehavior,
};
use rhetsim_manifest::loader::load_document_from_str;
use rhetsim_manifest::{AssetKind, ManifestDocument};
use rhetsim_realizer::{plan_boot_assets, BootDescSource, BootDomainRole};
use std::path::Path;

const ROOT_UNITS: &str = r#"
[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[domains.buses]]
kind = "mem"
id = "sys-bus"
initiators = []
targets = []
"#;

const CHILD_UNITS: &str = r#"
[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[domains.units.config]
base = 0x90000000
size_mb = 1

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"
[domains.units.config]
base = 0x94000000
num_harts = 1

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"
[domains.units.config]
base = 0x95000000
num_sources = 8
num_contexts = 2

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"
[domains.units.config]
base = 0x96000000

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
[domains.units.config]
mem_base = 0x90000000

[[domains.buses]]
kind = "mem"
id = "dpu-bus"
initiators = ["cpu0"]
targets = [
  { unit = "dram0", base = 0x90000000, size = 1048576 },
  { unit = "clint0", base = 0x94000000, size = 65536 },
  { unit = "plic0", base = 0x95000000, size = 4194304 },
  { unit = "uart0", base = 0x96000000, size = 4096 },
]

[[domains.buses]]
kind = "irq"
id = "dpu-irq"
connections = [{ from = "uart0", to = "plic0", irq = 1 }]
"#;

fn child_units_smp(num_harts: u64, num_contexts: u64, cpu1_mem_base: u64) -> String {
    format!(
        r#"
[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[domains.units.config]
base = 0x90000000
size_mb = 1

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"
[domains.units.config]
base = 0x94000000
num_harts = {num_harts}

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"
[domains.units.config]
base = 0x95000000
num_sources = 8
num_contexts = {num_contexts}

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"
[domains.units.config]
base = 0x96000000

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
[domains.units.config]
mem_base = 0x90000000

[[domains.units]]
id = "cpu1"
kind = "rhetsim-cpu-riscv"
[domains.units.config]
mem_base = 0x{cpu1_mem_base:x}

[[domains.buses]]
kind = "mem"
id = "dpu-bus"
initiators = ["cpu0", "cpu1"]
targets = [
  {{ unit = "dram0", base = 0x90000000, size = 1048576 }},
  {{ unit = "clint0", base = 0x94000000, size = 65536 }},
  {{ unit = "plic0", base = 0x95000000, size = 4194304 }},
  {{ unit = "uart0", base = 0x96000000, size = 4096 }},
]

[[domains.buses]]
kind = "irq"
id = "dpu-irq"
connections = [{{ from = "uart0", to = "plic0", irq = 1 }}]
"#
    )
}

fn parse(text: &str) -> rhetsim_manifest::ExpandedManifest {
    let loaded = load_document_from_str(text).expect("parse manifest");
    match loaded.document {
        ManifestDocument::Expanded(expanded) => expanded,
        ManifestDocument::Author(_) => panic!("expected expanded manifest"),
    }
}

fn load(prefix: &str, child: &str) -> rhetsim_manifest::ExpandedManifest {
    parse(&format!(
        r#"
schema_version = 2
name = "boot-plan"
{prefix}
[[domains]]
id = "root"
{ROOT_UNITS}
{child}
"#
    ))
}

fn active_child(execution: &str, boot: &str, units: &str) -> String {
    format!(
        r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = {execution}

{boot}
{units}
"#
    )
}

#[test]
fn root_assets_resolve_paths_and_default_addresses() {
    let expanded = load(
        r#"
[boot]
firmware = "fw.bin"
kernel = "Image"
dtb = "board.dtb"
initrd = "initramfs.cpio"
"#,
        "",
    );
    let plan =
        plan_boot_assets(&expanded, Path::new("/manifests"), &virtual_catalog()).expect("plan");
    let root = plan.domain(&DomainPath::root()).expect("root boot plan");
    assert_eq!(root.role, BootDomainRole::Root);
    assert_eq!(root.boot_source, Some(BootDescSource::TopLevel));
    assert!(root.runnable);
    assert_eq!(
        root.asset(AssetKind::FIRMWARE).and_then(|asset| asset.addr),
        Some(0x8000_0000)
    );
    assert_eq!(
        root.asset(AssetKind::KERNEL).and_then(|asset| asset.addr),
        Some(0x8020_0000)
    );
    assert_eq!(
        root.asset(AssetKind::DTB).and_then(|asset| asset.addr),
        Some(0x8200_0000)
    );
    assert_eq!(
        root.asset(AssetKind::INITRD).and_then(|asset| asset.addr),
        Some(0x8300_0000)
    );
    assert_eq!(
        root.asset(AssetKind::FIRMWARE)
            .and_then(|asset| asset.resolved_path.as_deref()),
        Some(Path::new("/manifests/fw.bin"))
    );
}

#[test]
fn extra_assets_plan_with_zero_default_offset() {
    let expanded = load(
        r#"
[boot]
firmware = "fw.bin"

[boot.extra_assets.fpga_bitstream]
path = "fpga.bin"
"#,
        "",
    );
    let plan =
        plan_boot_assets(&expanded, Path::new("/manifests"), &virtual_catalog()).expect("plan");
    let root = plan.domain(&DomainPath::root()).expect("root boot plan");
    let extra = root.asset("fpga_bitstream").expect("extra asset planned");
    assert_eq!(extra.kind, AssetKind::new("fpga_bitstream"));
    assert_eq!(extra.declared_path.as_deref(), Some("fpga.bin"));
    assert_eq!(
        extra.resolved_path.as_deref(),
        Some(Path::new("/manifests/fpga.bin"))
    );
    assert_eq!(extra.addr, Some(0x8000_0000));
}

#[test]
fn root_domain_boot_reports_domain_source() {
    let expanded = parse(&format!(
        r#"
schema_version = 2
name = "boot-plan"
[[domains]]
id = "root"

[domains.boot]
firmware = "root.fw"
{ROOT_UNITS}
"#
    ));
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let root = plan.domain(&DomainPath::root()).expect("root plan");
    assert_eq!(root.boot_source, Some(BootDescSource::Domain));
    assert!(root.runnable);
}

#[test]
fn complete_active_child_is_runnable() {
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000
"#,
            CHILD_UNITS,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child plan");
    assert_eq!(child.role, BootDomainRole::ActiveChild);
    assert!(child.runnable, "{:?}", child.reason);
    assert_eq!(
        child
            .asset(AssetKind::FIRMWARE)
            .and_then(|asset| asset.addr),
        Some(0x9000_0000)
    );
}

#[test]
fn active_child_requires_local_scope() {
    let expanded = load(
        "",
        &active_child(
            r#""inherit""#,
            r#"
[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000
"#,
            CHILD_UNITS,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(!child.runnable);
    assert!(child
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("local execution scope"));
}

#[test]
fn active_child_accepts_kernel_and_initrd() {
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
kernel = "Image"
initrd = "initramfs.cpio"
append = "console=ttyS0"
firmware_addr = 0x90000000
kernel_addr = 0x90080000
dtb_addr = 0x900C0000
initrd_addr = 0x900E0000
"#,
            CHILD_UNITS,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(child.runnable, "{:?}", child.reason);
    assert!(child.dtb_generated);
    assert!(child.asset(AssetKind::KERNEL).is_some());
    assert!(child.asset(AssetKind::INITRD).is_some());
    let dtb = child.asset(AssetKind::DTB).expect("dtb placement");
    assert!(dtb.declared_path.is_none());
    assert_eq!(dtb.addr, Some(0x900C_0000));
}

#[test]
fn active_child_accepts_explicit_dtb() {
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
kernel = "Image"
dtb = "child.dtb"
firmware_addr = 0x90000000
kernel_addr = 0x90080000
dtb_addr = 0x900C0000
"#,
            CHILD_UNITS,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(child.runnable, "{:?}", child.reason);
    assert!(!child.dtb_generated);
    assert!(child.asset(AssetKind::DTB).is_some());
}

#[test]
fn active_child_kernel_requires_firmware() {
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
kernel = "Image"
kernel_addr = 0x90080000
"#,
            CHILD_UNITS,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(!child.runnable);
    assert!(child
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("firmware path"));
}

#[test]
fn active_child_initrd_requires_kernel() {
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
initrd = "initramfs.cpio"
firmware_addr = 0x90000000
"#,
            CHILD_UNITS,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(!child.runnable);
    assert!(child
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("initrd requires a kernel"));
}

#[test]
fn active_child_asset_outside_dram_is_rejected() {
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
kernel = "Image"
firmware_addr = 0x90000000
kernel_addr = 0x91000000
"#,
            CHILD_UNITS,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(!child.runnable);
    assert!(child
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("outside child DRAM"));
}

#[test]
fn passive_child_boot_assets_warn_and_are_not_runnable() {
    let expanded = load(
        "",
        &active_child(
            r#""passive""#,
            r#"
[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000
"#,
            CHILD_UNITS,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert_eq!(child.role, BootDomainRole::PassiveChild);
    assert!(!child.runnable);
    assert!(plan
        .warnings
        .iter()
        .any(|warning| warning.contains("Passive but declares boot assets")));
}

#[test]
fn address_only_hints_have_no_resolved_path() {
    let expanded = load(
        r#"
[boot]
firmware_addr = 0x80000000
"#,
        "",
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let root = plan.domain(&DomainPath::root()).expect("root");
    assert!(!root.runnable);
    let firmware = root.asset(AssetKind::FIRMWARE).expect("hint");
    assert!(firmware.declared_path.is_none());
    assert!(firmware.resolved_path.is_none());
    assert_eq!(firmware.addr, Some(0x8000_0000));
}

#[test]
fn active_child_accepts_multiple_cpus() {
    let units = child_units_smp(2, 4, 0x90000000);
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
kernel = "Image"
firmware_addr = 0x90000000
kernel_addr = 0x90080000
dtb_addr = 0x900C0000
"#,
            &units,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(child.runnable, "{:?}", child.reason);
    assert!(child.dtb_generated);
}

#[test]
fn active_child_rejects_too_few_clint_harts() {
    let units = child_units_smp(1, 4, 0x90000000);
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000
"#,
            &units,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(!child.runnable);
    assert!(child
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("CLINT num_harts 1 is smaller than the 2 CPU units"));
}

#[test]
fn active_child_rejects_too_few_plic_contexts() {
    let units = child_units_smp(2, 2, 0x90000000);
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000
"#,
            &units,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(!child.runnable);
    assert!(child
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("PLIC num_contexts 2 is smaller than 2 x 2 harts"));
}

#[test]
fn active_child_rejects_mixed_cpu_mem_bases() {
    let units = child_units_smp(2, 4, 0x91000000);
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000
"#,
            &units,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(!child.runnable);
    assert!(child
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("mem_base 0x91000000 differs"));
}

/// Virtual component kinds: nothing in `simulator/` knows these names; their
/// classes declare behavior metadata instead.
const VIRTUAL_CHILD_UNITS: &str = r#"
[[domains.units]]
id = "dram0"
kind = "acme-mem-psram"
[domains.units.config]
base = 0x90000000
size_mb = 1

[[domains.units]]
id = "clint0"
kind = "acme-timer"
[domains.units.config]
base = 0x94000000
num_harts = 1

[[domains.units]]
id = "plic0"
kind = "acme-intc"
[domains.units.config]
base = 0x95000000
num_sources = 8
num_contexts = 2

[[domains.units]]
id = "uart0"
kind = "acme-console"
[domains.units.config]
base = 0x96000000

[[domains.units]]
id = "cpu0"
kind = "acme-cpu"
[domains.units.config]
mem_base = 0x90000000

[[domains.buses]]
kind = "mem"
id = "dpu-bus"
initiators = ["cpu0"]
targets = [
  { unit = "dram0", base = 0x90000000, size = 1048576 },
  { unit = "clint0", base = 0x94000000, size = 65536 },
  { unit = "plic0", base = 0x95000000, size = 4194304 },
  { unit = "uart0", base = 0x96000000, size = 4096 },
]

[[domains.buses]]
kind = "irq"
id = "dpu-irq"
connections = [{ from = "uart0", to = "plic0", irq = 1 }]
"#;

fn virtual_class(
    kind: &str,
    behavior: ComponentBehavior,
    caps: UnitCaps,
    roles: &[ComponentRole],
) -> ComponentClass {
    ComponentClass::builder(kind, ComponentCategory::Misc)
        .explicit_caps(caps)
        .behavior(behavior)
        .roles(roles)
        .unit_factory(|_| {
            Err(rhetsim_core::error::RhetError::InvalidConfig(
                "probe".into(),
            ))
        })
        .build()
        .expect("virtual class")
}

fn virtual_catalog() -> ComponentCatalog {
    let mut catalog = ComponentCatalog::default();
    for (kind, behavior, caps, roles) in [
        (
            "rhetsim-cpu-riscv",
            ComponentBehavior::new(),
            UnitCaps::EXECUTABLE,
            &[ComponentRole::Executable][..],
        ),
        (
            "rhetsim-mem-dram",
            ComponentBehavior::new().with_memory(MemoryBehavior {}),
            UnitCaps::ADDRESSABLE,
            &[ComponentRole::Memory, ComponentRole::MainMemory][..],
        ),
        (
            "rhetsim-intc-clint",
            ComponentBehavior::new(),
            UnitCaps::ADDRESSABLE,
            &[ComponentRole::TimerSource, ComponentRole::IrqProvider][..],
        ),
        (
            "rhetsim-intc-plic",
            ComponentBehavior::new(),
            UnitCaps::ADDRESSABLE,
            &[ComponentRole::IrqProvider][..],
        ),
        (
            "rhetsim-io-uart",
            ComponentBehavior::new(),
            UnitCaps::ADDRESSABLE,
            &[ComponentRole::Console][..],
        ),
        (
            "acme-cpu",
            ComponentBehavior::new(),
            UnitCaps::EXECUTABLE,
            &[ComponentRole::Executable][..],
        ),
        (
            "acme-mem-psram",
            ComponentBehavior::new().with_memory(MemoryBehavior {}),
            UnitCaps::ADDRESSABLE,
            &[ComponentRole::Memory, ComponentRole::MainMemory][..],
        ),
        (
            "acme-timer",
            ComponentBehavior::new(),
            UnitCaps::ADDRESSABLE,
            &[ComponentRole::TimerSource, ComponentRole::IrqProvider][..],
        ),
        (
            "acme-intc",
            ComponentBehavior::new(),
            UnitCaps::ADDRESSABLE,
            &[ComponentRole::IrqProvider][..],
        ),
        (
            "acme-console",
            ComponentBehavior::new(),
            UnitCaps::ADDRESSABLE,
            &[ComponentRole::Console][..],
        ),
        (
            "rhetsim-cpu-arm",
            ComponentBehavior::new(),
            UnitCaps::EXECUTABLE,
            &[ComponentRole::Executable][..],
        ),
        (
            "rhetsim-intc-gicv3",
            ComponentBehavior::new().with_system_description(
                rhetsim_kit::system_desc::SystemDescriptionBehavior {
                    formats: vec![rhetsim_kit::system_desc::SystemDescFormat::Dtb],
                    interrupt_spec: Some(rhetsim_kit::system_desc::InterruptSpecEncoding::ArmGicV3),
                },
            ),
            UnitCaps::ADDRESSABLE,
            &[
                ComponentRole::TimerSource,
                ComponentRole::IrqProvider,
                ComponentRole::SystemDescriber,
            ][..],
        ),
    ] {
        catalog
            .insert(virtual_class(kind, behavior, caps, roles))
            .expect("insert virtual class");
    }
    catalog
}

#[test]
fn virtual_kinds_pass_boot_planning_via_class_metadata() {
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000
"#,
            VIRTUAL_CHILD_UNITS,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child plan");
    assert_eq!(child.role, BootDomainRole::ActiveChild);
    assert!(child.runnable, "{:?}", child.reason);
}

#[test]
fn virtual_kinds_without_metadata_are_rejected() {
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000
"#,
            &VIRTUAL_CHILD_UNITS
                .replace("acme-mem-psram", "acme-unknown")
                .replace("acme-timer", "acme-unknown")
                .replace("acme-intc", "acme-unknown")
                .replace("acme-console", "acme-unknown")
                .replace("acme-cpu", "acme-unknown"),
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child plan");
    assert!(!child.runnable);
    assert!(
        child
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("does not support unit kind"),
        "{:?}",
        child.reason
    );
}

const ARM_GIC_CHILD_UNITS: &str = r#"
[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[domains.units.config]
base = 0x90000000
size_mb = 1

[[domains.units]]
id = "gic0"
kind = "rhetsim-intc-gicv3"
[domains.units.config]
base = 0x94000000
num_cpus = 1

[[domains.units]]
id = "uart0"
kind = "acme-console"
[domains.units.config]
base = 0x96000000

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-arm"
[domains.units.config]
mem_base = 0x90000000

[[domains.buses]]
kind = "mem"
id = "arm-bus"
initiators = ["cpu0"]
targets = [
  { unit = "dram0", base = 0x90000000, size = 1048576 },
  { unit = "gic0", base = 0x94000000, size = 196608 },
  { unit = "uart0", base = 0x96000000, size = 4096 },
]

[[domains.buses]]
kind = "irq"
id = "arm-irq"
connections = [{ from = "uart0", to = "gic0", irq = 33 }]
"#;

#[test]
fn active_child_accepts_arm_gicv3_as_controller_and_timer() {
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000
"#,
            ARM_GIC_CHILD_UNITS,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(child.runnable, "{:?}", child.reason);
}

#[test]
fn active_child_rejects_too_few_gicv3_cpus() {
    let units = ARM_GIC_CHILD_UNITS.replace(
        r#"kind = "rhetsim-cpu-arm"
[domains.units.config]
mem_base = 0x90000000"#,
        r#"kind = "rhetsim-cpu-arm"
[domains.units.config]
mem_base = 0x90000000

[[domains.units]]
id = "cpu1"
kind = "rhetsim-cpu-arm"
[domains.units.config]
mem_base = 0x90000000"#,
    );
    let expanded = load(
        "",
        &active_child(
            r#"{ local = "deterministic" }"#,
            r#"
[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000
"#,
            &units,
        ),
    );
    let plan = plan_boot_assets(&expanded, Path::new("."), &virtual_catalog()).expect("plan");
    let child = plan.domain(&DomainPath::new("dpu0")).expect("child");
    assert!(!child.runnable);
    assert!(
        child
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("GICv3 num_cpus 1 is smaller than the 2 CPU units"),
        "{:?}",
        child.reason
    );
}
