use rhetsim_core::capability::*;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::irq::{IrqKind, IrqSourceDesc};
use rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use std::sync::Arc;

struct DummyUnit {
    id: UnitId,
    text: Arc<String>,
    value: Arc<u32>,
}

impl DummyUnit {
    fn new() -> Self {
        Self {
            id: UnitId::new("dummy0"),
            text: Arc::new("dummy".to_string()),
            value: Arc::new(7),
        }
    }
}

impl Unit for DummyUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-dummy"
    }
}

impl MemTarget for DummyUnit {
    fn target_id(&self) -> u32 {
        1
    }

    fn base(&self) -> u64 {
        0x1000
    }

    fn size(&self) -> u64 {
        0x100
    }

    fn read(&self, _offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
        Ok(0)
    }

    fn write(&self, _offset: u64, _size: MemAccessSize, _value: u64) -> RhetResult<()> {
        Ok(())
    }
}

impl UnitProperties for DummyUnit {
    fn get_property(&self, key: &str) -> Option<String> {
        match key {
            "console" => Some("on".to_string()),
            _ => None,
        }
    }

    fn set_property(&mut self, key: &str, value: &str) -> RhetResult<()> {
        match key {
            "console" if value == "off" || value == "on" => Ok(()),
            _ => Err(RhetError::NotSupported("set_property")),
        }
    }
}

impl HostPoll for DummyUnit {
    fn poll_host(&self) {}
}

rhetsim_core::unit::unit_capabilities! {
    DummyUnit {
        mem_target: |this| Some(this),
        irq_source_descs: |_this| Some({
            static DESCS: std::sync::OnceLock<Vec<IrqSourceDesc>> = std::sync::OnceLock::new();
            DESCS.get_or_init(|| {
                vec![IrqSourceDesc {
                    name: "irq".to_string(),
                    kind: IrqKind::LevelSensitive,
                }]
            })
        }),
        properties: |this| Some(this),
        host_poll: |this| Some(this),
        shared<String>: |this| Some(Arc::clone(&this.text)),
        shared<u32>: |this| Some(Arc::clone(&this.value)),
    }
}

struct OptionalMemUnit {
    id: UnitId,
    enabled: bool,
}

impl Unit for OptionalMemUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-optional-mem"
    }
}

impl MemTarget for OptionalMemUnit {
    fn target_id(&self) -> u32 {
        2
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        0x10
    }

    fn read(&self, _offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
        Ok(0)
    }

    fn write(&self, _offset: u64, _size: MemAccessSize, _value: u64) -> RhetResult<()> {
        Ok(())
    }
}

rhetsim_core::unit::unit_capabilities! {
    OptionalMemUnit {
        mem_target: |this| {
            this.enabled.then_some(this as &dyn MemTarget)
        },
    }
}

struct HartFactoryUnit {
    id: UnitId,
}

impl Unit for HartFactoryUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-hart-factory"
    }
}

rhetsim_core::unit::unit_capabilities! {
    HartFactoryUnit {
        mttcg_hart: |_, _, _| None,
    }
}

struct CompositeUnit {
    id: UnitId,
}

impl Unit for CompositeUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-composite"
    }
}

rhetsim_core::unit::unit_capabilities! {
    CompositeUnit {
        composite,
    }
}

#[test]
fn caps_are_derived_from_registered_views() {
    assert_eq!(
        DummyUnit::declared_caps(),
        UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE
    );
    let mut unit: Box<dyn Unit> = Box::new(DummyUnit::new());
    assert_eq!(UnitCaps::of(unit.as_ref()), DummyUnit::declared_caps());
    let mem = unit
        .capability::<MemTargetCapability>()
        .expect("mem target capability");
    assert_eq!(mem.base(), 0x1000);
    assert_eq!(mem.size(), 0x100);
    let descs = unit
        .capability::<IrqSourceDescsCapability>()
        .expect("irq source capability");
    assert_eq!(descs.len(), 1);
    assert_eq!(descs[0].name, "irq");
    assert!(unit
        .capability_mut::<ExecutionBackendCapability>()
        .is_none());
    let props = unit
        .capability_mut::<UnitPropertiesCapability>()
        .expect("properties capability");
    assert_eq!(props.get_property("console").as_deref(), Some("on"));
    props.set_property("console", "off").expect("set property");
}

#[test]
fn typed_shared_handles_are_keyed_by_type() {
    let unit: Box<dyn Unit> = Box::new(DummyUnit::new());
    let text = unit.shared::<String>().expect("String shared handle");
    assert_eq!(text.as_str(), "dummy");
    let value = unit.shared::<u32>().expect("u32 shared handle");
    assert_eq!(*value, 7);
    assert!(unit.shared::<bool>().is_none());
}

#[test]
fn caps_follow_dynamic_and_consuming_registrations() {
    assert_eq!(OptionalMemUnit::declared_caps(), UnitCaps::ADDRESSABLE);
    let mut optional = OptionalMemUnit {
        id: UnitId::new("opt0"),
        enabled: false,
    };
    assert!(!UnitCaps::of(&optional).contains(UnitCaps::ADDRESSABLE));
    assert!(OptionalMemUnit::declared_caps().contains(UnitCaps::of(&optional)));
    assert!(optional.capability::<MemTargetCapability>().is_none());
    optional.enabled = true;
    assert_eq!(UnitCaps::of(&optional), UnitCaps::ADDRESSABLE);
    assert!(optional.capability::<MemTargetCapability>().is_some());

    assert_eq!(HartFactoryUnit::declared_caps(), UnitCaps::EXECUTABLE);
    let factory: Box<dyn Unit> = Box::new(HartFactoryUnit {
        id: UnitId::new("hart0"),
    });
    assert_eq!(UnitCaps::of(factory.as_ref()), UnitCaps::EXECUTABLE);

    assert_eq!(CompositeUnit::declared_caps(), UnitCaps::COMPOSITE);
    let composite: Box<dyn Unit> = Box::new(CompositeUnit {
        id: UnitId::new("composite0"),
    });
    assert_eq!(UnitCaps::of(composite.as_ref()), UnitCaps::COMPOSITE);
    assert!(composite.shared::<String>().is_none());
}
