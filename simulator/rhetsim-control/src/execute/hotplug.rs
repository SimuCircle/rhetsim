//! Hotplug slot construction for realized platforms.

use super::hotplug_domain::DomainSlotContainer;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::error::OrchestrationError;
use rhetsim_core::irq::{IrqLine, IrqSink};
use rhetsim_core::mem::MemAttrs;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::sync::{MutexExt, RwLockExt};
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::{IrqSinkCapability, TimerSourceCapability, UnitId};
use rhetsim_hotplug::{
    HotplugContainer, HotplugController, SlotChildFactory, SlotRealizeEnv, SlotTemplateSpec,
    UnitContainer,
};
use rhetsim_kit::{Clock, ComponentBuildCtx, ComponentFactory, DomainPath, SharedCatalog};
use rhetsim_manifest::expanded::DomainTemplateDesc;
use rhetsim_manifest::SlotTemplateDesc;
use rhetsim_pci::{PciEcamTarget, PciHost, PciMmioTarget};
use rhetsim_realizer::Platform;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub(super) type HotplugParts = (Option<HotplugController>, Option<Arc<Mutex<PciHost>>>);

const SLOT_PCI_ECAM_BASE: u64 = rhetsim_pci::DEFAULT_ECAM_BASE;
const SLOT_PCI_ECAM_SIZE: u64 = rhetsim_pci::DEFAULT_ECAM_SIZE;
const SLOT_PCI_MMIO_BASE: u64 = rhetsim_pci::DEFAULT_MMIO_BASE;
const SLOT_PCI_MMIO_SIZE: u64 = rhetsim_pci::DEFAULT_MMIO_SIZE;

fn slot_domain_path(platform: &Platform, name: &str) -> Option<String> {
    platform
        .domains
        .iter()
        .find(|domain| {
            domain.path.as_str() == name || domain.path.as_str().rsplit('.').next() == Some(name)
        })
        .map(|domain| domain.path.as_str().to_string())
}

/// IRQ sink connected to the root domain's IRQ bus, if any.
///
/// Walk declared IRQ-bus targets rather than picking the first unit exposing
/// `IrqSinkCapability`: unrelated units (for example a CLINT) also expose the
/// capability and must not receive PCIe root-port lines.
pub(super) fn root_irq_sink(platform: &Platform) -> Option<Arc<dyn IrqSink>> {
    let view = rhetsim_manifest::DomainView::root(&platform.expanded).ok()?;
    let root = platform.root();
    for bus in view.buses() {
        if let rhetsim_manifest::BusDesc::Irq { connections, .. } = bus {
            for connection in connections {
                let id = UnitId::new(connection.to.clone());
                if let Some(unit) = root.units.get(&id) {
                    let guard = unit.lock_or_recover();
                    if let Some(sink) = guard.capability_owned::<IrqSinkCapability>() {
                        return Some(sink);
                    }
                }
            }
        }
    }
    // Manifests without explicit IRQ-bus connections still need a root
    // controller; skip timer sources (CLINT) that also expose `irq_sink`.
    for id in root.units.all_ids() {
        let Some(unit) = root.units.get(&id) else {
            continue;
        };
        let guard = unit.lock_or_recover();
        if guard.capability_owned::<TimerSourceCapability>().is_some() {
            continue;
        }
        if let Some(sink) = guard.capability_owned::<IrqSinkCapability>() {
            return Some(sink);
        }
    }
    None
}

/// Domain/world lookup used by slot child realize passes.
pub(super) fn slot_world_map(platform: &Platform) -> BTreeMap<String, SecurityWorld> {
    let mut map = BTreeMap::new();
    for (path, world) in &platform.world_map {
        map.insert(path.as_str().to_string(), *world);
        if let Some(leaf) = path.as_str().rsplit('.').next() {
            map.entry(leaf.to_string()).or_insert(*world);
        }
    }
    map
}

struct SlotContext {
    domain: DomainPath,
    mem_bus: Option<Arc<MemBus>>,
    world: SecurityWorld,
}

/// Slot id -> effective domain memory bus lookup for runtime child realize.
pub(super) fn slot_bus_map(platform: &Platform) -> BTreeMap<String, Arc<MemBus>> {
    let mut buses = BTreeMap::new();
    for slot in &platform.expanded.slots {
        let Some(domain_path) = slot_domain_path(platform, slot.effective_domain()) else {
            continue;
        };
        let Some(domain) = platform
            .domains
            .iter()
            .find(|domain| domain.path.as_str() == domain_path)
        else {
            continue;
        };
        if let Some(bus) = domain.buses.mem_buses.values().next() {
            buses.insert(slot.id.clone(), Arc::clone(bus));
        }
    }
    buses
}

pub(super) fn build_hotplug(
    platform: &mut Platform,
    catalog: &SharedCatalog,
    manifest_dir: &Path,
    clock: Clock,
    timeline: Option<TimelineHandle>,
) -> Result<HotplugParts, OrchestrationError> {
    let expanded = platform.expanded.clone();
    if expanded.slots.is_empty() {
        return Ok((None, None));
    }
    let slots = expanded.slots.clone();
    let templates: BTreeMap<String, SlotTemplateDesc> = expanded
        .slot_templates
        .iter()
        .map(|template| (template.id.clone(), template.clone()))
        .collect();
    let domain_templates: BTreeMap<String, DomainTemplateDesc> = expanded
        .domain_templates
        .iter()
        .map(|template| (template.id.clone(), template.clone()))
        .collect();
    let mut template_specs: Vec<SlotTemplateSpec> = expanded
        .slot_templates
        .iter()
        .map(|template| SlotTemplateSpec {
            id: template.id.clone(),
            kind: template.kind.clone(),
            domain: false,
        })
        .collect();
    template_specs.extend(
        expanded
            .domain_templates
            .iter()
            .map(|template| SlotTemplateSpec {
                id: template.id.clone(),
                kind: "domain".to_string(),
                domain: true,
            }),
    );

    // Boot documents inject a `pci0` bus-pci unit whose host owns the static
    // ECAM/MMIO windows; reuse that host so slots and boot devices share one
    // root complex (IRQ routing and windows stay consistent).
    let host = Some(
        rhetsim_pci::find_any_pci_host(&platform.services)
            .unwrap_or_else(|| Arc::new(Mutex::new(PciHost::with_ecam_base(SLOT_PCI_ECAM_BASE)))),
    );
    let root_sink = root_irq_sink(platform);
    if let (Some(host), Some(sink)) = (&host, &root_sink) {
        host.lock_or_recover().wire_irq_sink(Arc::clone(sink));
    }
    let world_map = slot_world_map(platform);
    let mut contexts: BTreeMap<String, SlotContext> = BTreeMap::new();
    let mut mapped_domains: BTreeSet<String> = BTreeSet::new();
    {
        let pci_host = host.as_ref().expect("slots always have a PCI host");
        let mut pci = pci_host.lock_or_recover();
        for slot in &slots {
            let domain_name = slot.effective_domain();
            let Some(domain_path) = slot_domain_path(platform, domain_name) else {
                return Err(OrchestrationError::hotplug(format!(
                    "slot '{}' references unknown domain '{domain_name}'",
                    slot.id
                )));
            };
            let domain = platform
                .domains
                .iter()
                .find(|domain| domain.path.as_str() == domain_path)
                .ok_or_else(|| format!("slot '{}' domain disappeared", slot.id))?;
            if domain.buses.mem_buses.len() != 1 {
                return Err(OrchestrationError::hotplug(format!(
                    "slot '{}' domain '{}' must declare exactly one memory bus (found {})",
                    slot.id,
                    domain_path,
                    domain.buses.mem_buses.len()
                )));
            }
            let bus = domain
                .buses
                .mem_buses
                .values()
                .next()
                .cloned()
                .expect("one memory bus");
            let domain_path = DomainPath::new(domain_path);
            let world = platform
                .world_map
                .get(&domain_path)
                .copied()
                .unwrap_or_default();
            contexts.insert(
                slot.id.clone(),
                SlotContext {
                    domain: domain_path.clone(),
                    mem_bus: Some(Arc::clone(&bus)),
                    world,
                },
            );
            let Some(bdf) = slot.bdf else {
                return Err(OrchestrationError::hotplug(format!(
                    "slot '{}' declares domain '{}' but no fixed BDF",
                    slot.id, domain_name
                )));
            };
            pci.declare_slot(
                (bdf.bus, bdf.device, bdf.function),
                slot.window.map(|window| (window.base, window.size)),
                slot.guest_requests,
            )
            .map_err(|error| format!("slot '{}': {error}", slot.id))?;
            if mapped_domains.insert(domain_path.as_str().to_string()) {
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
                            pci: Arc::clone(pci_host),
                            base: SLOT_PCI_ECAM_BASE,
                            size: SLOT_PCI_ECAM_SIZE,
                        }),
                        SLOT_PCI_ECAM_BASE,
                        MemAttrs::rw().without_dma(),
                        None,
                    )
                    .map_err(|error| {
                        format!(
                            "slot '{}' domain '{}': cannot map PCIe ECAM: {error}",
                            slot.id,
                            domain_path.as_str()
                        )
                    })?;
                    bus.map_dynamic(
                        Arc::new(PciMmioTarget {
                            pci: Arc::clone(pci_host),
                            base: SLOT_PCI_MMIO_BASE,
                            size: SLOT_PCI_MMIO_SIZE,
                        }),
                        SLOT_PCI_MMIO_BASE,
                        MemAttrs::rw().without_dma(),
                        None,
                    )
                    .map_err(|error| {
                        format!(
                            "slot '{}' domain '{}': cannot map PCIe MMIO: {error}",
                            slot.id,
                            domain_path.as_str()
                        )
                    })?;
                }
            }
        }
    }

    let slot_buses: BTreeMap<String, Arc<MemBus>> = contexts
        .iter()
        .filter_map(|(id, context)| {
            context
                .mem_bus
                .as_ref()
                .map(|bus| (id.clone(), Arc::clone(bus)))
        })
        .collect();
    let template_configs = Arc::new(templates);
    let domain_templates = Arc::new(domain_templates);
    let contexts = Arc::new(contexts);
    let factory_contexts = Arc::clone(&contexts);
    let manifest_dir = manifest_dir.to_path_buf();
    let clock = clock.clone();
    let timeline = timeline.clone();
    let services = platform.services.clone();
    let factory_catalog = Arc::clone(catalog);
    let factory_manifest_dir = manifest_dir.clone();
    let factory_clock = clock.clone();
    let factory_timeline = timeline.clone();
    let factory_services = services.clone();
    let factory: SlotChildFactory = Box::new(move |slot, template_ref| {
        if template_ref.domain {
            let template = domain_templates
                .get(&template_ref.id)
                .ok_or_else(|| format!("unknown domain template '{}'", template_ref.id))?
                .clone();
            return Ok(Box::new(DomainSlotContainer::new(
                slot.id.clone(),
                template,
                Arc::clone(&factory_catalog),
                factory_manifest_dir.clone(),
                factory_clock.clone(),
                factory_timeline.clone(),
                factory_services.clone(),
            )) as Box<dyn HotplugContainer>);
        }
        let template = template_configs
            .get(&template_ref.id)
            .ok_or_else(|| format!("unknown slot template '{}'", template_ref.id))?;
        let class = factory_catalog
            .read_or_recover()
            .get(&template.kind)
            .cloned()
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
            return Err(OrchestrationError::hotplug(format!(
                "slot template '{}' kind '{}' is not a unit component",
                template.id, template.kind
            )));
        };
        let id = UnitId::new(slot.id.clone());
        let context = factory_contexts
            .get(&slot.id)
            .ok_or_else(|| format!("slot '{}' has no realize context", slot.id))?;
        let ctx = ComponentBuildCtx {
            id: &id,
            domain: &context.domain,
            kind: &template.kind,
            config: &template.config,
            backend: template.backend,
            timing: template.timing,
            fidelity: level,
            manifest_dir: &manifest_dir,
            boot: None,
            mem_bus: context.mem_bus.clone(),
            world: context.world,
            function_reset: None,
            clock: Some(clock.clone()),
            timeline: timeline.clone(),
            trace_sink: None,
            services: services.clone(),
        };
        let unit = factory(&ctx).map_err(|error| error.to_string())?;
        Ok(Box::new(UnitContainer::new(unit)) as Box<dyn HotplugContainer>)
    });
    let mut controller = HotplugController::new(slots.clone(), template_specs, factory, 4)?;
    {
        let root = platform.root_mut();
        if let Some(sink) = &root_sink {
            for slot in &slots {
                if let Some(intx) = slot.intx {
                    root.irq_router.register_line(
                        &UnitId::new(slot.id.clone()),
                        "irq",
                        IrqLine::new(Arc::clone(sink), intx),
                    );
                }
            }
        }
    }
    let mut host_guard = host.as_ref().map(|host| host.lock_or_recover());
    let mut env = {
        let rhetsim_realizer::DomainRuntime {
            units, irq_router, ..
        } = platform.root_mut();
        SlotRealizeEnv {
            irq_router,
            registry: units.inner(),
            host: host_guard
                .as_deref_mut()
                .map(|guard| guard as &mut dyn rhetsim_core::pci::PciSlotHost),
            slot_buses,
            world_map,
        }
    };
    controller.initialize(&mut env)?;
    drop(host_guard);
    Ok((Some(controller), host))
}
