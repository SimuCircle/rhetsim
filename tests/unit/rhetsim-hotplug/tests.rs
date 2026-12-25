use rhetsim_core::bus::irq_bus::IrqRouter;
use rhetsim_core::error::RhetResult;
use rhetsim_core::pci::{PciFunction, PciSlotHost};
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::unit::QuiesceStatus;
use rhetsim_core::unit::RealizeCtx;
use rhetsim_core::unit::SlotBinding;
use rhetsim_core::unit::Unit;
use rhetsim_core::unit::UnitId;
use rhetsim_core::unit::UnitPowerState;
use rhetsim_hotplug::*;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy)]
struct Behavior {
    quiesce: QuiesceStatus,
    fail_realize: bool,
    fail_power: bool,
}

struct TestUnit {
    id: UnitId,
    behavior: Behavior,
    log: Arc<Mutex<Vec<String>>>,
}

impl Unit for TestUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-slot-child"
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx<'_>) -> RhetResult<()> {
        self.log.lock().unwrap().push("realize".to_string());
        if self.behavior.fail_realize {
            Err(rhetsim_core::error::RhetError::RealizeFailed(
                "injected realize failure".to_string(),
            ))
        } else {
            Ok(())
        }
    }

    fn unrealize(&mut self) -> RhetResult<()> {
        self.log.lock().unwrap().push("unrealize".to_string());
        Ok(())
    }

    fn quiesce(&mut self) -> QuiesceStatus {
        self.log.lock().unwrap().push("quiesce".to_string());
        self.behavior.quiesce
    }

    fn set_power(&mut self, state: UnitPowerState) -> RhetResult<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("power:{}", state.name()));
        if self.behavior.fail_power {
            Err(rhetsim_core::error::RhetError::NotSupported(
                "injected power failure",
            ))
        } else {
            Ok(())
        }
    }

    fn shutdown(&mut self) -> RhetResult<()> {
        self.log.lock().unwrap().push("shutdown".to_string());
        Ok(())
    }
}

rhetsim_kit::unit::unit_capabilities! {
    TestUnit {
    }
}

fn spec(id: &str) -> SlotSpec {
    SlotSpec {
        id: id.to_string(),
        template: "endpoint".to_string(),
        domain: None,
        bdf: Some(SlotBdf {
            bus: 1,
            device: 0,
            function: 0,
        }),
        intx: Some(7),
        window: Some(SlotWindow {
            base: 0x1000_0000,
            size: 0x1000,
        }),
        initial_presence: false,
        initial_power: SlotPowerState::Off,
        guest_requests: false,
        quiesce_timeout_steps: None,
    }
}

fn controller(
    slots: Vec<SlotSpec>,
    behavior: Behavior,
    timeout: u64,
) -> (HotplugController, Arc<Mutex<Vec<String>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let factory_log = Arc::clone(&log);
    let factory: SlotChildFactory = Box::new(move |slot, _template| {
        Ok(
            Box::new(rhetsim_hotplug::UnitContainer::new(Box::new(TestUnit {
                id: UnitId::new(slot.id.clone()),
                behavior,
                log: Arc::clone(&factory_log),
            }))) as Box<dyn rhetsim_hotplug::HotplugContainer>,
        )
    });
    let controller = HotplugController::new(
        slots,
        vec![SlotTemplateSpec {
            id: "endpoint".to_string(),
            kind: "test-slot-child".to_string(),
            domain: false,
        }],
        factory,
        timeout,
    )
    .expect("controller");
    (controller, log)
}

fn env_step(controller: &mut HotplugController) -> Vec<SlotCompletion> {
    let mut irq_router = IrqRouter::new();
    let registry = UnitRegistry::new();
    let mut env = SlotRealizeEnv {
        irq_router: &mut irq_router,
        registry: &registry,
        host: None,
        slot_buses: BTreeMap::new(),
        world_map: BTreeMap::new(),
    };
    controller.step(&mut env)
}

fn request(id: u64, slot: &str, action: SlotAction) -> SlotRequest {
    SlotRequest {
        request_id: id,
        slot: slot.to_string(),
        action,
    }
}

#[test]
fn plug_power_attention_and_unplug_lifecycle() {
    let behavior = Behavior {
        quiesce: QuiesceStatus::Ready,
        fail_realize: false,
        fail_power: false,
    };
    let (mut controller, log) = controller(vec![spec("slot0")], behavior, 3);
    let initial = controller.snapshot();
    assert_eq!(initial.slots.len(), 1);
    assert_eq!(initial.slots[0].presence, SlotPresence::Absent);
    assert_eq!(initial.slots[0].state, SlotLifecycle::Absent);

    let accepted = controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
    assert!(accepted.accepted);
    let completions = env_step(&mut controller);
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].outcome, SlotOutcome::Completed);
    assert_eq!(completions[0].event_kind(), "slot.plug.completed");
    let status = controller.slot_status("slot0").unwrap();
    assert_eq!(status.presence, SlotPresence::Present);
    assert_eq!(status.state, SlotLifecycle::PoweredOff);
    assert_eq!(status.child_kind.as_deref(), Some("test-slot-child"));

    assert!(
        controller
            .submit(request(2, "slot0", SlotAction::PowerOn))
            .accepted
    );
    let completions = env_step(&mut controller);
    assert_eq!(completions[0].event_kind(), "slot.power.completed");
    let status = controller.slot_status("slot0").unwrap();
    assert_eq!(status.power, SlotPowerState::On);
    assert_eq!(status.state, SlotLifecycle::Active);

    assert!(
        controller
            .submit(request(
                3,
                "slot0",
                SlotAction::Attention { asserted: true }
            ))
            .accepted
    );
    let completions = env_step(&mut controller);
    assert_eq!(completions[0].event_kind(), "slot.attention.completed");
    assert_eq!(
        controller.slot_status("slot0").unwrap().attention,
        SlotAttention::Asserted
    );

    assert!(
        controller
            .submit(request(4, "slot0", SlotAction::Unplug { force: false }))
            .accepted
    );
    let completions = env_step(&mut controller);
    assert_eq!(completions[0].event_kind(), "slot.unplug.completed");
    assert!(!completions[0].forced);
    let status = controller.slot_status("slot0").unwrap();
    assert_eq!(status.presence, SlotPresence::Absent);
    assert_eq!(status.power, SlotPowerState::Off);
    assert_eq!(status.attention, SlotAttention::Idle);
    assert!(status.child_kind.is_none());
    let events = log.lock().unwrap().clone();
    assert_eq!(
        events,
        vec![
            "realize",
            "power:on",
            "quiesce",
            "power:off",
            "unrealize",
            "shutdown",
        ]
    );
}

#[test]
fn quiesce_timeout_is_deterministic_and_force_records_override() {
    let behavior = Behavior {
        quiesce: QuiesceStatus::Pending,
        fail_realize: false,
        fail_power: false,
    };
    let (mut controller, _log) = controller(vec![spec("slot0")], behavior, 2);
    controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
    env_step(&mut controller);
    controller.submit(request(2, "slot0", SlotAction::Unplug { force: false }));
    assert!(env_step(&mut controller).is_empty());
    let completions = env_step(&mut controller);
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].outcome, SlotOutcome::Error);
    assert_eq!(completions[0].event_kind(), "slot.error");
    assert!(completions[0].detail.contains("quiesce timeout"));
    assert_eq!(
        controller.slot_status("slot0").unwrap().presence,
        SlotPresence::Present
    );

    controller.submit(request(3, "slot0", SlotAction::Unplug { force: true }));
    let completions = env_step(&mut controller);
    assert_eq!(completions[0].outcome, SlotOutcome::Completed);
    assert!(completions[0].forced);
    assert!(completions[0].detail.contains("forced unplug"));
    assert_eq!(
        controller.slot_status("slot0").unwrap().presence,
        SlotPresence::Absent
    );
}

#[test]
fn denied_requests_validate_preconditions_and_resources() {
    let behavior = Behavior {
        quiesce: QuiesceStatus::Ready,
        fail_realize: false,
        fail_power: false,
    };
    let mut slot = spec("slot0");
    slot.initial_presence = true;
    slot.initial_power = SlotPowerState::On;
    let mut controller_raw = controller(vec![slot], behavior, 2);
    {
        let mut irq_router = IrqRouter::new();
        let registry = UnitRegistry::new();
        let mut env = SlotRealizeEnv {
            irq_router: &mut irq_router,
            registry: &registry,
            host: None,
            slot_buses: BTreeMap::new(),
            world_map: BTreeMap::new(),
        };
        controller_raw.0.initialize(&mut env).expect("initialize");
    }
    let controller = &mut controller_raw.0;
    assert_eq!(
        controller.slot_status("slot0").unwrap().presence,
        SlotPresence::Present
    );
    let denied = controller.submit(request(1, "missing", SlotAction::Plug { template: None }));
    assert!(!denied.accepted);
    assert!(denied.reason.unwrap().contains("unknown slot"));
    let denied = controller.submit(request(2, "slot0", SlotAction::Plug { template: None }));
    assert!(!denied.accepted);
    assert!(denied.reason.unwrap().contains("already present"));
    let denied = controller.submit(request(
        3,
        "slot0",
        SlotAction::Plug {
            template: Some("other".to_string()),
        },
    ));
    assert!(!denied.accepted);
    let denied = controller.submit(request(4, "slot0", SlotAction::PowerOn));
    assert!(!denied.accepted);
    assert!(denied.reason.unwrap().contains("already powered on"));

    assert!(
        controller
            .submit(request(5, "slot0", SlotAction::PowerOff))
            .accepted
    );
    let denied = controller.submit(request(6, "slot0", SlotAction::Unplug { force: false }));
    assert!(!denied.accepted);
    assert!(denied.reason.unwrap().contains("pending"));
}

#[test]
fn realize_and_power_failures_roll_back_state() {
    let fail_realize = Behavior {
        quiesce: QuiesceStatus::Ready,
        fail_realize: true,
        fail_power: false,
    };
    let (mut realize_ctrl, _log) = controller(vec![spec("slot0")], fail_realize, 2);
    realize_ctrl.submit(request(1, "slot0", SlotAction::Plug { template: None }));
    let completions = env_step(&mut realize_ctrl);
    assert_eq!(completions[0].outcome, SlotOutcome::Error);
    assert!(completions[0].detail.contains("realize failed"));
    assert_eq!(
        realize_ctrl.slot_status("slot0").unwrap().presence,
        SlotPresence::Absent
    );

    let fail_power = Behavior {
        quiesce: QuiesceStatus::Ready,
        fail_realize: false,
        fail_power: true,
    };
    let (mut power_ctrl, _log) = controller(vec![spec("slot0")], fail_power, 2);
    power_ctrl.submit(request(1, "slot0", SlotAction::Plug { template: None }));
    env_step(&mut power_ctrl);
    power_ctrl.submit(request(2, "slot0", SlotAction::PowerOn));
    let completions = env_step(&mut power_ctrl);
    assert_eq!(completions[0].outcome, SlotOutcome::Error);
    let status = power_ctrl.slot_status("slot0").unwrap();
    assert_eq!(status.power, SlotPowerState::Off);
    assert_eq!(status.state, SlotLifecycle::PoweredOff);
}
struct EndpointUnit {
    id: UnitId,
    log: Arc<Mutex<Vec<String>>>,
    fail_attach: bool,
    fail_power: bool,
}

impl Unit for EndpointUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-slot-endpoint"
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx<'_>) -> RhetResult<()> {
        self.log.lock().unwrap().push("realize".to_string());
        Ok(())
    }

    fn unrealize(&mut self) -> RhetResult<()> {
        self.log.lock().unwrap().push("unrealize".to_string());
        Ok(())
    }

    fn set_power(&mut self, state: UnitPowerState) -> RhetResult<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("power:{}", state.name()));
        Ok(())
    }

    fn shutdown(&mut self) -> RhetResult<()> {
        self.log.lock().unwrap().push("shutdown".to_string());
        Ok(())
    }
}

rhetsim_kit::unit::unit_capabilities! {
    EndpointUnit {
        slot_endpoint: |this| {
            Some(this)
        },
    }
}

impl rhetsim_core::unit::SlotEndpoint for EndpointUnit {
    fn attach(&mut self, _host: &mut dyn PciSlotHost, binding: &SlotBinding) -> RhetResult<()> {
        self.log.lock().unwrap().push(format!(
            "attach:bdf={:?}:intx={:?}",
            binding.bdf, binding.intx
        ));
        if self.fail_attach {
            return Err(rhetsim_core::error::RhetError::NotSupported(
                "injected attach failure",
            ));
        }
        Ok(())
    }
    fn detach(&mut self, _host: &mut dyn PciSlotHost, _binding: &SlotBinding) -> RhetResult<()> {
        self.log.lock().unwrap().push("detach".to_string());
        Ok(())
    }
    fn set_power(
        &mut self,
        _host: &mut dyn PciSlotHost,
        _binding: &SlotBinding,
        on: bool,
    ) -> RhetResult<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("endpoint-power:{on}"));
        if self.fail_power && on {
            return Err(rhetsim_core::error::RhetError::NotSupported(
                "injected endpoint power failure",
            ));
        }
        Ok(())
    }
    fn set_attention(
        &mut self,
        _host: &mut dyn PciSlotHost,
        _binding: &SlotBinding,
        asserted: bool,
    ) -> RhetResult<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("endpoint-attention:{asserted}"));
        Ok(())
    }
}

fn endpoint_controller(
    _behavior: Behavior,
    fail_attach: bool,
    fail_power: bool,
) -> (HotplugController, Arc<Mutex<Vec<String>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let factory_log = Arc::clone(&log);
    let factory: SlotChildFactory = Box::new(move |slot, _template| {
        Ok(Box::new(rhetsim_hotplug::UnitContainer::new(Box::new(
            EndpointUnit {
                id: UnitId::new(slot.id.clone()),
                log: Arc::clone(&factory_log),
                fail_attach,
                fail_power,
            },
        ))) as Box<dyn rhetsim_hotplug::HotplugContainer>)
    });
    let controller = HotplugController::new(
        vec![spec("slot0")],
        vec![SlotTemplateSpec {
            id: "endpoint".to_string(),
            kind: "test-slot-endpoint".to_string(),
            domain: false,
        }],
        factory,
        2,
    )
    .expect("controller");
    (controller, log)
}

struct DummyHost;

impl PciSlotHost for DummyHost {
    fn bind_slot_function(
        &mut self,
        _bdf: (u8, u8, u8),
        _device: Box<dyn PciFunction>,
    ) -> RhetResult<()> {
        Ok(())
    }

    fn detach_slot_function(&mut self, _bdf: (u8, u8, u8)) -> RhetResult<()> {
        Ok(())
    }

    fn set_slot_presence(&mut self, _bdf: (u8, u8, u8), _present: bool) -> RhetResult<()> {
        Ok(())
    }

    fn set_slot_power(&mut self, _bdf: (u8, u8, u8), _on: bool) -> RhetResult<()> {
        Ok(())
    }

    fn set_slot_attention(&mut self, _bdf: (u8, u8, u8), _asserted: bool) -> RhetResult<()> {
        Ok(())
    }

    fn slot_power_on(&self, _bdf: (u8, u8, u8)) -> Option<bool> {
        None
    }

    fn endpoint_msi_sender_for(
        &self,
        _fixed_irq: Option<u32>,
    ) -> Option<Arc<dyn rhetsim_core::irq::MsiSender>> {
        None
    }
}

fn env_step_with_host(
    controller: &mut HotplugController,
    host: &mut DummyHost,
) -> Vec<SlotCompletion> {
    let mut irq_router = IrqRouter::new();
    let registry = UnitRegistry::new();
    let mut env = SlotRealizeEnv {
        irq_router: &mut irq_router,
        registry: &registry,
        host: Some(host),
        slot_buses: BTreeMap::new(),
        world_map: BTreeMap::new(),
    };
    controller.step(&mut env)
}

#[test]
fn slot_endpoint_hooks_follow_lifecycle_order() {
    let behavior = Behavior {
        quiesce: QuiesceStatus::Ready,
        fail_realize: false,
        fail_power: false,
    };
    let (mut controller, log) = endpoint_controller(behavior, false, false);
    let mut host = DummyHost;
    controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
    let completions = env_step_with_host(&mut controller, &mut host);
    assert_eq!(completions[0].outcome, SlotOutcome::Completed);
    controller.submit(request(2, "slot0", SlotAction::PowerOn));
    env_step_with_host(&mut controller, &mut host);
    controller.submit(request(
        3,
        "slot0",
        SlotAction::Attention { asserted: true },
    ));
    env_step_with_host(&mut controller, &mut host);
    controller.submit(request(4, "slot0", SlotAction::Unplug { force: false }));
    let completions = env_step_with_host(&mut controller, &mut host);
    assert_eq!(completions[0].outcome, SlotOutcome::Completed);
    let events = log.lock().unwrap().clone();
    assert_eq!(
        events,
        vec![
            "realize",
            "attach:bdf=Some((1, 0, 0)):intx=Some(7)",
            "power:on",
            "endpoint-power:true",
            "endpoint-attention:true",
            "power:off",
            "endpoint-power:false",
            "detach",
            "unrealize",
            "shutdown",
        ]
    );
}

#[test]
fn slot_endpoint_failures_roll_back_state() {
    let behavior = Behavior {
        quiesce: QuiesceStatus::Ready,
        fail_realize: false,
        fail_power: false,
    };
    let (mut controller, log) = endpoint_controller(behavior, true, false);
    let mut host = DummyHost;
    controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
    let completions = env_step_with_host(&mut controller, &mut host);
    assert_eq!(completions[0].outcome, SlotOutcome::Error);
    assert!(completions[0].detail.contains("attach failed"));
    let status = controller.slot_status("slot0").unwrap();
    assert_eq!(status.presence, SlotPresence::Absent);
    assert_eq!(status.child_kind, None);
    let events = log.lock().unwrap().clone();
    assert!(events.contains(&"detach".to_string()));
    assert!(events.contains(&"unrealize".to_string()));

    let (mut controller, log) = endpoint_controller(behavior, false, true);
    controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
    env_step_with_host(&mut controller, &mut host);
    controller.submit(request(2, "slot0", SlotAction::PowerOn));
    let completions = env_step_with_host(&mut controller, &mut host);
    assert_eq!(completions[0].outcome, SlotOutcome::Error);
    let status = controller.slot_status("slot0").unwrap();
    assert_eq!(status.power, SlotPowerState::Off);
    // Unit power is rolled back after the endpoint rejects the change.
    let events = log.lock().unwrap().clone();
    assert!(events.contains(&"power:on".to_string()));
    assert!(events.contains(&"power:off".to_string()));
    assert!(events.contains(&"endpoint-power:true".to_string()));
}
#[test]
fn guest_requests_use_the_controller_queue_and_policy() {
    let behavior = Behavior {
        quiesce: QuiesceStatus::Ready,
        fail_realize: false,
        fail_power: false,
    };
    let (mut controller, _log) = controller(vec![spec("slot0")], behavior, 2);
    assert_eq!(controller.slot_for_bdf((1, 0, 0)), Some("slot0"));
    assert_eq!(controller.slot_for_bdf((2, 0, 0)), None);
    let denied = controller.submit_guest("slot0", SlotAction::PowerOn);
    assert!(!denied.accepted);
    let plugged = controller.submit_guest("slot0", SlotAction::Plug { template: None });
    assert!(plugged.accepted);
    assert!(plugged.request_id >= (1u64 << 63));
    let completions = env_step(&mut controller);
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].request_id, Some(plugged.request_id));
    assert_eq!(completions[0].outcome, SlotOutcome::Completed);
    // Guest requests follow the same pending-slot denial policy.
    assert!(
        controller
            .submit_guest("slot0", SlotAction::PowerOn)
            .accepted
    );
    assert!(
        !controller
            .submit_guest("slot0", SlotAction::PowerOff)
            .accepted
    );
}

#[test]
fn guest_denials_are_observable_completions() {
    let behavior = Behavior {
        quiesce: QuiesceStatus::Ready,
        fail_realize: false,
        fail_power: false,
    };
    let (mut controller, _log) = controller(vec![spec("slot0")], behavior, 2);
    let denied = controller.submit_guest("slot0", SlotAction::PowerOn);
    assert!(!denied.accepted);
    let completion = controller
        .guest_denial_completion(&denied)
        .expect("denial completion");
    assert_eq!(completion.outcome, SlotOutcome::Error);
    assert_eq!(completion.event_kind(), "slot.error");
    assert!(completion.detail.contains("guest request denied"));
    assert!(completion.detail.contains("absent"));

    let rejected = controller
        .reject_guest_request(
            "slot0",
            SlotAction::Attention { asserted: true },
            "disabled",
        )
        .expect("policy rejection");
    assert_eq!(rejected.outcome, SlotOutcome::Error);
    assert!(rejected.detail.contains("disabled"));
    assert!(rejected.request_id.unwrap() >= (1u64 << 63));
}

#[test]
fn per_slot_quiesce_timeout_overrides_controller_default() {
    let behavior = Behavior {
        quiesce: QuiesceStatus::Pending,
        fail_realize: false,
        fail_power: false,
    };
    let mut slot = spec("slot0");
    slot.quiesce_timeout_steps = Some(1);
    let (mut controller, _log) = controller(vec![slot], behavior, 8);
    controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
    env_step(&mut controller);
    controller.submit(request(2, "slot0", SlotAction::Unplug { force: false }));
    let completions = env_step(&mut controller);
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].outcome, SlotOutcome::Error);
    assert!(completions[0].detail.contains("quiesce timeout after 1"));
}

#[test]
fn power_off_quiesces_before_cutting_power() {
    let behavior = Behavior {
        quiesce: QuiesceStatus::Ready,
        fail_realize: false,
        fail_power: false,
    };
    let (mut controller, log) = controller(vec![spec("slot0")], behavior, 2);
    controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
    env_step(&mut controller);
    controller.submit(request(2, "slot0", SlotAction::PowerOn));
    env_step(&mut controller);
    log.lock().unwrap().clear();
    controller.submit(request(3, "slot0", SlotAction::PowerOff));
    let completions = env_step(&mut controller);
    assert_eq!(completions[0].event_kind(), "slot.power.completed");
    assert_eq!(
        controller.slot_status("slot0").unwrap().power,
        SlotPowerState::Off
    );
    let events = log.lock().unwrap().clone();
    assert_eq!(events, vec!["quiesce", "power:off"]);
}

#[test]
fn power_off_quiesce_pending_retries_then_times_out_without_cutting_power() {
    let behavior = Behavior {
        quiesce: QuiesceStatus::Pending,
        fail_realize: false,
        fail_power: false,
    };
    let (mut controller, log) = controller(vec![spec("slot0")], behavior, 2);
    controller.submit(request(1, "slot0", SlotAction::Plug { template: None }));
    env_step(&mut controller);
    controller.submit(request(2, "slot0", SlotAction::PowerOn));
    env_step(&mut controller);
    log.lock().unwrap().clear();
    controller.submit(request(3, "slot0", SlotAction::PowerOff));
    assert!(env_step(&mut controller).is_empty());
    assert_eq!(
        controller.slot_status("slot0").unwrap().power,
        SlotPowerState::On
    );
    let completions = env_step(&mut controller);
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].outcome, SlotOutcome::Error);
    assert!(completions[0].detail.contains("quiesce timeout"));
    let status = controller.slot_status("slot0").unwrap();
    assert_eq!(status.power, SlotPowerState::On);
    assert_eq!(status.state, SlotLifecycle::Active);
    let events = log.lock().unwrap().clone();
    assert_eq!(events, vec!["quiesce", "quiesce"]);
    assert!(!events.iter().any(|event| event == "power:off"));
}
