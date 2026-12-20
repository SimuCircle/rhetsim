use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::unit::QuiesceStatus;
use rhetsim_kit::unit::RealizeCtx;
use rhetsim_kit::unit::Unit;
use rhetsim_kit::unit::UnitId;
use rhetsim_kit::ComponentBuildCtx;
use rhetsim_misc_hotplug_endpoint::*;
use serde_json::json;

fn unit(config: serde_json::Value) -> Box<dyn Unit> {
    let class = hotplug_endpoint_class().expect("class");
    assert!(class.validate_config_value(&config).is_ok());
    let id = UnitId::new("slot0");
    let domain = rhetsim_kit::registry::DomainPath::root();
    let ctx = ComponentBuildCtx {
        id: &id,
        domain: &domain,
        kind: KIND,
        config: &config,
        backend: Default::default(),
        timing: Default::default(),
        fidelity: FidelityLevel::Functional,
        manifest_dir: std::path::Path::new("."),
        boot: None,
        mem_bus: None,
        world: Default::default(),
        function_reset: None,
        clock: None,
        timeline: None,
        trace_sink: None,
        services: Default::default(),
    };
    let rhetsim_kit::ComponentFactory::Unit(factory) = class.factory_for(FidelityLevel::Functional)
    else {
        panic!("unit factory");
    };
    factory(&ctx).expect("build unit")
}

#[test]
fn quiesce_mode_is_configurable() {
    let mut ready = unit(json!({}));
    let mut irq = rhetsim_kit::bus::irq_bus::IrqRouter::new();
    let registry = rhetsim_kit::rhetsim_core::registry::UnitRegistry::new();
    let mut ctx = RealizeCtx {
        mem_space: None,
        mem_bus: None,
        hart_id: None,
        dma_ports: None,
        translation_domains: None,
        irq_domains: None,
        irq_router: &mut irq,
        registry: &registry,
        shared_providers: &[],
        shared_timers: &[],
        world: Default::default(),
    };
    ready.realize(&mut ctx).expect("realize");
    assert_eq!(ready.quiesce(), QuiesceStatus::Ready);
    let mut pending = unit(json!({"quiesce": "pending"}));
    assert_eq!(pending.quiesce(), QuiesceStatus::Pending);
    let mut busy = unit(json!({"quiesce": "busy"}));
    assert_eq!(busy.quiesce(), QuiesceStatus::Busy);
}
