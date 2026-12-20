//! Hotplug slot construction for realized platforms.

use rhetsim_core::bus::irq_bus::IrqRouter;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::mem::MemAttrs;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::UnitId;
use rhetsim_hotplug::{HotplugController, SlotChildFactory, SlotRealizeEnv, SlotTemplateSpec};
use rhetsim_kit::{Clock, ComponentBuildCtx, ComponentCatalog, ComponentFactory, DomainPath};
use rhetsim_manifest::SlotTemplateDesc;
use rhetsim_pci::{PciEcamTarget, PciHost, PciMmioTarget};
use rhetsim_realizer::Platform;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub(super) type HotplugParts = (Option<HotplugController>, Option<Arc<Mutex<PciHost>>>);

const SLOT_PCI_ECAM_BASE: u64 = 0x3000_0000;
const SLOT_PCI_ECAM_SIZE: u64 = 0x0100_0000;
const SLOT_PCI_MMIO_BASE: u64 = 0x4000_0000;
const SLOT_PCI_MMIO_SIZE: u64 = 0x4000_0000;

fn slot_domain_path(platform: &Platform, name: &str) -> Option<String> {
    platform
        .domains
        .iter()
        .find(|domain| {
            domain.path.as_str() == name || domain.path.as_str().rsplit('.').next() == Some(name)
        })
        .map(|domain| domain.path.as_str().to_string())
}

pub(super) fn build_hotplug(
    platform: &Platform,
    catalog: &Arc<ComponentCatalog>,
    manifest_dir: &Path,
) -> Result<HotplugParts, String> {
    let expanded = &platform.expanded;
    if expanded.slots.is_empty() {
        return Ok((None, None));
    }
    let templates: BTreeMap<String, SlotTemplateDesc> = expanded
        .slot_templates
        .iter()
        .map(|template| (template.id.clone(), template.clone()))
        .collect();
    let template_specs: Vec<SlotTemplateSpec> = expanded
        .slot_templates
        .iter()
        .map(|template| SlotTemplateSpec {
            id: template.id.clone(),
            kind: template.kind.clone(),
        })
        .collect();

    let bound = expanded.slots.iter().any(|slot| slot.domain.is_some());
    let host =
        if bound {
            // Boot documents inject a `pci0` bus-pci unit whose host owns the
            // static ECAM/MMIO windows; reuse that host so slots and boot devices
            // share one root complex (IRQ routing and windows stay consistent).
            let existing = rhetsim_pci::find_any_pci_host(&platform.services);
            Some(existing.unwrap_or_else(|| {
                Arc::new(Mutex::new(PciHost::with_ecam_base(SLOT_PCI_ECAM_BASE)))
            }))
        } else {
            None
        };
    let mut slot_buses: BTreeMap<String, Arc<MemBus>> = BTreeMap::new();
    let mut mapped_domains: BTreeSet<String> = BTreeSet::new();
    if let Some(host) = &host {
        let mut pci = host.lock_or_recover();
        for slot in &expanded.slots {
            let Some(domain_name) = &slot.domain else {
                continue;
            };
            let Some(domain_path) = slot_domain_path(platform, domain_name) else {
                return Err(format!(
                    "slot '{}' references unknown domain '{domain_name}'",
                    slot.id
                ));
            };
            let domain = platform
                .domains
                .iter()
                .find(|domain| domain.path.as_str() == domain_path)
                .ok_or_else(|| format!("slot '{}' domain disappeared", slot.id))?;
            if domain.buses.mem_buses.len() != 1 {
                return Err(format!(
                    "slot '{}' domain '{}' must declare exactly one memory bus (found {})",
                    slot.id,
                    domain_path,
                    domain.buses.mem_buses.len()
                ));
            }
            let bus = domain
                .buses
                .mem_buses
                .values()
                .next()
                .cloned()
                .expect("one memory bus");
            slot_buses.insert(slot.id.clone(), Arc::clone(&bus));
            let Some(bdf) = slot.bdf else {
                return Err(format!(
                    "slot '{}' declares domain '{}' but no fixed BDF",
                    slot.id, domain_name
                ));
            };
            pci.declare_slot(
                (bdf.bus, bdf.device, bdf.function),
                slot.window.map(|window| (window.base, window.size)),
                slot.guest_requests,
            )
            .map_err(|error| format!("slot '{}': {error}", slot.id))?;
            if mapped_domains.insert(domain_path.clone()) {
                // A boot-injected `pci0` host already owns a static window
                // covering the ECAM base in the root domain; mapping again
                // would overlap. Only dynamic-map the windows when they are
                // not already covered.
                let ecam_covered = bus
                    .dump_mappings(None)
                    .iter()
                    .any(|m| m.base <= SLOT_PCI_ECAM_BASE && m.base + m.size > SLOT_PCI_ECAM_BASE);
                if !ecam_covered {
                    bus.map_dynamic(
                        Arc::new(PciEcamTarget {
                            pci: Arc::clone(host),
                            base: SLOT_PCI_ECAM_BASE,
                            size: SLOT_PCI_ECAM_SIZE,
                        }),
                        SLOT_PCI_ECAM_BASE,
                        MemAttrs::rw(),
                        None,
                    )
                    .map_err(|error| {
                        format!(
                            "slot '{}' domain '{}': cannot map PCIe ECAM: {error}",
                            slot.id, domain_path
                        )
                    })?;
                    bus.map_dynamic(
                        Arc::new(PciMmioTarget {
                            pci: Arc::clone(host),
                            base: SLOT_PCI_MMIO_BASE,
                            size: SLOT_PCI_MMIO_SIZE,
                        }),
                        SLOT_PCI_MMIO_BASE,
                        MemAttrs::rw(),
                        None,
                    )
                    .map_err(|error| {
                        format!(
                            "slot '{}' domain '{}': cannot map PCIe MMIO: {error}",
                            slot.id, domain_path
                        )
                    })?;
                }
            }
        }
    }

    let template_configs = Arc::new(templates);
    let slot_buses = Arc::new(slot_buses);
    let catalog = Arc::clone(catalog);
    let manifest_dir = manifest_dir.to_path_buf();
    let world_map = platform.world_map.clone();
    let factory: SlotChildFactory = Box::new(move |slot, template_ref| {
        let template = template_configs
            .get(&template_ref.id)
            .ok_or_else(|| format!("unknown slot template '{}'", template_ref.id))?;
        let class = catalog
            .get(&template.kind)
            .ok_or_else(|| format!("unknown component kind '{}'", template.kind))?;
        class
            .validate_config_value(&template.config)
            .map_err(|error| format!("invalid config: {error}"))?;
        let level = template
            .fidelity
            .map(|fidelity| fidelity.level())
            .filter(|level| class.fidelities.contains(level))
            .unwrap_or_else(|| class.default_fidelity());
        let ComponentFactory::Unit(factory) = class.factory_for(level) else {
            return Err(format!(
                "slot template '{}' kind '{}' is not a unit component",
                template.id, template.kind
            ));
        };
        let id = UnitId::new(slot.id.clone());
        let domain = DomainPath::new(slot.domain.clone().unwrap_or_else(|| "root".to_string()));
        let ctx = ComponentBuildCtx {
            id: &id,
            domain: &domain,
            kind: &template.kind,
            config: &template.config,
            backend: template.backend,
            timing: template.timing,
            fidelity: level,
            manifest_dir: &manifest_dir,
            boot: None,
            mem_bus: slot_buses.get(&slot.id).cloned(),
            world: world_map.get(&domain).copied().unwrap_or_default(),
            function_reset: None,
            clock: Some(Clock::manual()),
            timeline: None,
            trace_sink: None,
            services: Default::default(),
        };
        factory(&ctx).map_err(|error| error.to_string())
    });
    let mut controller =
        HotplugController::new(expanded.slots.clone(), template_specs, factory, 4)?;
    let mut irq_router = IrqRouter::new();
    let registry = UnitRegistry::new();
    let mut host_guard = host.as_ref().map(|host| host.lock_or_recover());
    let mut env = SlotRealizeEnv {
        irq_router: &mut irq_router,
        registry: &registry,
        host: host_guard
            .as_deref_mut()
            .map(|guard| guard as &mut dyn std::any::Any),
        world_map: platform
            .world_map
            .iter()
            .map(|(path, world)| (path.as_str().to_string(), *world))
            .collect(),
    };
    controller.initialize(&mut env)?;
    drop(host_guard);
    Ok((Some(controller), host))
}
