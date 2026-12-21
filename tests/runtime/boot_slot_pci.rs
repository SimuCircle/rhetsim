//! Boot-injected `pci0` host and domain-bound hotplug slots share one
//! PciHost: the slot controller reuses the boot document's host instead of
//! building a second root complex whose ECAM would overlap the static
//! window, and whose IRQ sink would never be wired by the boot attach path.

#[path = "../support/mod.rs"]
mod support;

use rhetsim_core::checker::CheckerMode;
use rhetsim_core::sync::MutexExt;
// Link the virtio transport crate so its distributed-slice registrar is
// present in this test binary's builtin class set.
use rhetsim_kit::ComponentCatalog;
use rhetsim_manifest::{load_from_str, ManifestDocument};
use rhetsim_pci::PciHost;
use rhetsim_virtio as _;
use std::path::Path;
use std::sync::{Arc, Mutex};

fn catalog() -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_bus_pci::pci_host_class().expect("pci host class"))
        .expect("insert pci host");
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("dram class"))
        .expect("insert dram");
    catalog
        .insert(rhetsim_misc_hotplug_endpoint::hotplug_endpoint_class().expect("endpoint class"))
        .expect("insert endpoint");
    catalog
        .insert(rhetsim_misc_hotplug_endpoint::hotplug_ready_class().expect("ready class"))
        .expect("insert ready");
    catalog
        .insert(rhetsim_virtio_blk::virtio_blk_pci_class().expect("virtio-blk pci class"))
        .expect("insert virtio-blk pci");
    catalog
}

#[test]
fn boot_pci_host_and_domain_slots_share_one_host() {
    let manifest = r#"
name = "boot-slot-pci"

[[templates]]
id = "endpoint"
kind = "rhetsim-misc-hotplug-endpoint"

[[slots]]
id = "slot0"
template = "endpoint"
domain = "root"
intx = 7

[slots.bdf]
bus = 1
device = 0
function = 0

[slots.window]
base = 0x10000000
size = 0x1000

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576

[[units]]
id = "pci0"
kind = "rhetsim-bus-pci"

[units.config]
ecam_base = 805306368

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["pci0"]

[[buses.targets]]
unit = "dram0"
base = 2147483648
size = 1048576
"#;
    let manifest = load_from_str(manifest).expect("parse manifest");
    let built = rhetsim_control::execute::build_platform(
        &ManifestDocument::Author(manifest),
        Path::new(""),
        CheckerMode::Off,
        None,
        catalog(),
        None,
        None,
    )
    .expect("build platform with boot PCI host and domain-bound slots");

    let slot_host = built
        .hotplug_host
        .as_ref()
        .expect("domain-bound slots need a host")
        .clone();

    // The boot document's `pci0` unit must own the very same host instance.
    let root = built.platform.root();
    let boot_host = root
        .units
        .all_ids()
        .into_iter()
        .find_map(|id| {
            let unit = root.units.get(&id)?;
            let guard = unit.lock_or_recover();
            guard.shared::<Mutex<PciHost>>()
        })
        .expect("pci0 exposes a PciHost handle");
    assert!(
        Arc::ptr_eq(&slot_host, &boot_host),
        "the slot controller must reuse the boot document's PciHost"
    );
}

#[test]
fn h2_domain_slot_waits_ready_and_detaches_in_two_steps() {
    let manifest = r#"
name = "h2-domain-slot"

[[domain_templates]]
id = "domain0"
pcie_function = "func0"

[domain_templates.ready]
boundary = "chan0"
register = 0
value = 1
window_base = 0x10000000
window_size = 0x1000
timeout_steps = 8

[[domain_templates.units]]
id = "func0"
kind = "rhetsim-io-virtio-blk-pci"
[domain_templates.units.config]
backend = "memory"
size = 4096

[[domain_templates.units]]
id = "ready0"
kind = "rhetsim-misc-hotplug-ready"
[domain_templates.units.config]
after_polls = 1
value = 1

[[domain_templates.units]]
id = "inner_mem"
kind = "rhetsim-mem-dram"
[domain_templates.units.config]
base = 536870912
size = 4096

[[domain_templates.buses]]
kind = "mem"
id = "dom-bus"
initiators = ["func0"]

[[domain_templates.buses.targets]]
unit = "inner_mem"
base = 536870912

[[slots]]
id = "slot0"
template = "domain0"
intx = 32
guest_requests = true
[slots.bdf]
bus = 1
device = 0
function = 0
[slots.window]
base = 0x40000000
size = 0x4000

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 2147483648
size = 1048576

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = []
[[buses.targets]]
unit = "dram0"
base = 2147483648
"#;
    let manifest = load_from_str(manifest).expect("parse manifest");
    let mut built = rhetsim_control::execute::build_platform(
        &ManifestDocument::Author(manifest),
        Path::new(""),
        CheckerMode::Off,
        None,
        catalog(),
        None,
        None,
    )
    .expect("build H2 platform");
    let submit = built
        .hotplug
        .as_mut()
        .expect("controller")
        .submit(rhetsim_control::SlotRequest {
            request_id: 1,
            slot: "slot0".to_string(),
            action: rhetsim_control::SlotAction::Plug { template: None },
        });
    assert!(submit.accepted, "{submit:?}");
    let first = built.hotplug_step();
    assert!(
        first.is_empty(),
        "H2 plug must wait for domain ready: {first:?}"
    );
    let status = built
        .hotplug
        .as_ref()
        .unwrap()
        .slot_status("slot0")
        .unwrap();
    assert_eq!(status.state, rhetsim_control::SlotLifecycle::WaitingReady);
    assert_eq!(status.child_kind.as_deref(), Some("domain:domain0"));

    let second = built.hotplug_step();
    assert_eq!(second.len(), 2, "{second:?}");
    assert_eq!(second[0].event_kind(), "slot.ready");
    assert_eq!(second[0].request_id, Some(1));
    assert_eq!(second[1].outcome, rhetsim_control::SlotOutcome::Completed);
    assert!(
        built
            .platform
            .services
            .keys()
            .iter()
            .any(|key| key.starts_with("mem_target:") && key.contains("hotplug_slot0")),
        "H2 plug must publish its domain services"
    );
    assert_eq!(
        built
            .hotplug
            .as_ref()
            .unwrap()
            .slot_status("slot0")
            .unwrap()
            .state,
        rhetsim_control::SlotLifecycle::PoweredOff
    );

    for (id, action, lifecycle) in [
        (
            10,
            rhetsim_control::SlotAction::PowerOn,
            rhetsim_control::SlotLifecycle::Active,
        ),
        (
            11,
            rhetsim_control::SlotAction::PowerOff,
            rhetsim_control::SlotLifecycle::PoweredOff,
        ),
    ] {
        built
            .hotplug
            .as_mut()
            .unwrap()
            .submit(rhetsim_control::SlotRequest {
                request_id: id,
                slot: "slot0".to_string(),
                action,
            });
        let completions = built.hotplug_step();
        assert_eq!(completions.len(), 1, "{completions:?}");
        assert_eq!(
            completions[0].outcome,
            rhetsim_control::SlotOutcome::Completed
        );
        assert_eq!(
            built
                .hotplug
                .as_ref()
                .unwrap()
                .slot_status("slot0")
                .unwrap()
                .state,
            lifecycle
        );
    }

    built
        .hotplug
        .as_mut()
        .unwrap()
        .submit(rhetsim_control::SlotRequest {
            request_id: 2,
            slot: "slot0".to_string(),
            action: rhetsim_control::SlotAction::Unplug { force: false },
        });
    let detaching = built.hotplug_step();
    assert!(detaching.is_empty(), "{detaching:?}");
    assert_eq!(
        built
            .hotplug
            .as_ref()
            .unwrap()
            .slot_status("slot0")
            .unwrap()
            .state,
        rhetsim_control::SlotLifecycle::Detaching
    );
    let unplugged = built.hotplug_step();
    assert_eq!(unplugged.len(), 1, "{unplugged:?}");
    assert_eq!(
        unplugged[0].outcome,
        rhetsim_control::SlotOutcome::Completed
    );
    assert_eq!(
        built
            .hotplug
            .as_ref()
            .unwrap()
            .slot_status("slot0")
            .unwrap()
            .presence,
        rhetsim_control::SlotPresence::Absent
    );
    assert!(
        !built
            .platform
            .services
            .keys()
            .iter()
            .any(|key| key.starts_with("mem_target:") && key.contains("hotplug_slot0")),
        "H2 unplug must remove its domain services"
    );

    // Replug creates a fresh child domain and ready generation.
    built
        .hotplug
        .as_mut()
        .unwrap()
        .submit(rhetsim_control::SlotRequest {
            request_id: 12,
            slot: "slot0".to_string(),
            action: rhetsim_control::SlotAction::Plug { template: None },
        });
    assert!(built.hotplug_step().is_empty());
    let replugged = built.hotplug_step();
    assert_eq!(replugged.len(), 2, "{replugged:?}");
    assert_eq!(replugged[0].event_kind(), "slot.ready");
    assert_eq!(
        replugged[1].outcome,
        rhetsim_control::SlotOutcome::Completed
    );
    assert_eq!(
        built
            .hotplug
            .as_ref()
            .unwrap()
            .slot_status("slot0")
            .unwrap()
            .presence,
        rhetsim_control::SlotPresence::Present
    );
}

#[test]
fn h2_domain_ready_timeout_keeps_slot_absent() {
    let manifest = r#"
name = "h2-ready-timeout"

[[domain_templates]]
id = "domain0"
pcie_function = "func0"

[domain_templates.ready]
boundary = "chan0"
register = 0
value = 1
window_base = 0x10000000
window_size = 0x1000
timeout_steps = 2

[[domain_templates.units]]
id = "func0"
kind = "rhetsim-io-virtio-blk-pci"
[domain_templates.units.config]
backend = "memory"
size = 4096

[[domain_templates.units]]
id = "ready0"
kind = "rhetsim-misc-hotplug-ready"
[domain_templates.units.config]
after_polls = 100
value = 1

[[domain_templates.buses]]
kind = "mem"
id = "dom-bus"
initiators = ["func0"]
targets = []

[[slots]]
id = "slot0"
template = "domain0"
[slots.bdf]
bus = 1
device = 0
function = 0
[slots.window]
base = 0x40000000
size = 0x4000

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 2147483648
size = 1048576

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = []
[[buses.targets]]
unit = "dram0"
base = 2147483648
"#;
    let manifest = load_from_str(manifest).expect("parse manifest");
    let mut built = rhetsim_control::execute::build_platform(
        &ManifestDocument::Author(manifest),
        Path::new(""),
        CheckerMode::Off,
        None,
        catalog(),
        None,
        None,
    )
    .expect("build H2 platform");
    built
        .hotplug
        .as_mut()
        .expect("controller")
        .submit(rhetsim_control::SlotRequest {
            request_id: 1,
            slot: "slot0".to_string(),
            action: rhetsim_control::SlotAction::Plug { template: None },
        });
    assert!(built.hotplug_step().is_empty());
    assert_eq!(
        built
            .hotplug
            .as_ref()
            .unwrap()
            .slot_status("slot0")
            .unwrap()
            .state,
        rhetsim_control::SlotLifecycle::WaitingReady
    );
    let completions = built.hotplug_step();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].outcome, rhetsim_control::SlotOutcome::Error);
    assert!(completions[0].detail.contains("ready timeout"));
    let status = built
        .hotplug
        .as_ref()
        .unwrap()
        .slot_status("slot0")
        .unwrap();
    assert_eq!(status.presence, rhetsim_control::SlotPresence::Absent);
    assert_eq!(status.state, rhetsim_control::SlotLifecycle::Absent);
    assert!(status.child_kind.is_none());
}

#[test]
fn h2_initial_present_waits_ready_then_powers_on() {
    let manifest = r#"
name = "h2-initial-present"

[[domain_templates]]
id = "domain0"
pcie_function = "func0"
initial_power = "on"

[domain_templates.ready]
boundary = "chan0"
register = 0
value = 1
window_base = 0x10000000
window_size = 0x1000
timeout_steps = 8

[[domain_templates.units]]
id = "func0"
kind = "rhetsim-io-virtio-blk-pci"
[domain_templates.units.config]
backend = "memory"
size = 4096

[[domain_templates.units]]
id = "ready0"
kind = "rhetsim-misc-hotplug-ready"
[domain_templates.units.config]
after_polls = 1
value = 1

[[domain_templates.buses]]
kind = "mem"
id = "dom-bus"
initiators = ["func0"]
targets = []

[[slots]]
id = "slot0"
template = "domain0"
initial_presence = true
initial_power = "on"
[slots.bdf]
bus = 1
device = 0
function = 0
[slots.window]
base = 0x40000000
size = 0x4000

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 2147483648
size = 1048576

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = []
[[buses.targets]]
unit = "dram0"
base = 2147483648
"#;
    let manifest = load_from_str(manifest).expect("parse manifest");
    let mut built = rhetsim_control::execute::build_platform(
        &ManifestDocument::Author(manifest),
        Path::new(""),
        CheckerMode::Off,
        None,
        catalog(),
        None,
        None,
    )
    .expect("build H2 platform");
    assert_eq!(
        built
            .hotplug
            .as_ref()
            .unwrap()
            .slot_status("slot0")
            .unwrap()
            .state,
        rhetsim_control::SlotLifecycle::WaitingReady
    );
    let completions = built.hotplug_step();
    assert_eq!(completions.len(), 2, "{completions:?}");
    assert_eq!(completions[0].event_kind(), "slot.ready");
    assert!(
        completions
            .iter()
            .all(|completion| completion.request_id.is_none()),
        "initial ready/auto-power completions must not use the user request-id space"
    );
    assert_eq!(
        completions[1].outcome,
        rhetsim_control::SlotOutcome::Completed
    );
    let status = built
        .hotplug
        .as_ref()
        .unwrap()
        .slot_status("slot0")
        .unwrap();
    assert_eq!(status.presence, rhetsim_control::SlotPresence::Present);
    assert_eq!(status.power, rhetsim_control::SlotPowerState::On);
    assert_eq!(status.state, rhetsim_control::SlotLifecycle::Active);
}

#[test]
fn slot_fixed_irq_and_host_sink_wire_into_real_root_router() {
    let mut catalog = catalog();
    catalog
        .insert(rhetsim_intc_plic::plic_class().expect("plic class"))
        .expect("insert plic");
    catalog
        .insert(rhetsim_intc_clint::clint_class().expect("clint class"))
        .expect("insert clint");
    let manifest = r#"
name = "slot-irq-wiring"

[[templates]]
id = "endpoint"
kind = "rhetsim-misc-hotplug-endpoint"

[[slots]]
id = "slot0"
template = "endpoint"
intx = 32
[slots.bdf]
bus = 1
device = 0
function = 0
[slots.window]
base = 0x40000000
size = 0x4000

[[units]]
id = "clint0"
kind = "rhetsim-intc-clint"
[units.config]
num_harts = 2
base = 0x02000000

[[units]]
id = "plic0"
kind = "rhetsim-intc-plic"
[units.config]
num_sources = 64
num_contexts = 2
base = 0x0c000000

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 2147483648
size = 1048576

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = []
[[buses.targets]]
unit = "dram0"
base = 2147483648

[[buses]]
kind = "irq"
id = "plic-irq"
connections = []
"#;
    let manifest = load_from_str(manifest).expect("parse manifest");
    let built = rhetsim_control::execute::build_platform(
        &ManifestDocument::Author(manifest),
        Path::new(""),
        CheckerMode::Off,
        None,
        catalog,
        None,
        None,
    )
    .expect("build platform");
    let root = built.platform.root();
    let line = root
        .irq_router
        .get_line(&rhetsim_core::unit::UnitId::new("slot0"), "irq")
        .expect("slot fixed IRQ line in real root router");
    assert_eq!(line.irq_num, 32);
    let host = built.hotplug_host.as_ref().expect("hotplug host");
    let mut guard = host.lock_or_recover();
    assert!(
        guard.endpoint_msi_sender_for(Some(32)).is_some(),
        "root IRQ sink must be wired into the shared PciHost before slot init"
    );
    // Enable power/link-state notification on root port 0 (bus 0, device 4)
    // and assert slot presence: the root-port INTB handler must raise PLIC
    // source 33, even though clint0 also exposes `IrqSinkCapability`.
    assert!(
        guard.ecam_write(0x3000_0000 + (4 << 15) + 0x58, &0x28u16.to_le_bytes()),
        "write slot control"
    );
    guard
        .set_slot_presence((1, 0, 0), true)
        .expect("assert slot presence");
    drop(guard);
    let root = built.platform.root();
    let plic = root
        .units
        .get(&rhetsim_core::unit::UnitId::new("plic0"))
        .expect("plic unit");
    let plic = plic.lock_or_recover();
    let pending = plic
        .capability::<rhetsim_kit::unit::MemTargetCapability>()
        .expect("plic memory target")
        .read(0x1004, rhetsim_kit::mem::MemAccessSize::U32)
        .expect("read PLIC pending word 1");
    assert_eq!(
        pending & (1 << 1),
        1 << 1,
        "root-port INTx must raise the IRQ-bus sink (PLIC source 33)"
    );
}
