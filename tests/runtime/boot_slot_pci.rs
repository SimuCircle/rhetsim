//! Boot-injected `pci0` host and domain-bound hotplug slots share one
//! PciHost: the slot controller reuses the boot document's host instead of
//! building a second root complex whose ECAM would overlap the static
//! window, and whose IRQ sink would never be wired by the boot attach path.

#[path = "../support/mod.rs"]
mod support;

use rhetsim_core::checker::CheckerMode;
use rhetsim_core::sync::MutexExt;
use rhetsim_kit::ComponentCatalog;
use rhetsim_manifest::{load_from_str, ManifestDocument};
use rhetsim_pci::PciHost;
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
            guard.shared_handle()?.downcast::<Mutex<PciHost>>().ok()
        })
        .expect("pci0 exposes a PciHost handle");
    assert!(
        Arc::ptr_eq(&slot_host, &boot_host),
        "the slot controller must reuse the boot document's PciHost"
    );
}
