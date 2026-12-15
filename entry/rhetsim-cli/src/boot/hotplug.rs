//! Boot-path hotplug slot service (A7.4b).
//!
//! The firmware boot path constructs a manifest-declared hotplug controller
//! around the shared [`PciHost`]. Scheduled actions (test-only
//! `--slot-action-at`) and mediated guest Slot Control requests are processed
//! deterministically at boot-loop step boundaries.

use crate::cli::args::ParsedArgs;
use crate::composition::catalog::catalog_and_registry;
use crate::*;
use rhetsim_bus_pci::{GuestSlotAction, ROOT_PORT_GSI_BASE};
use rhetsim_component::{Clock, ComponentBuildCtx, ComponentFactory, DomainPath};
use rhetsim_core::bus::irq_bus::IrqRouter;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::unit::UnitId;
use rhetsim_hotplug::{
    HotplugController, SlotAction, SlotChildFactory, SlotCompletion, SlotOutcome, SlotRealizeEnv,
    SlotRequest, SlotSpec, SlotTemplateSpec,
};
use rhetsim_manifest::SlotTemplateDesc;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// One deterministic scheduled slot action on the boot path.
#[derive(Debug, Clone)]
pub(crate) struct BootSlotAction {
    pub(crate) at_ticks: u64,
    pub(crate) slot: String,
    pub(crate) action: SlotAction,
    /// Stable submission request id.
    pub(crate) request_id: u64,
}

/// Parse repeatable `--slot-action-at MS:SLOT:ACTION` options.
pub(crate) fn parse_slot_actions(
    parsed: &ParsedArgs,
    timebase_hz: u64,
    slots: &[SlotSpec],
) -> Result<Vec<BootSlotAction>, cli::CliError> {
    let mut actions = Vec::new();
    for (index, spec) in parsed.str_all("--slot-action-at").into_iter().enumerate() {
        let mut parts = spec.splitn(3, ':');
        let Some(ms) = parts.next() else {
            return Err(cli::CliError::usage(format!(
                "invalid --slot-action-at '{spec}' (want MS:SLOT:ACTION)"
            )));
        };
        let Some(slot) = parts.next() else {
            return Err(cli::CliError::usage(format!(
                "invalid --slot-action-at '{spec}' (want MS:SLOT:ACTION)"
            )));
        };
        let Some(action) = parts.next() else {
            return Err(cli::CliError::usage(format!(
                "invalid --slot-action-at '{spec}' (want MS:SLOT:ACTION)"
            )));
        };
        let millis: u64 = ms.trim().parse().map_err(|_| {
            cli::CliError::usage(format!("invalid delay '{ms}' in --slot-action-at '{spec}'"))
        })?;
        if !slots.iter().any(|slot_spec| slot_spec.id == slot) {
            return Err(cli::CliError::usage(format!(
                "--slot-action-at references unknown slot '{slot}'"
            )));
        }
        let action = match action {
            "plug" => SlotAction::Plug { template: None },
            "unplug" => SlotAction::Unplug { force: false },
            "power-on" => SlotAction::PowerOn,
            "power-off" => SlotAction::PowerOff,
            "attention-on" => SlotAction::Attention { asserted: true },
            "attention-off" => SlotAction::Attention { asserted: false },
            _ => {
                return Err(cli::CliError::usage(format!(
                    "invalid slot action '{action}' in --slot-action-at '{spec}' \
                     (expected plug|unplug|power-on|power-off|attention-on|attention-off)"
                )));
            }
        };
        actions.push(BootSlotAction {
            at_ticks: millis.saturating_mul(timebase_hz / 1000),
            slot: slot.to_string(),
            action,
            request_id: index as u64 + 1,
        });
    }
    actions.sort_by_key(|action| (action.at_ticks, action.request_id));
    Ok(actions)
}

/// Boot-path slot controller bound to the shared PCI host.
pub(crate) struct BootSlotService {
    controller: HotplugController,
    host: Arc<Mutex<PciHost>>,
    irq_router: IrqRouter,
    registry: UnitRegistry,
    actions: Vec<BootSlotAction>,
    next_action: usize,
}

fn find_pci_host(root: &rhetsim_manifest::DomainRuntime) -> Option<Arc<Mutex<PciHost>>> {
    for id in root.units.all_ids() {
        let unit = root.units.get(&id)?;
        let guard = unit.lock().ok()?;
        let Some(handle) = guard.shared_handle() else {
            continue;
        };
        if let Ok(host) = handle.downcast::<Mutex<PciHost>>() {
            return Some(host);
        }
    }
    None
}

/// Configure the PCI host bridge and build the slot controller for the root
/// domain. PCI-specific wiring stays in this platform service; generic boot
/// code only supplies manifest slots and the primary IRQ sink.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_root_slots(
    root: &rhetsim_manifest::DomainRuntime,
    slot_specs: &[SlotSpec],
    slot_templates: &[SlotTemplateDesc],
    slot_actions: Vec<BootSlotAction>,
    root_bus: Arc<MemBus>,
    manifest_dir: &Path,
    irq_sink: Option<Arc<dyn IrqSink>>,
) -> Result<Option<BootSlotService>, cli::CliError> {
    let host = find_pci_host(root);
    let Some(host) = host else {
        if slot_specs.is_empty() {
            return Ok(None);
        }
        return Err(cli::CliError::runtime("slot controller has no PCI host"));
    };
    {
        let mut host_guard = host
            .lock()
            .map_err(|_| cli::CliError::runtime("PCI host bridge lock poisoned"))?;
        if let Some(sink) = irq_sink {
            host_guard.set_endpoint_irq_sink(sink.clone());
            host_guard.set_root_port_irq_handler(Box::new(move |gsi, level| {
                let port = u32::from(gsi.saturating_sub(ROOT_PORT_GSI_BASE));
                let irq = PCI_INTX_IRQ_BASE + port * PCI_INTX_LINES_PER_PORT + 1;
                let _ = if level {
                    sink.raise(irq)
                } else {
                    sink.lower(irq)
                };
            }));
        }
        for slot in slot_specs {
            let bdf = slot
                .bdf
                .ok_or_else(|| cli::CliError::runtime("slot is missing a fixed BDF"))?;
            host_guard
                .declare_slot(
                    (bdf.bus, bdf.device, bdf.function),
                    slot.window.map(|window| (window.base, window.size)),
                    slot.guest_requests,
                )
                .map_err(|error| cli::CliError::runtime(format!("slot '{}': {error}", slot.id)))?;
            info!(
                target: "boot",
                "  pci slot '{}' @ {:02x}:{:02x}.{} window={:?} guest_requests={}",
                slot.id,
                bdf.bus,
                bdf.device,
                bdf.function,
                slot.window.map(|window| (window.base, window.size)),
                slot.guest_requests
            );
        }
    }
    if slot_specs.is_empty() {
        return Ok(None);
    }
    Some(
        BootSlotService::new(
            slot_specs,
            slot_templates,
            host,
            root_bus,
            manifest_dir,
            slot_actions,
        )
        .map_err(cli::CliError::runtime),
    )
    .transpose()
}

impl BootSlotService {
    /// Build and initialize the slot controller for manifest `slots`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        slots: &[SlotSpec],
        templates: &[SlotTemplateDesc],
        host: Arc<Mutex<PciHost>>,
        bus: Arc<MemBus>,
        manifest_dir: &Path,
        actions: Vec<BootSlotAction>,
    ) -> Result<Self, String> {
        let (catalog, _registry) =
            catalog_and_registry().map_err(|error| format!("slot catalog: {error}"))?;
        let catalog = Arc::new(catalog);
        let template_map: Arc<BTreeMap<String, SlotTemplateDesc>> = Arc::new(
            templates
                .iter()
                .map(|template| (template.id.clone(), template.clone()))
                .collect(),
        );
        let template_specs: Vec<SlotTemplateSpec> = templates
            .iter()
            .map(|template| SlotTemplateSpec {
                id: template.id.clone(),
                kind: template.kind.clone(),
            })
            .collect();
        let manifest_dir = manifest_dir.to_path_buf();
        let factory: SlotChildFactory = Box::new(move |slot, template_ref| {
            let template = template_map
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
            let domain = DomainPath::root();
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
                mem_bus: Some(Arc::clone(&bus)),
                function_reset: None,
                clock: Some(Clock::manual()),
                timeline: None,
                trace_sink: None,
            };
            factory(&ctx).map_err(|error| error.to_string())
        });
        let mut controller = HotplugController::new(slots.to_vec(), template_specs, factory, 4)?;
        let mut irq_router = IrqRouter::new();
        let registry = UnitRegistry::new();
        let mut host_guard = host
            .lock()
            .map_err(|_| "PCI host lock poisoned".to_string())?;
        {
            let mut env = SlotRealizeEnv {
                irq_router: &mut irq_router,
                registry: &registry,
                host: Some(&mut *host_guard as &mut dyn std::any::Any),
            };
            controller.initialize(&mut env)?;
        }
        drop(host_guard);
        Ok(Self {
            controller,
            host,
            irq_router,
            registry,
            actions,
            next_action: 0,
        })
    }

    /// Next pending scheduled action tick, if any.
    pub(crate) fn next_action_tick(&self) -> Option<u64> {
        self.actions
            .get(self.next_action)
            .map(|action| action.at_ticks)
    }

    /// Apply due scheduled actions, drain guest requests and step the
    /// controller by one deterministic platform step.
    pub(crate) fn service(&mut self, now_ticks: u64) -> bool {
        let mut changed = false;
        while self
            .actions
            .get(self.next_action)
            .is_some_and(|action| action.at_ticks <= now_ticks)
        {
            let action = self.actions[self.next_action].clone();
            self.next_action += 1;
            let submit = self.controller.submit(SlotRequest {
                request_id: action.request_id,
                slot: action.slot.clone(),
                action: action.action.clone(),
            });
            if submit.accepted {
                info!(
                    target: "boot",
                    "action submitted slot={} action={} request_id={}",
                    submit.slot, submit.action, submit.request_id
                );
            } else {
                warn!(
                    target: "boot",
                    "action denied slot={} action={} reason={}",
                    submit.slot,
                    submit.action,
                    submit.reason.as_deref().unwrap_or("-")
                );
            }
            changed = true;
        }

        let guest_requests = match self.host.lock() {
            Ok(mut host) => host.take_guest_slot_requests(),
            Err(_) => Vec::new(),
        };
        for request in guest_requests {
            let Some(slot) = self
                .controller
                .slot_for_bdf(request.bdf)
                .map(str::to_string)
            else {
                continue;
            };
            let action = match request.action {
                GuestSlotAction::PowerOn => SlotAction::PowerOn,
                GuestSlotAction::PowerOff => SlotAction::PowerOff,
                GuestSlotAction::Attention { asserted } => SlotAction::Attention { asserted },
            };
            let submit = self.controller.submit_guest(&slot, action);
            if submit.accepted {
                info!(
                    target: "boot",
                    "guest request slot={} action={} request_id={}",
                    submit.slot, submit.action, submit.request_id
                );
            } else {
                warn!(
                    target: "boot",
                    "guest request denied slot={} action={} reason={}",
                    submit.slot,
                    submit.action,
                    submit.reason.as_deref().unwrap_or("-")
                );
            }
            changed = true;
        }

        let completions = {
            let mut host_guard = match self.host.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let mut env = SlotRealizeEnv {
                irq_router: &mut self.irq_router,
                registry: &self.registry,
                host: Some(&mut *host_guard as &mut dyn std::any::Any),
            };
            self.controller.step(&mut env)
        };
        if !completions.is_empty() {
            changed = true;
            for completion in &completions {
                log_completion(completion);
            }
        }
        changed
    }
}

fn log_completion(completion: &SlotCompletion) {
    let state = &completion.state;
    info!(
        target: "boot",
        "slot.event kind={} slot={} action={} outcome={} forced={} presence={} power={} attention={} state={} detail={}",
        completion.event_kind(),
        completion.slot,
        completion.action,
        match completion.outcome {
            SlotOutcome::Completed => "completed",
            SlotOutcome::Error => "error",
        },
        completion.forced,
        state.presence.name(),
        state.power.name(),
        state.attention.name(),
        state.state.name(),
        completion.detail
    );
}
