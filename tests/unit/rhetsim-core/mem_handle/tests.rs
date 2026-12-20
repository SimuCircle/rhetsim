use rhetsim_core::error::OmniResult;
use rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_core::mem_handle::*;
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::sync::Mutex;

struct InitiatorTarget {
    last_initiator: AtomicU32,
}

impl MemTarget for InitiatorTarget {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        0
    }
    fn size(&self) -> u64 {
        0x1000
    }
    fn read(&self, _offset: u64, _size: MemAccessSize) -> OmniResult<u64> {
        Ok(0)
    }
    fn write(&self, _offset: u64, _size: MemAccessSize, _val: u64) -> OmniResult<()> {
        Ok(())
    }
    fn read_from(&self, _offset: u64, _size: MemAccessSize, initiator: u32) -> OmniResult<u64> {
        self.last_initiator.store(initiator, Ordering::Relaxed);
        Ok(u64::from(initiator))
    }
    fn write_from(
        &self,
        _offset: u64,
        _size: MemAccessSize,
        _val: u64,
        initiator: u32,
    ) -> OmniResult<()> {
        self.last_initiator.store(initiator, Ordering::Relaxed);
        Ok(())
    }
}

struct TargetUnit {
    id: UnitId,
    target: Arc<InitiatorTarget>,
}

impl Unit for TargetUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "test-initiator-target"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE
    }
    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self.target.as_ref())
    }
}

#[test]
fn unit_mem_target_forwards_initiator() {
    let target = Arc::new(InitiatorTarget {
        last_initiator: AtomicU32::new(0),
    });
    let unit: Arc<Mutex<Box<dyn Unit>>> = Arc::new(Mutex::new(Box::new(TargetUnit {
        id: UnitId::new("target0"),
        target: Arc::clone(&target),
    })));
    let handle = UnitMemTarget::new(unit);
    assert_eq!(
        handle
            .read_from(0, MemAccessSize::U32, 7)
            .expect("read_from"),
        7
    );
    handle
        .write_from(0, MemAccessSize::U32, 1, 9)
        .expect("write_from");
    assert_eq!(target.last_initiator.load(Ordering::Relaxed), 9);
}
