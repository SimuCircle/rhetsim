//! Realizer integration: the K230 KPU/AI2D units are addressable through the
//! memory bus and their level IRQs are wired to PLIC sources 189/191.

use rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_core::error::OmniResult;
use rhetsim_core::irq::IrqSink;
use rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_k230_ai2d::{Ai2d, REG_CALC_ENABLE_WORD};
use rhetsim_kit::class::{BuiltMemory, ComponentCategory};
use rhetsim_kit::{ComponentBuildCtx, ComponentCatalog, ComponentClass};
use rhetsim_kpu_k230::{Kpu, REG_CTRL, REG_STATUS, STATUS_INTR};
use rhetsim_manifest::load_from_str;
use rhetsim_realizer::Realizer;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

struct SinkCore {
    raises: AtomicU32,
    lowers: AtomicU32,
}

impl IrqSink for SinkCore {
    fn raise(&self, _irq_num: u32) -> OmniResult<()> {
        self.raises.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn lower(&self, _irq_num: u32) -> OmniResult<()> {
        self.lowers.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn irq_count(&self) -> u32 {
        2
    }
}

struct MockSink {
    id: UnitId,
    core: Arc<SinkCore>,
}

impl Unit for MockSink {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "mock-irq-sink"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    MockSink {
        irq_sink: |this| {
            Some(this.core.clone())
        },
    }
}

fn dram_factory(ctx: &ComponentBuildCtx<'_>) -> OmniResult<BuiltMemory> {
    let size = ctx
        .config
        .get("size")
        .and_then(|value| value.as_u64())
        .unwrap_or(0x1_0000) as usize;
    let base = ctx
        .config
        .get("base")
        .and_then(|value| value.as_u64())
        .unwrap_or(0);
    let target: Arc<dyn MemTarget> = Arc::new(rhetsim_mem_dram::Dram::with_base(
        ctx.id.as_str(),
        size,
        base,
    ));
    Ok(BuiltMemory { target, host: None })
}

fn sram_factory(ctx: &ComponentBuildCtx<'_>) -> OmniResult<BuiltMemory> {
    let size = ctx
        .config
        .get("size")
        .and_then(|value| value.as_u64())
        .unwrap_or(0x1000) as usize;
    let base = ctx
        .config
        .get("base")
        .and_then(|value| value.as_u64())
        .unwrap_or(0);
    let target: Arc<dyn MemTarget> = Arc::new(rhetsim_mem_sram::Sram::with_base(
        ctx.id.as_str(),
        size,
        base,
    ));
    Ok(BuiltMemory { target, host: None })
}

fn kpu_factory(ctx: &ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>> {
    let base = ctx
        .config
        .get("base")
        .and_then(|value| value.as_u64())
        .unwrap_or(0x8040_0000);
    Ok(Box::new(Kpu::new(ctx.id.as_str(), base)))
}

fn ai2d_factory(ctx: &ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>> {
    let base = ctx
        .config
        .get("base")
        .and_then(|value| value.as_u64())
        .unwrap_or(0x8040_0C00);
    Ok(Box::new(Ai2d::new(ctx.id.as_str(), base)))
}

#[test]
fn realized_accelerators_are_addressable_and_wired() {
    let sink_core = Arc::new(SinkCore {
        raises: AtomicU32::new(0),
        lowers: AtomicU32::new(0),
    });
    let sink_factory = {
        let core = Arc::clone(&sink_core);
        move |ctx: &ComponentBuildCtx<'_>| -> OmniResult<Box<dyn Unit>> {
            Ok(Box::new(MockSink {
                id: UnitId::new(ctx.id.as_str()),
                core: Arc::clone(&core),
            }))
        }
    };

    let mut catalog = ComponentCatalog::new();
    let dram_class = ComponentClass::builder("rhetsim-mem-dram", ComponentCategory::Misc)
        .version("0.1.0")
        .explicit_caps(UnitCaps::ADDRESSABLE)
        .fidelities(&[FidelityLevel::Functional])
        .memory_factory(dram_factory)
        .build()
        .expect("dram class");
    catalog.insert(dram_class).expect("insert dram class");
    let sram_class = ComponentClass::builder("rhetsim-mem-sram", ComponentCategory::Misc)
        .version("0.1.0")
        .explicit_caps(UnitCaps::ADDRESSABLE)
        .fidelities(&[FidelityLevel::Functional])
        .memory_factory(sram_factory)
        .build()
        .expect("sram class");
    catalog.insert(sram_class).expect("insert sram class");
    let kpu_class = ComponentClass::builder("rhetsim-kpu-k230", ComponentCategory::Misc)
        .version("0.1.0")
        .explicit_caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
        .fidelities(&[FidelityLevel::Functional])
        .unit_factory(kpu_factory)
        .build()
        .expect("kpu class");
    catalog.insert(kpu_class).expect("insert kpu class");
    let ai2d_class = ComponentClass::builder("rhetsim-k230-ai2d", ComponentCategory::Misc)
        .version("0.1.0")
        .explicit_caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
        .fidelities(&[FidelityLevel::Functional])
        .unit_factory(ai2d_factory)
        .build()
        .expect("ai2d class");
    catalog.insert(ai2d_class).expect("insert ai2d class");
    let sink_class = ComponentClass::builder("mock-irq-sink", ComponentCategory::Misc)
        .version("0.1.0")
        .explicit_caps(UnitCaps::IRQ_SINK)
        .fidelities(&[FidelityLevel::Functional])
        .unit_factory(sink_factory)
        .build()
        .expect("sink class");
    catalog.insert(sink_class).expect("insert sink class");

    let manifest = load_from_str(
        r#"
name = "k3-accel-platform"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
size = 65536
base = 0

[[units]]
id = "sram0"
kind = "rhetsim-mem-sram"
[units.config]
size = 4096
base = 0x80000000

[[units]]
id = "kpu0"
kind = "rhetsim-kpu-k230"
[units.config]
base = 0x80400000

[[units]]
id = "ai2d0"
kind = "rhetsim-k230-ai2d"
[units.config]
base = 0x80400C00

[[units]]
id = "sink0"
kind = "mock-irq-sink"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["kpu0", "ai2d0"]

[[buses.targets]]
unit = "dram0"
base = 0

[[buses.targets]]
unit = "sram0"
base = 0x80000000

[[buses.targets]]
unit = "kpu0"
base = 0x80400000

[[buses.targets]]
unit = "ai2d0"
base = 0x80400C00

[[buses]]
kind = "irq"
id = "plic-irq"

[[buses.connections]]
from = "kpu0"
to = "sink0"
port = "irq"
irq = 189

[[buses.connections]]
from = "ai2d0"
to = "sink0"
port = "irq"
irq = 191
"#,
    )
    .expect("parse manifest");

    let platform = Realizer::with_catalog(Arc::new(catalog))
        .realize(&manifest)
        .expect("realize");
    let bus = platform.buses().mem_buses.get("sys-bus").expect("sys-bus");

    // KPU completion raises source 189.
    let kpu_base = 0x8040_0000;
    bus.write(
        kpu_base + 0x100,
        MemAccessSize::U32,
        0,
        0,
        SecurityWorld::Root,
    )
    .expect("start pc");
    bus.write(
        kpu_base + 0x104,
        MemAccessSize::U32,
        4,
        0,
        SecurityWorld::Root,
    )
    .expect("end pc");
    bus.write(
        kpu_base + REG_CTRL,
        MemAccessSize::U64,
        0x0000_0009_0000_0009,
        0,
        SecurityWorld::Root,
    )
    .expect("enable");
    assert_eq!(sink_core.raises.load(Ordering::SeqCst), 1);
    let status = bus
        .read(
            kpu_base + REG_STATUS,
            MemAccessSize::U64,
            0,
            SecurityWorld::Root,
        )
        .expect("status");
    assert_ne!(status & STATUS_INTR, 0);

    // AI2D trigger raises source 191.
    let ai2d_base = 0x8040_0C00;
    bus.write(
        ai2d_base + REG_CALC_ENABLE_WORD,
        MemAccessSize::U32,
        0x8000_0000,
        0,
        SecurityWorld::Root,
    )
    .expect("ai2d trigger");
    assert_eq!(sink_core.raises.load(Ordering::SeqCst), 2);

    // The SRAM target is mapped and byte-addressable through the same bus.
    let sram = bus
        .read(0x8000_0000, MemAccessSize::U8, 0, SecurityWorld::Root)
        .expect("sram read");
    assert_eq!(sram, 0);
}
