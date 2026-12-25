use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::mem::{MemAccessSize, MemTarget};
use rhetsim_core::mem_handle::*;
use rhetsim_core::unit::{Unit, UnitId};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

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
    fn read(&self, _offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
        Ok(0)
    }
    fn write(&self, _offset: u64, _size: MemAccessSize, _val: u64) -> RhetResult<()> {
        Ok(())
    }
    fn read_from(&self, _offset: u64, _size: MemAccessSize, initiator: u32) -> RhetResult<u64> {
        self.last_initiator.store(initiator, Ordering::Relaxed);
        Ok(u64::from(initiator))
    }
    fn write_from(
        &self,
        _offset: u64,
        _size: MemAccessSize,
        _val: u64,
        initiator: u32,
    ) -> RhetResult<()> {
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
}

rhetsim_kit::unit::unit_capabilities! {
    TargetUnit {
        mem_target: |this| {
            Some(this.target.as_ref())
        },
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

struct ReentrantTarget {
    handle: Arc<OnceLock<Arc<UnitMemTarget>>>,
}

impl MemTarget for ReentrantTarget {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        0
    }
    fn size(&self) -> u64 {
        0x1000
    }
    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let handle = self.handle.get().expect("handle installed").clone();
        handle.read(offset, size)
    }
    fn write(&self, _offset: u64, _size: MemAccessSize, _val: u64) -> RhetResult<()> {
        Ok(())
    }
}

struct ReentrantUnit {
    id: UnitId,
    target: Arc<ReentrantTarget>,
}

impl Unit for ReentrantUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "test-reentrant-target"
    }
}

rhetsim_kit::unit::unit_capabilities! {
    ReentrantUnit {
        mem_target: |this| {
            Some(this.target.as_ref())
        },
    }
}

#[test]
fn unit_mem_target_rejects_nested_reentry() {
    let slot = Arc::new(OnceLock::new());
    let target = Arc::new(ReentrantTarget {
        handle: Arc::clone(&slot),
    });
    let unit: Arc<Mutex<Box<dyn Unit>>> = Arc::new(Mutex::new(Box::new(ReentrantUnit {
        id: UnitId::new("reentrant0"),
        target,
    })));
    let handle = Arc::new(UnitMemTarget::new(unit));
    assert!(slot.set(Arc::clone(&handle)).is_ok());
    let error = handle
        .read(0, MemAccessSize::U32)
        .expect_err("nested unit memory access must fail closed");
    assert!(
        matches!(error, RhetError::PermissionDenied(_)),
        "unexpected error: {error}"
    );
}
