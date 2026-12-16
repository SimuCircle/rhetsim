//! Composition and lifecycle tests: instantiate -> realize -> connect ->
//! reset -> run, across components from different classes.

use rhetsim_accel_gpgpu::Gpgpu;
use rhetsim_component::class::{BuiltMemory, ComponentCategory};
use rhetsim_component::{ComponentBuildCtx, ComponentCatalog, ComponentClass};
use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_core::unit::{Unit, UnitCaps};
use rhetsim_cpu_mock::MockCpu;
use rhetsim_intc_clint::Clint;
use rhetsim_intc_plic::Plic;
use rhetsim_io_uart::Uart;
use rhetsim_manifest::load_from_str;
use rhetsim_mem_dram::Dram;
use rhetsim_mem_gddr::Gddr;
use rhetsim_mem_sram::Sram;
use rhetsim_realizer::{Platform, Realizer};
use rhetsim_runtime::{Scheduler, SchedulerStats};
use std::sync::Arc;

fn memory_factory(ctx: &ComponentBuildCtx<'_>) -> OmniResult<BuiltMemory> {
    let size_mb = ctx
        .config
        .get("size_mb")
        .and_then(|value| value.as_u64())
        .unwrap_or(64) as usize;
    let size = ctx
        .config
        .get("size")
        .and_then(|value| value.as_u64())
        .unwrap_or((size_mb * 1024 * 1024) as u64) as usize;
    let base = ctx
        .config
        .get("base")
        .and_then(|value| value.as_u64())
        .unwrap_or(0);
    let target: Arc<dyn MemTarget> = match ctx.kind {
        "rhetsim-mem-dram" => Arc::new(Dram::with_base(ctx.id.as_str(), size, base)),
        "rhetsim-mem-sram" => Arc::new(Sram::with_base(ctx.id.as_str(), size, base)),
        "rhetsim-mem-gddr" => Arc::new(Gddr::with_base(ctx.id.as_str(), size, base)),
        other => {
            return Err(OmniError::InvalidConfig(format!(
                "'{other}' is not a memory kind"
            )));
        }
    };
    Ok(BuiltMemory { target, host: None })
}

fn unit_factory(ctx: &ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>> {
    match ctx.kind {
        "rhetsim-cpu-mock" => Ok(Box::new(MockCpu::new(ctx.id.as_str()))),
        "rhetsim-accel-gpgpu" => {
            let vram_size = ctx
                .config
                .get("vram_size")
                .and_then(|value| value.as_u64())
                .unwrap_or(64 * 1024) as usize;
            Ok(Box::new(Gpgpu::new(ctx.id.as_str(), vram_size)))
        }
        "rhetsim-io-uart" => Ok(Box::new(Uart::new(ctx.id.as_str()))),
        "rhetsim-intc-clint" => {
            let num_harts = ctx
                .config
                .get("num_harts")
                .and_then(|value| value.as_u64())
                .unwrap_or(1) as usize;
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x0200_0000);
            Ok(Box::new(Clint::new(ctx.id.as_str(), num_harts, base)))
        }
        "rhetsim-intc-plic" => {
            let num_sources = ctx
                .config
                .get("num_sources")
                .and_then(|value| value.as_u64())
                .unwrap_or(64) as usize;
            let num_contexts = ctx
                .config
                .get("num_contexts")
                .and_then(|value| value.as_u64())
                .unwrap_or(2) as usize;
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x0c00_0000);
            Ok(Box::new(Plic::new(
                ctx.id.as_str(),
                num_sources,
                num_contexts,
                base,
            )))
        }
        other => Err(OmniError::InvalidConfig(format!(
            "'{other}' is not a unit kind"
        ))),
    }
}

fn catalog() -> ComponentCatalog {
    let version = env!("CARGO_PKG_VERSION");
    let mut catalog = ComponentCatalog::new();

    for kind in ["rhetsim-mem-dram", "rhetsim-mem-sram", "rhetsim-mem-gddr"] {
        let class = ComponentClass::builder(kind, ComponentCategory::Misc)
            .version(version)
            .caps(UnitCaps::ADDRESSABLE)
            .fidelities(&[FidelityLevel::Functional])
            .memory_factory(memory_factory)
            .build()
            .expect("memory class");
        catalog.insert(class).expect("insert memory class");
    }
    for kind in ["rhetsim-cpu-mock", "rhetsim-accel-gpgpu"] {
        let class = ComponentClass::builder(kind, ComponentCategory::Misc)
            .version(version)
            .caps(UnitCaps::EXECUTABLE)
            .fidelities(&[FidelityLevel::Functional])
            .unit_factory(unit_factory)
            .build()
            .expect("executable class");
        catalog.insert(class).expect("insert executable class");
    }
    for kind in ["rhetsim-io-uart", "rhetsim-intc-clint", "rhetsim-intc-plic"] {
        let class = ComponentClass::builder(kind, ComponentCategory::Misc)
            .version(version)
            .caps(UnitCaps::ADDRESSABLE)
            .fidelities(&[FidelityLevel::Functional])
            .unit_factory(unit_factory)
            .build()
            .expect("device class");
        catalog.insert(class).expect("insert device class");
    }
    catalog
}

fn realize(toml: &str) -> Platform {
    let manifest = load_from_str(toml).expect("parse manifest");
    Realizer::with_catalog(Arc::new(catalog()))
        .realize(&manifest)
        .expect("realize")
}

fn reset(platform: &Platform) {
    for id in platform.unit_reg().all_ids() {
        let unit = platform.unit_reg().get(&id).expect("unit");
        unit.lock().expect("unit lock").reset().expect("reset");
    }
}

fn run(platform: &Platform, total_ns: u64) -> SchedulerStats {
    let mut scheduler = Scheduler::new(1_000_000);
    for unit in platform.unit_reg().executable_units() {
        scheduler.add_unit(unit);
    }
    scheduler.run_default(total_ns).expect("run")
}

fn snapshot(platform: &Platform) {
    let error = platform
        .snapshot()
        .expect_err("platform snapshot should be explicitly unsupported");
    assert!(
        matches!(error, OmniError::NotSupported(_)),
        "unexpected snapshot error: {error:?}"
    );
}

#[test]
fn cpu_mem_io_lifecycle() {
    let platform = realize(
        r#"
name = "compose-cpu-mem-io"

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-mock"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
size = 0x100000
base = 0x80000000

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["cpu0"]

[[buses.targets]]
unit = "dram0"
base = 0x80000000
size = 0x100000

[[buses.targets]]
unit = "uart0"
base = 0x10000000
size = 0x100
"#,
    );

    assert_eq!(platform.unit_reg().executable_units().len(), 1);
    let bus = platform.buses().mem_buses.get("sys-bus").expect("sys-bus");
    let lsr = bus
        .read(0x1000_0005, MemAccessSize::U8, 0)
        .expect("uart LSR");
    assert_eq!(lsr & 0x60, 0x60);

    reset(&platform);
    let stats = run(&platform, 5_000_000);
    assert_eq!(stats.units_count, 1);
    assert_eq!(stats.quanta_executed, 5);
    snapshot(&platform);
}

#[test]
fn cpu_mem_intc_lifecycle() {
    let platform = realize(
        r#"
name = "compose-cpu-mem-intc"

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-mock"

[[units]]
id = "sram0"
kind = "rhetsim-mem-sram"
[units.config]
size = 0x10000
base = 0

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[units]]
id = "plic0"
kind = "rhetsim-intc-plic"
[units.config]
num_sources = 64
num_contexts = 2
base = 0x0c000000

[[units]]
id = "clint0"
kind = "rhetsim-intc-clint"
[units.config]
num_harts = 1
base = 0x02000000

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["cpu0"]

[[buses.targets]]
unit = "sram0"
base = 0
size = 0x10000

[[buses.targets]]
unit = "uart0"
base = 0x10000000
size = 0x100

[[buses.targets]]
unit = "plic0"
base = 0x0c000000
size = 0x4000000

[[buses.targets]]
unit = "clint0"
base = 0x02000000
size = 0x10000

[[buses]]
kind = "irq"
id = "plic-irq"
[[buses.connections]]
from = "uart0"
to = "plic0"
port = "irq"
irq = 10
"#,
    );

    let line = platform
        .irq_router()
        .get_line(&rhetsim_core::unit::UnitId::new("uart0"), "irq")
        .expect("uart irq line");
    line.raise().expect("raise");

    let bus = platform.buses().mem_buses.get("sys-bus").expect("sys-bus");
    let pending = bus
        .read(0x0c00_1000, MemAccessSize::U32, 0)
        .expect("plic pending");
    assert_eq!(pending & (1 << 10), 1 << 10);

    reset(&platform);
    let stats = run(&platform, 5_000_000);
    assert_eq!(stats.units_count, 1);
    snapshot(&platform);
}

#[test]
fn accel_mem_lifecycle() {
    let platform = realize(
        r#"
name = "compose-accel-mem"

[[units]]
id = "gpgpu0"
kind = "rhetsim-accel-gpgpu"
[units.config]
vram_size = 0x10000

[[units]]
id = "gddr0"
kind = "rhetsim-mem-gddr"
[units.config]
size = 0x100000
base = 0

[[buses]]
kind = "mem"
id = "fb-bus"
initiators = ["gpgpu0"]

[[buses.targets]]
unit = "gddr0"
base = 0
size = 0x100000
"#,
    );

    assert_eq!(platform.unit_reg().executable_units().len(), 1);
    let bus = platform.buses().mem_buses.get("fb-bus").expect("fb-bus");
    assert!(bus.read(0, MemAccessSize::U32, 0).is_ok());

    reset(&platform);
    let stats = run(&platform, 5_000_000);
    assert_eq!(stats.units_count, 1);
    snapshot(&platform);
}
