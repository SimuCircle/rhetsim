use rhetsim_cli::*;
use rhetsim_manifest::BoundaryState;

fn child_scope_runs(scopes: &[rhetsim_kit::ExecutionScope], id: rhetsim_kit::ScopeId) -> bool {
    scopes
        .iter()
        .find(|scope| scope.id() == id)
        .is_some_and(|scope| scope.is_running())
}
use rhetsim_manifest::ManifestDocument;
use std::path::Path;
use std::sync::Arc;

use rhetsim_core::security::SecurityWorld;
use rhetsim_kit::BoundarySideId;
use rhetsim_manifest::ExpandedManifest;

const ROOT_UNITS: &str = r#"
[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[domains.units.config]
base = 0x80000000
size = 0x100000

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"

[[domains.buses]]
kind = "mem"
id = "sys-bus"
initiators = []
targets = [{ unit = "dram0", base = 0x80000000, size = 0x100000 }]
"#;

fn manifest_of(child: &str) -> ExpandedManifest {
    let text = format!(
        r#"
schema_version = 2
name = "plan"

[[domains]]
id = "root"
{ROOT_UNITS}

[boot]
firmware = "fw.bin"
{child}
"#
    );
    let loaded = rhetsim_manifest::load_document_from_str(&text).expect("parse manifest");
    let ManifestDocument::Expanded(expanded) = loaded.document else {
        panic!("expected expanded manifest");
    };
    expanded
}

fn plan_error(expanded: &ExpandedManifest) -> String {
    match boot_plan(expanded, Path::new("")) {
        Ok(_) => panic!("boot plan unexpectedly succeeded"),
        Err(error) => error,
    }
}

#[test]
fn single_domain_root_plan_has_no_children() {
    let expanded = manifest_of("");
    let plan = boot_plan(&expanded, Path::new("")).expect("single-domain plan");
    assert!(plan.root.path().is_root());
    assert!(plan.child_views.is_empty());
    assert!(plan.children.domains.is_empty());
}

#[test]
fn passive_child_is_realized() {
    let expanded = manifest_of(
        r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#,
    );
    let plan = boot_plan(&expanded, Path::new("")).expect("passive child plan");
    assert_eq!(plan.child_views.len(), 1);
    assert_eq!(plan.children.domains.len(), 1);
    assert_eq!(plan.children.domains[0].path.as_str(), "dpu0");
}

const EM1_ROOT_UNITS: &str = r#"
[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[domains.units.config]
base = 0
size_mb = 512

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[domains.units.config]
base = 0x0F0400000
num_harts = 2

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[domains.units.config]
base = 0x0F0000000
num_contexts = 4
num_sources = 223

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[domains.buses]]
kind = "mem"
id = "sys-bus"
initiators = ["rv-core0", "rv-core1"]
targets = [
  { unit = "dram0", base = 0, size = 536870912 },
  { unit = "clint0", base = 0xF04000000, size = 67108864 },
  { unit = "plic0", base = 0xF00000000, size = 67108864 },
  { unit = "uart0", base = 0x9140B000, size = 4096 },
]
"#;

const EM1_DOMAINS: &str = r#"
[[domains]]
id = "little"
parent = "root"
execution = { local = "deterministic" }
shared_devices = { domain = "root" }
clock = { ratio_num = 1, ratio_den = 1, frequency_hz = 1600000000 }

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"

[domains.units.config]
cpu_type = "thead-c908-full"
mem_base = 0

[domains.boot]
firmware = "fw_jump.bin"
firmware_addr = 0x8000000
kernel = "Image"
kernel_addr = 0x8200000
initrd = "initramfs.cpio"
initrd_addr = 0xa100000
dtb = "k230.dtb"
dtb_addr = 0xa000000

[[domains]]
id = "big"
parent = "root"
execution = { local = "deterministic" }
shared_devices = { domain = "root" }
clock = { ratio_num = 1, ratio_den = 1, frequency_hz = 1600000000 }

[[domains.units]]
id = "rv-core1"
kind = "rhetsim-cpu-riscv"

[domains.units.config]
cpu_type = "thead-c908-v"
mem_base = 0

[domains.boot]
firmware = "big-core-fw_payload.bin"
firmware_addr = 0x200000

[[boundaries]]
id = "ipcm0"
kind = "channel"
declarative = true

[[boundaries.sides]]
domain = "little"

[[boundaries.sides]]
domain = "big"

[[power_grants]]
boundary = "ipcm0"
side = "a"
target = "big"
actions = ["off", "on"]
"#;

#[test]
fn em1_shared_device_domains_boot_from_their_own_declarations() {
    let text = format!(
        r#"
schema_version = 2
name = "em1"

[[domains]]
id = "root"
{EM1_ROOT_UNITS}
{EM1_DOMAINS}
"#
    );
    let loaded = rhetsim_manifest::load_document_from_str(&text).expect("parse manifest");
    let ManifestDocument::Expanded(expanded) = loaded.document else {
        panic!("expected expanded manifest");
    };
    let manifest_dir = Path::new("/instances/k230/bin");
    let plan = boot_plan(&expanded, manifest_dir).expect("EM-1 boot plan");
    assert!(plan.root.boot().is_none());
    assert!(plan.children.root_views.is_empty());
    assert_eq!(plan.children.boot_domains.len(), 2);
    assert_eq!(plan.child_views.len(), 2);
    let little_view = plan
        .child_views
        .iter()
        .find(|view| view.path().as_str() == "little")
        .expect("little view");
    assert_eq!(
        little_view
            .shared_device_provider_path()
            .map(|path| path.as_str().to_string())
            .as_deref(),
        Some("root")
    );
    assert_eq!(
        little_view.clock().and_then(|clock| clock.frequency_hz),
        Some(1_600_000_000)
    );
    assert_eq!(plan.children.boundaries.len(), 1);
    let caps = plan.children.boundaries[0].capabilities();
    assert!(caps.contains(rhetsim_kit::BoundaryCapabilities::SYNC));
    assert!(caps.contains(rhetsim_kit::BoundaryCapabilities::POWER_CONTROL));
    assert!(!caps.contains(rhetsim_kit::BoundaryCapabilities::ADDRESS_WINDOW));
    assert_eq!(plan.children.power.grants().len(), 1);

    let little_assets = plan
        .boot_assets
        .domain(&rhetsim_kit::DomainPath::new("little"))
        .expect("little plan");
    assert_eq!(
        little_assets.role,
        rhetsim_manifest::BootDomainRole::ActiveChild
    );
    assert!(little_assets.runnable);
    assert!(little_assets
        .asset(rhetsim_manifest::AssetKind::KERNEL)
        .is_some());
    let big_assets = plan
        .boot_assets
        .domain(&rhetsim_kit::DomainPath::new("big"))
        .expect("big plan");
    assert!(big_assets.runnable);
    assert_eq!(
        big_assets
            .asset(rhetsim_manifest::AssetKind::FIRMWARE)
            .and_then(|asset| asset.addr),
        Some(0x20_0000)
    );
}

#[test]
fn boundary_boot_retains_root_views_and_power() {
    let expanded = manifest_of(
        r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"
always_on = true

[[domains.units]]
id = "plic1"
kind = "rhetsim-intc-plic"

[[domains.buses]]
kind = "mem"
id = "dpu-bus"
initiators = []
targets = []

[[boundaries]]
id = "mbox0"
kind = "channel"

[[boundaries.sides]]
domain = "root"
window_base = 0x10000000
irq = 1
irq_sink = "plic0"

[[boundaries.sides]]
domain = "dpu0"
window_base = 0x0
irq = 2
irq_sink = "plic1"

[[power_grants]]
boundary = "mbox0"
side = "a"
target = "dpu0"
actions = ["on", "reset"]
"#,
    );
    let dir = std::env::temp_dir().join(format!("rhetsim-boundary-boot-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join("fw.bin"), [0x13, 0x00, 0x00, 0x00]).expect("firmware");
    let mut plan = boot_plan(&expanded, &dir).expect("boundary boot plan");
    assert_eq!(plan.children.root_views.len(), 1);
    assert_eq!(plan.children.boundaries.len(), 1);
    assert_eq!(plan.children.power.grants().len(), 1);
    assert!(plan
        .children
        .power
        .is_always_on(&rhetsim_kit::DomainPath::new("dpu0")));
    assert_eq!(plan.children.root_views[0].boundary_id, "mbox0");
    assert_eq!(plan.children.root_views[0].side, BoundarySideId::A);
    assert_eq!(plan.children.root_views[0].window_base, 0x1000_0000);
    assert_eq!(plan.children.root_views[0].irq, Some(1));
    assert_eq!(plan.children.boundaries[0].state(), BoundaryState::Created);

    let views = std::mem::take(&mut plan.children.root_views);
    let catalog = catalog().expect("catalog");
    let realizer = rhetsim_realizer::Realizer::with_catalog(Arc::new(catalog))
        .with_clock(rhetsim_kit::Clock::manual());
    let root = realizer
        .realize_root_domain_with_views(&expanded, &dir, views)
        .expect("realize root with boundary views");
    let _ = std::fs::remove_dir_all(&dir);
    let bus = root
        .buses
        .mem_buses
        .get("sys-bus")
        .cloned()
        .expect("sys-bus");
    assert_eq!(
        bus.read(
            0x1000_0000 + 0x2C,
            rhetsim_core::mem::MemAccessSize::U32,
            0,
            SecurityWorld::Root,
        )
        .expect("read channel id"),
        0x4348_4E4C
    );
    bus.write(
        0x1000_0000,
        rhetsim_core::mem::MemAccessSize::U32,
        0x1234_5678,
        0,
        SecurityWorld::Root,
    )
    .expect("write boundary data");
    assert_eq!(
        bus.read(
            0x1000_0000,
            rhetsim_core::mem::MemAccessSize::U32,
            0,
            SecurityWorld::Root,
        )
        .expect("read boundary data"),
        0x1234_5678
    );
}

#[test]
fn empty_passive_child_is_realized() {
    let expanded = manifest_of(
        r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"
"#,
    );
    let plan = boot_plan(&expanded, Path::new("")).expect("empty passive child");
    assert_eq!(plan.children.domains.len(), 1);
    assert!(plan.children.domains[0].units.all_ids().is_empty());
}

#[test]
fn active_child_without_boot_is_rejected() {
    let expanded = manifest_of(
        r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "host_driven" }
"#,
    );
    let error = plan_error(&expanded);
    assert!(
        error.contains("child domain 'dpu0'") && error.contains("no [domains.boot] firmware"),
        "{error}"
    );
}

#[test]
fn active_child_with_boot_assets_is_reserved() {
    let expanded = manifest_of(
        r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "deterministic" }

[domains.boot]
firmware = "dpu.bin"
firmware_addr = 0x90000000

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
"#,
    );
    let plan = boot_plan(&expanded, Path::new("")).expect("active child plan");
    assert!(plan.children.domains.is_empty());
    assert_eq!(plan.children.boot_domains.len(), 1);
    let child = &plan.children.boot_domains[0];
    assert_eq!(child.path.as_str(), "dpu0");
    assert!(child.execution.scope.is_some());

    let child_plan = plan
        .boot_assets
        .domain(&rhetsim_kit::DomainPath::new("dpu0"))
        .expect("child boot plan");
    assert!(child_plan.runnable, "{:?}", child_plan.reason);
    assert_eq!(
        child_plan
            .asset(rhetsim_manifest::AssetKind::FIRMWARE)
            .and_then(|asset| asset.addr),
        Some(0x9000_0000)
    );
}

#[test]
fn passive_child_with_executable_unit_is_rejected() {
    let expanded = manifest_of(
        r#"
[[domains]]
id = "dpu0"
parent = "root"
execution = "passive"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
"#,
    );
    let error = plan_error(&expanded);
    assert!(
        error.contains("is Passive but contains executable unit"),
        "{error}"
    );
}

#[test]
fn child_scope_starts_then_restarts_across_reboots() {
    let scope = rhetsim_kit::ExecutionScope::new(
        3,
        rhetsim_kit::ExecutionScopeKind::Deterministic,
        rhetsim_kit::ScopeOrigin::Domain(rhetsim_kit::DomainPath::new("dpu0")),
    );
    let mut scopes = vec![scope];
    assert!(!child_scope_runs(&scopes, 3));
    rhetsim_realizer::apply_scope_power(&mut scopes, 3, rhetsim_kit::PowerAction::On)
        .expect("first start");
    assert!(child_scope_runs(&scopes, 3));
    rhetsim_realizer::apply_scope_power(&mut scopes, 3, rhetsim_kit::PowerAction::Off)
        .expect("off");
    assert!(!child_scope_runs(&scopes, 3));
    rhetsim_realizer::apply_scope_power(&mut scopes, 3, rhetsim_kit::PowerAction::On)
        .expect("restart from stopped");
    assert!(child_scope_runs(&scopes, 3));
}

#[test]
fn root_preflight_runs_before_child_policy() {
    let text = r#"
schema_version = 2
name = "plan"

[[domains]]
id = "root"

[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "host_driven" }
"#;
    let loaded = rhetsim_manifest::load_document_from_str(text).expect("parse manifest");
    let ManifestDocument::Expanded(expanded) = loaded.document else {
        panic!("expected expanded manifest");
    };
    let error = plan_error(&expanded);
    assert!(
        error.contains("boot requires at least one bootable executable unit"),
        "{error}"
    );
}

#[test]
fn root_preflight_requires_declared_firmware_asset() {
    let text = format!(
        r#"
schema_version = 2
name = "plan"

[[domains]]
id = "root"
{ROOT_UNITS}
"#
    );
    let loaded = rhetsim_manifest::load_document_from_str(&text).expect("parse manifest");
    let ManifestDocument::Expanded(expanded) = loaded.document else {
        panic!("expected expanded manifest");
    };
    let error = plan_error(&expanded);
    assert!(error.contains("boot requires a firmware asset"), "{error}");
}

#[test]
fn root_preflight_requires_declared_services_and_assets() {
    let text = r#"
schema_version = 2
name = "plan"

[boot]
firmware = "fw.bin"

[[domains]]
id = "root"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"
"#;
    let loaded = rhetsim_manifest::load_document_from_str(text).expect("parse manifest");
    let ManifestDocument::Expanded(expanded) = loaded.document else {
        panic!("expected expanded manifest");
    };
    let error = plan_error(&expanded);
    assert!(
        error.contains("boot requires a main_memory unit"),
        "{error}"
    );
}

const ARM_ROOT_UNITS: &str = r#"
[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[domains.units.config]
base = 0x80000000
size_mb = 16

[[domains.units]]
id = "gic0"
kind = "rhetsim-intc-gicv3"

[domains.units.config]
base = 0x08000000
num_cpus = 1

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-arm"

[domains.units.config]
mem_base = 0x80000000

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"

[domains.units.config]
base = 0x10000000

[[domains.buses]]
kind = "mem"
id = "sys-bus"
initiators = ["cpu0"]
targets = [
  { unit = "dram0", base = 0x80000000, size = 16777216 },
  { unit = "gic0", base = 0x08000000, size = 196608 },
  { unit = "uart0", base = 0x10000000, size = 4096 },
]
"#;

#[test]
fn root_plan_accepts_arm_kernel_boot_with_generated_dtb() {
    let text = format!(
        r#"
schema_version = 2
name = "arm-plan"

[boot]
kernel = "Image"
append = "console=ttyAMA0"

[[domains]]
id = "root"
{ARM_ROOT_UNITS}
"#
    );
    let loaded = rhetsim_manifest::load_document_from_str(&text).expect("parse manifest");
    let ManifestDocument::Expanded(expanded) = loaded.document else {
        panic!("expected expanded manifest");
    };
    let plan = boot_plan(&expanded, Path::new("/manifests")).expect("ARM boot plan");
    let root = plan
        .boot_assets
        .domain(&rhetsim_kit::DomainPath::root())
        .expect("root asset plan");
    assert!(root.runnable, "{:?}", root.reason);
    assert!(root.dtb_generated);
    let kernel = root
        .asset(rhetsim_manifest::AssetKind::KERNEL)
        .expect("kernel asset");
    assert_eq!(kernel.addr, Some(0x8020_0000));
    assert!(root.asset(rhetsim_manifest::AssetKind::DTB).is_none());
    assert!(root.asset(rhetsim_manifest::AssetKind::FIRMWARE).is_none());
}

#[test]
fn root_preflight_requires_arm_kernel_asset() {
    let text = format!(
        r#"
schema_version = 2
name = "arm-plan-missing-kernel"

[[domains]]
id = "root"
{ARM_ROOT_UNITS}
"#
    );
    let loaded = rhetsim_manifest::load_document_from_str(&text).expect("parse manifest");
    let ManifestDocument::Expanded(expanded) = loaded.document else {
        panic!("expected expanded manifest");
    };
    let error = plan_error(&expanded);
    assert!(error.contains("boot requires a kernel asset"), "{error}");
    let plan = rhetsim_manifest::plan_boot_assets(
        &expanded,
        Path::new("."),
        &rhetsim_cli::catalog().expect("catalog"),
    )
    .expect("asset plan");
    let root = plan
        .domain(&rhetsim_kit::DomainPath::root())
        .expect("root asset plan");
    assert!(!root.runnable);
    assert!(root
        .reason
        .as_deref()
        .is_some_and(|reason| reason.contains("kernel")));
}
