use rhetsim_io_uart::*;
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::ComponentCategory;
use rhetsim_kit::class::ComponentFactory;
use rhetsim_kit::host::ConsoleIo;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::unit::Unit;
use rhetsim_kit::unit::UnitCaps;
use rhetsim_kit::unit::UnitId;
use rhetsim_kit::{ComponentBuildCtx, DomainPath};
use std::sync::Arc;

#[test]
fn register_indices_match_the_table() {
    assert_eq!(uart_regs::REGS[IER_INDEX].name, "IER");
    assert_eq!(uart_regs::REGS[LCR_INDEX].name, "LCR");
    assert_eq!(uart_regs::REGS[MCR_INDEX].name, "MCR");
    assert_eq!(uart_regs::REGS[SCR_INDEX].name, "SCR");
    assert_eq!(uart_regs::REGS[DLL_INDEX].name, "DLL");
    assert_eq!(uart_regs::REGS[DLM_INDEX].name, "DLM");
}

#[test]
fn uart_class_metadata_and_typed_config() {
    let class = uart_class().expect("UART class");
    assert_eq!(class.kind, "rhetsim-io-uart");
    assert_eq!(class.category, ComponentCategory::Io);
    assert!(class.caps.contains(UnitCaps::ADDRESSABLE));
    assert_eq!(class.default_fidelity(), FidelityLevel::Functional);

    assert!((class.validate_config)(&serde_json::json!({"reg_shift": 2})).is_ok());
    assert!((class.validate_config)(&serde_json::json!({"reg_shift": 8})).is_err());
    assert!((class.validate_config)(&serde_json::json!({"unknown": 1})).is_err());
}

#[test]
fn class_factory_builds_independent_consoles() {
    let class = uart_class().expect("UART class");
    let ComponentFactory::Unit(factory) = &class.factory else {
        panic!("UART class is not a unit factory");
    };
    let domain = DomainPath::root();
    let config = serde_json::json!({ "reg_shift": 0 });
    let build = |id: &str| -> (Box<dyn Unit>, Arc<dyn ConsoleIo>) {
        let unit_id = UnitId::new(id);
        let ctx = ComponentBuildCtx {
            id: &unit_id,
            domain: &domain,
            kind: "rhetsim-io-uart",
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
        let unit = factory(&ctx).expect("UART unit");
        let console = unit
            .capability_owned::<rhetsim_kit::unit::ConsoleIoCapability>()
            .expect("UART console");
        (unit, console)
    };

    let (first_unit, first) = build("uart0");
    let (second_unit, second) = build("uart1");
    first_unit
        .capability::<rhetsim_kit::unit::MemTargetCapability>()
        .expect("addressable")
        .write(0, MemAccessSize::U8, b'A' as u64)
        .unwrap();
    second_unit
        .capability::<rhetsim_kit::unit::MemTargetCapability>()
        .expect("addressable")
        .write(0, MemAccessSize::U8, b'B' as u64)
        .unwrap();
    assert_eq!(first.take_output(), b"A");
    assert_eq!(second.take_output(), b"B");

    first.push_input(b"x");
    assert!(first.has_input());
    assert!(!second.has_input());
}
