//! Generic Realizer assembly tests: descriptors, buses, units and realize().

use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::error::RhetResult;
use rhetsim_core::irq::{IrqKind, IrqLine, IrqSink, IrqSourceDesc};
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_cpu_mock::MockCpu;
use rhetsim_kit::class::{BuiltMemory, ComponentCategory};
use rhetsim_kit::{ComponentBuildCtx, ComponentCatalog, ComponentClass};
use rhetsim_kit::{ConfidenceLevel, ModelDesc, ModelEvidence};
use rhetsim_manifest::{load_from_str, FidelityRequest};
use rhetsim_realizer::Realizer;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

fn dram_factory(ctx: &ComponentBuildCtx<'_>) -> RhetResult<BuiltMemory> {
    let size = ctx
        .config
        .get("size")
        .and_then(|value| value.as_u64())
        .unwrap_or(4096) as usize;
    let base = ctx
        .config
        .get("base")
        .and_then(|value| value.as_u64())
        .unwrap_or(0);
    let target: Arc<dyn rhetsim_core::mem::MemTarget> = Arc::new(
        rhetsim_mem_dram::Dram::with_base(ctx.id.as_str(), size, base),
    );
    Ok(BuiltMemory { target, host: None })
}

fn mock_factory(ctx: &ComponentBuildCtx<'_>) -> RhetResult<Box<dyn Unit>> {
    Ok(Box::new(MockCpu::new(ctx.id.as_str())))
}

fn insert_unit(
    catalog: &mut ComponentCatalog,
    kind: &str,
    caps: UnitCaps,
    fidelities: &[FidelityLevel],
    factory: impl Fn(&ComponentBuildCtx<'_>) -> RhetResult<Box<dyn Unit>> + Send + Sync + 'static,
) {
    // The A1 gate rejects classes without model evidence, so every probe
    // fidelity gets a named model; non-functional levels carry analytical
    // evidence just like a production class would.
    let models: Vec<ModelDesc> = fidelities
        .iter()
        .map(|level| {
            let model = ModelDesc::new(level.name(), *level);
            if *level == FidelityLevel::Functional {
                model
            } else {
                model.evidence(
                    ModelEvidence::analytical("unit-test realization probe")
                        .reference("tests/manifest/realize.rs")
                        .confidence(ConfidenceLevel::Low, None),
                )
            }
        })
        .collect();
    let class = ComponentClass::builder(kind, ComponentCategory::Misc)
        .version("0.1.0")
        .explicit_caps(caps)
        .fidelities(fidelities)
        .models(&models)
        .unit_factory(factory)
        .build()
        .expect("unit class");
    catalog.insert(class).expect("insert unit class");
}

fn insert_memory(
    catalog: &mut ComponentCatalog,
    kind: &str,
    factory: impl Fn(&ComponentBuildCtx<'_>) -> RhetResult<BuiltMemory> + Send + Sync + 'static,
) {
    let class = ComponentClass::builder(kind, ComponentCategory::Misc)
        .version("0.1.0")
        .explicit_caps(UnitCaps::ADDRESSABLE)
        .fidelities(&[FidelityLevel::Functional])
        .memory_factory(factory)
        .build()
        .expect("memory class");
    catalog.insert(class).expect("insert memory class");
}

fn catalog() -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    insert_memory(&mut catalog, "mem", dram_factory);
    insert_unit(
        &mut catalog,
        "cpu",
        UnitCaps::EXECUTABLE,
        &[FidelityLevel::Functional],
        mock_factory,
    );
    catalog
}

#[test]
fn catalog_classes_are_listed() {
    let catalog = catalog();
    assert_eq!(catalog.known_kinds(), vec!["cpu", "mem"]);
    let cpu = catalog.get("cpu").expect("cpu class");
    assert_eq!(cpu.version, "0.1.0");
    assert_eq!(cpu.default_fidelity(), FidelityLevel::Functional);
    assert!(catalog.get("missing").is_none());
}

#[test]
fn realize_builds_uart_from_catalog() {
    let manifest = load_from_str(
        r#"
name = "catalog"
[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
[units.config]
reg_shift = 2
"#,
    )
    .expect("catalog manifest");

    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_io_uart::uart_class().expect("UART class"))
        .expect("catalog insert");
    let realizer = Realizer::with_catalog(Arc::new(catalog));
    let platform = realizer.realize(&manifest).expect("realize");

    let unit = platform
        .unit_reg()
        .get(&UnitId::new("uart0"))
        .expect("UART unit");
    let guard = unit.lock().expect("UART lock");
    assert_eq!(guard.kind(), "rhetsim-io-uart");
}

#[test]
fn realize_builds_mem_bus_and_units() {
    let manifest = load_from_str(
        r#"
name = "realize-test"

[[units]]
id = "dram0"
kind = "mem"
[units.config]
size = 4096
base = 0x80000000

[[units]]
id = "cpu0"
kind = "cpu"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["cpu0"]

[[buses.targets]]
unit = "dram0"
base = 0x80000000
"#,
    )
    .expect("parse manifest");

    let platform = Realizer::with_catalog(Arc::new(catalog()))
        .realize(&manifest)
        .expect("realize");

    let bus = platform.buses().mem_buses.get("sys-bus").expect("sys-bus");
    assert_eq!(
        bus.read(0x8000_0000, MemAccessSize::U32, 0, SecurityWorld::Root)
            .expect("read"),
        0
    );
    assert_eq!(platform.unit_reg().executable_units().len(), 1);
    assert!(platform.warnings.is_empty(), "{:?}", platform.warnings);
}

struct Probe {
    id: UnitId,
    realized: Arc<AtomicBool>,
}

impl Unit for Probe {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "probe"
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx) -> RhetResult<()> {
        self.realized.store(true, Ordering::SeqCst);
        Ok(())
    }
}

rhetsim_kit::unit::unit_capabilities! {
    Probe {
    }
}

#[test]
fn realize_calls_unit_realize() {
    let realized = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&realized);
    let mut catalog = ComponentCatalog::new();
    insert_unit(
        &mut catalog,
        "probe",
        UnitCaps::EXECUTABLE,
        &[FidelityLevel::Functional],
        move |ctx| {
            Ok(Box::new(Probe {
                id: UnitId::new(ctx.id.as_str()),
                realized: Arc::clone(&flag),
            }) as Box<dyn Unit>)
        },
    );

    let manifest = load_from_str(
        r#"
name = "realize-probe"
[[units]]
id = "probe0"
kind = "probe"
"#,
    )
    .expect("parse manifest");

    Realizer::with_catalog(Arc::new(catalog))
        .realize(&manifest)
        .expect("realize");
    assert!(realized.load(Ordering::SeqCst));
}

#[test]
fn realize_rejects_unknown_unit_kinds() {
    let manifest = load_from_str(
        r#"
name = "realize-unknown"
[[units]]
id = "mystery0"
kind = "missing-kind"
"#,
    )
    .expect("parse manifest");

    let error = match Realizer::with_catalog(Arc::new(catalog())).realize(&manifest) {
        Ok(_) => panic!("unknown unit kind must fail"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("unknown unit kind 'missing-kind'") && error.contains("mystery0"),
        "{error}"
    );
}

#[test]
fn realize_builds_sync_bus() {
    let manifest = load_from_str(
        r#"
name = "realize-sync"
[[units]]
id = "cpu0"
kind = "cpu"

[[buses]]
kind = "sync"
id = "sync0"
participants = ["cpu0"]
time_quantum_ns = 1000
"#,
    )
    .expect("parse manifest");

    let platform = Realizer::with_catalog(Arc::new(catalog()))
        .realize(&manifest)
        .expect("realize");
    let bus = platform.buses().sync_buses.get("sync0").expect("sync0");
    assert_eq!(bus.participants.len(), 1);
    assert_eq!(bus.time_quantum_ns, 1000);
}

#[derive(Default)]
struct SinkState {
    raised: AtomicBool,
    irq: AtomicU32,
}

struct SinkHandle(Arc<SinkState>);

impl IrqSink for SinkHandle {
    fn raise(&self, irq_num: u32) -> RhetResult<()> {
        self.0.irq.store(irq_num, Ordering::SeqCst);
        self.0.raised.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn lower(&self, _irq_num: u32) -> RhetResult<()> {
        self.0.raised.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn irq_count(&self) -> u32 {
        64
    }
}

struct SinkUnit {
    id: UnitId,
    state: Arc<SinkState>,
}

impl Unit for SinkUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "probe-sink"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    SinkUnit {
        irq_sink: |this| {
            Some(Arc::new(SinkHandle(Arc::clone(&this.state))))
        },
    }
}

struct SourceUnit {
    id: UnitId,
    line: Arc<Mutex<Option<IrqLine>>>,
}

impl Unit for SourceUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "probe-src"
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        if let Ok(line) = ctx.irq_router.get_line(self.id(), "irq") {
            *self.line.lock().expect("source line") = Some(line);
        }
        Ok(())
    }
}

rhetsim_kit::unit::unit_capabilities! {
    SourceUnit {
        irq_source_descs: |_this| Some({
            static DESCS: OnceLock<Vec<IrqSourceDesc>> = OnceLock::new();
            DESCS.get_or_init(|| {
                vec![IrqSourceDesc {
                    name: "irq".to_string(),
                    kind: IrqKind::LevelSensitive,
                }]
            })
        }),
    }
}

#[test]
fn realize_wires_irq_lines() {
    let sink_state = Arc::new(SinkState::default());
    let source_line: Arc<Mutex<Option<IrqLine>>> = Arc::new(Mutex::new(None));

    let mut catalog = ComponentCatalog::new();
    let state = Arc::clone(&sink_state);
    insert_unit(
        &mut catalog,
        "probe-sink",
        UnitCaps::IRQ_SINK,
        &[FidelityLevel::Functional],
        move |ctx| {
            Ok(Box::new(SinkUnit {
                id: UnitId::new(ctx.id.as_str()),
                state: Arc::clone(&state),
            }) as Box<dyn Unit>)
        },
    );
    let line_slot = Arc::clone(&source_line);
    insert_unit(
        &mut catalog,
        "probe-src",
        UnitCaps::IRQ_SOURCE,
        &[FidelityLevel::Functional],
        move |ctx| {
            Ok(Box::new(SourceUnit {
                id: UnitId::new(ctx.id.as_str()),
                line: Arc::clone(&line_slot),
            }) as Box<dyn Unit>)
        },
    );

    let manifest = load_from_str(
        r#"
name = "irq-wiring"

[[units]]
id = "src0"
kind = "probe-src"

[[units]]
id = "sink0"
kind = "probe-sink"

[[buses]]
kind = "irq"
id = "irq0"

[[buses.connections]]
from = "src0"
to = "sink0"
port = "irq"
irq = 7
"#,
    )
    .expect("parse manifest");

    let catalog = Arc::new(catalog);
    let platform = Realizer::with_catalog(Arc::clone(&catalog))
        .realize(&manifest)
        .expect("realize");

    assert!(platform.buses().irq_buses.contains_key("irq0"));
    assert!(platform.warnings.is_empty(), "{:?}", platform.warnings);

    // The source fetched its line during realize, and raising it reaches the sink.
    let line = source_line
        .lock()
        .expect("source line")
        .clone()
        .expect("source realize fetched the line");
    line.raise().expect("raise");
    assert!(sink_state.raised.load(Ordering::SeqCst));
    assert_eq!(sink_state.irq.load(Ordering::SeqCst), 7);

    // The router exposes the same line for direct callers.
    let router_line = platform
        .irq_router()
        .get_line(&UnitId::new("src0"), "irq")
        .expect("router line");
    router_line.raise().expect("raise via router");
}

#[test]
fn realize_rejects_missing_irq_sink() {
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_io_uart::uart_class().expect("UART class"))
        .expect("catalog insert");
    let manifest = load_from_str(
        r#"
name = "irq-missing-sink"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[units]]
id = "uart1"
kind = "rhetsim-io-uart"

[[buses]]
kind = "irq"
id = "irq0"

[[buses.connections]]
from = "uart0"
to = "uart1"
port = "irq"
irq = 10
"#,
    )
    .expect("parse manifest");
    let error = match Realizer::with_catalog(Arc::new(catalog)).realize(&manifest) {
        Ok(_) => panic!("missing IrqSink must fail"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("sink 'uart1' does not expose an IrqSink"),
        "{error}"
    );
}

#[test]
fn realize_rejects_irq_source_without_port() {
    let sink_state = Arc::new(SinkState::default());
    let mut catalog = ComponentCatalog::new();
    let state = Arc::clone(&sink_state);
    insert_unit(
        &mut catalog,
        "probe-sink",
        UnitCaps::IRQ_SINK,
        &[FidelityLevel::Functional],
        move |ctx| {
            Ok(Box::new(SinkUnit {
                id: UnitId::new(ctx.id.as_str()),
                state: Arc::clone(&state),
            }) as Box<dyn Unit>)
        },
    );
    insert_unit(
        &mut catalog,
        "probe-plain",
        UnitCaps::ADDRESSABLE,
        &[FidelityLevel::Functional],
        |ctx| {
            Ok(Box::new(Probe {
                id: UnitId::new(ctx.id.as_str()),
                realized: Arc::new(AtomicBool::new(false)),
            }) as Box<dyn Unit>)
        },
    );
    let manifest = load_from_str(
        r#"
name = "irq-missing-source-port"

[[units]]
id = "src0"
kind = "probe-plain"

[[units]]
id = "sink0"
kind = "probe-sink"

[[buses]]
kind = "irq"
id = "irq0"

[[buses.connections]]
from = "src0"
to = "sink0"
irq = 7
"#,
    )
    .expect("parse manifest");
    let error = match Realizer::with_catalog(Arc::new(catalog)).realize(&manifest) {
        Ok(_) => panic!("missing irq source port must fail"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("source 'src0' has no irq source port"),
        "{error}"
    );
}

#[test]
fn realize_rejects_mem_bus_map_failure() {
    let manifest = load_from_str(
        r#"
name = "mem-map-failure"

[[units]]
id = "cpu0"
kind = "cpu"

[[units]]
id = "dram0"
kind = "mem"
[units.config]
size = 4096
base = 0x80000000

[[units]]
id = "dram1"
kind = "mem"
[units.config]
size = 4096
base = 0x80001000

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["cpu0"]

[[buses.targets]]
unit = "dram0"
base = 0x80000000
size = 1

[[buses.targets]]
unit = "dram1"
base = 0x80000001
size = 1
"#,
    )
    .expect("parse manifest");
    let error = match Realizer::with_catalog(Arc::new(catalog())).realize(&manifest) {
        Ok(_) => panic!("overlapping bus mapping must fail"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("mem bus 'sys-bus': map 'dram1' at 0x80000001"),
        "{error}"
    );
}

#[test]
fn realize_rejects_unregistered_mem_target() {
    let manifest = load_from_str(
        r#"
name = "mem-target-missing"

[[units]]
id = "cpu0"
kind = "cpu"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["cpu0"]

[[buses.targets]]
unit = "cpu0"
base = 0x1000
size = 4096
"#,
    )
    .expect("parse manifest");
    let error = match Realizer::with_catalog(Arc::new(catalog())).realize(&manifest) {
        Ok(_) => panic!("non-addressable target must fail"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("target 'cpu0' is not a registered memory or addressable unit"),
        "{error}"
    );
}

#[test]
fn realize_reference_machine_wires_uart_to_plic() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../platforms/cpu/embedded/riscv-virt/machine.toml");
    let mut manifest = rhetsim_manifest::load_from_file(&path).expect("load machine");
    // The partial-catalog realization focused on bus wiring; without a
    // firmware asset the full CPU class would reject the boot description
    // before IRQ wiring runs.
    manifest.boot = Default::default();
    let machine_dir = path.parent().expect("machine directory");
    let catalog = rhetsim_cli::catalog().expect("component catalog");
    let platform = Realizer::with_catalog(Arc::new(catalog))
        .realize_with_dir(&manifest, machine_dir)
        .expect("realize");

    let bus = platform.buses().mem_buses.get("sys-bus").expect("sys-bus");

    // Addressable units are mapped into the bus through UnitMemHandle.
    let lsr = bus
        .read(0x1000_0005, MemAccessSize::U8, 0, SecurityWorld::Root)
        .expect("uart0 LSR");
    assert_eq!(lsr & 0x60, 0x60, "uart0 THRE/TEMT");

    let line = platform
        .irq_router()
        .get_line(&UnitId::new("uart0"), "irq")
        .expect("uart0 irq line");
    line.raise().expect("raise through the PLIC sink");

    // The PLIC pending word is visible through the same bus.
    let pending = bus
        .read(0x0c00_1000, MemAccessSize::U32, 0, SecurityWorld::Root)
        .expect("plic pending");
    assert_eq!(pending & (1 << 10), 1 << 10);
}

#[test]
fn realize_selects_and_rejects_fidelity() {
    let mut catalog = ComponentCatalog::new();
    insert_unit(
        &mut catalog,
        "probe",
        UnitCaps::EXECUTABLE,
        &[FidelityLevel::Functional, FidelityLevel::Loose],
        mock_factory,
    );

    let manifest = load_from_str(
        r#"
name = "fidelity-selected"
[[units]]
id = "cpu0"
kind = "probe"
fidelity = "loose"
"#,
    )
    .expect("parse manifest");
    assert_eq!(manifest.units[0].fidelity, Some(FidelityRequest::Loose));

    let catalog = Arc::new(catalog);
    let platform = Realizer::with_catalog(Arc::clone(&catalog))
        .realize(&manifest)
        .expect("realize");
    assert_eq!(platform.fidelity.get("cpu0"), Some(&FidelityLevel::Loose));
    assert_eq!(
        platform.requested_fidelity.get("cpu0"),
        Some(&Some(FidelityRequest::Loose))
    );

    let manifest = load_from_str(
        r#"
name = "fidelity-rejected"
[[units]]
id = "cpu0"
kind = "probe"
fidelity = "cycle_accurate"
"#,
    )
    .expect("parse manifest");
    let error = match Realizer::with_catalog(Arc::clone(&catalog)).realize(&manifest) {
        Ok(_) => panic!("unsupported fidelity should fail"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("supports: functional, loose"), "{error}");
}

#[test]
fn realize_resolves_fidelity_presets() {
    let mut catalog = ComponentCatalog::new();
    insert_unit(
        &mut catalog,
        "probe",
        UnitCaps::EXECUTABLE,
        &[
            FidelityLevel::Functional,
            FidelityLevel::Loose,
            FidelityLevel::Approximate,
        ],
        mock_factory,
    );
    let catalog = Arc::new(catalog);

    for (request, expected) in [
        (FidelityRequest::Fast, FidelityLevel::Functional),
        (FidelityRequest::Balanced, FidelityLevel::Loose),
        (FidelityRequest::Accurate, FidelityLevel::Approximate),
    ] {
        let manifest = load_from_str(&format!(
            "name = \"preset\"\n[[units]]\nid = \"cpu0\"\nkind = \"probe\"\nfidelity = \"{}\"\n",
            request.name()
        ))
        .expect("parse preset manifest");
        let platform = Realizer::with_catalog(Arc::clone(&catalog))
            .realize(&manifest)
            .expect("realize preset");
        assert_eq!(platform.fidelity.get("cpu0"), Some(&expected));
        assert_eq!(
            platform.requested_fidelity.get("cpu0"),
            Some(&Some(request))
        );
    }
}

#[test]
fn realize_passes_selected_fidelity_to_factories() {
    let seen = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&seen);
    let mut catalog = ComponentCatalog::new();
    insert_unit(
        &mut catalog,
        "probe",
        UnitCaps::EXECUTABLE,
        &[FidelityLevel::Functional, FidelityLevel::Loose],
        move |ctx| {
            *slot.lock().expect("fidelity slot") = Some(ctx.fidelity);
            Ok(Box::new(MockCpu::new(ctx.id.as_str())) as Box<dyn Unit>)
        },
    );

    let manifest = load_from_str(
        r#"
name = "fidelity-ctx"
[[units]]
id = "cpu0"
kind = "probe"
fidelity = "balanced"
"#,
    )
    .expect("parse manifest");
    Realizer::with_catalog(Arc::new(catalog))
        .realize(&manifest)
        .expect("realize");

    assert_eq!(
        *seen.lock().expect("fidelity slot"),
        Some(FidelityLevel::Loose)
    );
}

#[test]
fn author_realize_matches_expanded_realize_for_single_root() {
    let manifest = load_from_str(
        r#"
name = "equivalent"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[buses]]
kind = "irq"
id = "irq0"
connections = []
"#,
    )
    .expect("manifest");
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_io_uart::uart_class().expect("UART class"))
        .expect("catalog insert");
    let realizer = Realizer::with_catalog(Arc::new(catalog));

    let from_author = realizer.realize(&manifest).expect("author realize");
    let expanded = rhetsim_manifest::Expander::new()
        .expand(&manifest)
        .expect("expand");
    let from_expanded = realizer
        .realize_expanded(&expanded, std::path::Path::new(""))
        .expect("expanded realize");

    let ids = |platform: &rhetsim_realizer::Platform| {
        platform
            .all_units()
            .into_iter()
            .map(|unit| unit.lock().expect("unit lock").id().clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&from_author), ids(&from_expanded));
    assert_eq!(from_author.domains.len(), 1);
    assert_eq!(from_expanded.domains.len(), 1);
    assert_eq!(from_author.root().components.len(), 1);
    assert_eq!(
        from_author.root().components[0].id,
        from_expanded.root().components[0].id
    );
    assert_eq!(from_author.fidelity, from_expanded.fidelity);
    assert_eq!(
        from_author
            .root()
            .buses
            .irq_buses
            .keys()
            .collect::<Vec<_>>(),
        from_expanded
            .root()
            .buses
            .irq_buses
            .keys()
            .collect::<Vec<_>>()
    );
}

#[test]
fn mem_target_visible_to_is_mapped_to_unit_initiator_ids() {
    let manifest = load_from_str(
        r#"
name = "visible-to-test"

[[units]]
id = "dram0"
kind = "mem"
[units.config]
size = 4096
base = 0x80000000

[[units]]
id = "dram1"
kind = "mem"
[units.config]
size = 4096
base = 0x80001000

[[units]]
id = "cpu0"
kind = "cpu"

[[units]]
id = "dev0"
kind = "mem"
[units.config]
size = 4096
base = 0x80002000

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["cpu0"]

[[buses.targets]]
unit = "dram0"
base = 0x80000000
visible_to = ["cpu0"]

[[buses.targets]]
unit = "dram1"
base = 0x80001000
visible_to = ["dev0"]
"#,
    )
    .expect("parse manifest");
    let platform = Realizer::with_catalog(Arc::new(catalog()))
        .realize(&manifest)
        .expect("realize");
    let bus = platform.buses().mem_buses.get("sys-bus").expect("sys-bus");
    assert!(bus
        .read(0x8000_0000, MemAccessSize::U32, 0, SecurityWorld::Root)
        .is_ok());
    assert!(bus
        .read(0x8000_0000, MemAccessSize::U32, 1, SecurityWorld::Root)
        .is_err());

    // Non-executable units receive a disjoint high initiator id.
    let mappings = bus.dump_mappings(None);
    let dev_mapping = mappings
        .iter()
        .find(|mapping| mapping.base == 0x8000_1000)
        .expect("dev0 target mapping");
    let dev_id = dev_mapping
        .visible_to
        .as_ref()
        .and_then(|ids| ids.first().copied())
        .expect("visible_to recorded");
    assert!(dev_id >= 0x8000_0000, "device id {dev_id:#x}");
    assert!(bus
        .read(0x8000_1000, MemAccessSize::U32, dev_id, SecurityWorld::Root)
        .is_ok());
    assert!(bus
        .read(0x8000_1000, MemAccessSize::U32, 1, SecurityWorld::Root)
        .is_err());
}
