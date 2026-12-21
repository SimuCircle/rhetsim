//! GICv3 integration test on a minimal realized platform.
//!
//! Builds a platform through the normal `Realizer` catalog path with a DRAM,
//! a GICv3 and an IRQ source, then exercises the GIC distributor and
//! redistributor through the platform memory bus and the IRQ router.

use rhetsim_core::irq::{IrqKind, IrqSourceDesc};
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_kit::{ComponentCatalog, ComponentCategory, ComponentClass, ComponentRole};
use rhetsim_manifest::load_from_str;
use rhetsim_realizer::Realizer;
use std::sync::{Arc, OnceLock};

const GIC_BASE: u64 = 0x0800_0000;
const SPI: u32 = 32;

struct TestIrqSource {
    id: UnitId,
}

impl Unit for TestIrqSource {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-irq-source"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    TestIrqSource {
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

fn source_class() -> ComponentClass {
    ComponentClass::builder("test-irq-source", ComponentCategory::InterruptController)
        .version("0.1.0")
        .explicit_caps(UnitCaps::IRQ_SOURCE)
        .roles(&[ComponentRole::IrqSource])
        .unit_factory(|ctx| Ok(Box::new(TestIrqSource { id: ctx.id.clone() })))
        .build()
        .expect("source class")
}

#[test]
fn test_gicv3_realize_minimal_platform() {
    let manifest = load_from_str(
        r#"
name = "gicv3-minimal-platform"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
size = 65536
base = 0x40000000

[[units]]
id = "gic0"
kind = "rhetsim-intc-gicv3"
[units.config]
num_cpus = 2
num_irqs = 64
base = 0x08000000

[[units]]
id = "src0"
kind = "test-irq-source"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = []

[[buses.targets]]
unit = "dram0"
base = 0x40000000

[[buses.targets]]
unit = "gic0"
base = 0x08000000

[[buses]]
kind = "irq"
id = "irq0"

[[buses.connections]]
from = "src0"
to = "gic0"
port = "irq"
irq = 32
"#,
    )
    .expect("parse manifest");

    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("DRAM class"))
        .expect("insert DRAM class");
    catalog
        .insert(rhetsim_intc_gicv3::gicv3_class().expect("GICv3 class"))
        .expect("insert GICv3 class");
    catalog.insert(source_class()).expect("insert source class");

    let platform = Realizer::with_catalog(Arc::new(catalog))
        .realize(&manifest)
        .expect("realize platform");
    assert!(platform.warnings.is_empty(), "{:?}", platform.warnings);

    let bus = platform.buses().mem_buses.get("sys-bus").expect("sys-bus");

    // GICD_TYPER reports the configured SPI range (64 SPIs -> ITLines 2)
    // and a 7-bit interrupt-ID field (IDbits = 6).
    let typer = bus
        .read(
            GIC_BASE + 0x0004,
            MemAccessSize::U32,
            0,
            SecurityWorld::Root,
        )
        .expect("GICD_TYPER");
    assert_eq!(typer, (6 << 19) | 2);
    assert_eq!(
        bus.read(GIC_BASE, MemAccessSize::U32, 0, SecurityWorld::Root)
            .expect("GICD_CTLR"),
        0
    );

    // Program distributor and SPI 32 entirely through the platform bus.
    bus.write(GIC_BASE, MemAccessSize::U32, 1, 0, SecurityWorld::Root)
        .expect("enable distributor");
    bus.write(
        GIC_BASE + 0x0104,
        MemAccessSize::U32,
        1,
        0,
        SecurityWorld::Root,
    )
    .expect("enable SPI 32");
    bus.write(
        GIC_BASE + 0x0420,
        MemAccessSize::U8,
        0x40,
        0,
        SecurityWorld::Root,
    )
    .expect("SPI 32 priority");
    bus.write(
        GIC_BASE + 0x6000 + 32 * 8,
        MemAccessSize::U64,
        0,
        0,
        SecurityWorld::Root,
    )
    .expect("route SPI 32 to CPU 0");
    assert_eq!(
        bus.read(
            GIC_BASE + 0x6000 + 32 * 8,
            MemAccessSize::U64,
            0,
            SecurityWorld::Root
        )
        .expect("GICD_IROUTER32"),
        0
    );

    assert_eq!(
        bus.read(GIC_BASE, MemAccessSize::U32, 0, SecurityWorld::Root)
            .expect("GICD_CTLR"),
        1
    );
    assert_eq!(
        bus.read(
            GIC_BASE + 0x0104,
            MemAccessSize::U32,
            0,
            SecurityWorld::Root
        )
        .expect("GICD_ISENABLER1"),
        1
    );
    assert_eq!(
        bus.read(GIC_BASE + 0x0420, MemAccessSize::U8, 0, SecurityWorld::Root)
            .expect("GICD_IPRIORITYR32"),
        0x40
    );

    // Redistributor frames for both CPUs are reachable through the bus.
    let cpu1_typer = bus
        .read(
            GIC_BASE + 0x10000 + 0x20000 + 0x0008,
            MemAccessSize::U64,
            0,
            SecurityWorld::Root,
        )
        .expect("GICR_TYPER CPU1");
    assert_eq!(cpu1_typer, (1 << 32) | (1 << 4));
    let sgi_enable = GIC_BASE + 0x10000 + 0x10000 + 0x0100;
    bus.write(sgi_enable, MemAccessSize::U32, 0x2, 0, SecurityWorld::Root)
        .expect("GICR_ISENABLER0 CPU0");
    assert_eq!(
        bus.read(sgi_enable, MemAccessSize::U32, 0, SecurityWorld::Root)
            .expect("GICR_ISENABLER0 CPU0"),
        0x2
    );

    // The IRQ connection raises/lowers SPI 32 on the GIC distributor sink.
    let line = platform
        .irq_router()
        .get_line(&UnitId::new("src0"), "irq")
        .expect("source IRQ line");
    line.raise().expect("raise SPI 32");
    assert_eq!(
        bus.read(
            GIC_BASE + 0x0204,
            MemAccessSize::U32,
            0,
            SecurityWorld::Root
        )
        .expect("GICD_ISPENDR1"),
        1 << (SPI - 32)
    );
    line.lower().expect("lower SPI 32");
    assert_eq!(
        bus.read(
            GIC_BASE + 0x0204,
            MemAccessSize::U32,
            0,
            SecurityWorld::Root
        )
        .expect("GICD_ISPENDR1"),
        0
    );
}
