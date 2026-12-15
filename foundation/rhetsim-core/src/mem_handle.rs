//! MemTarget adapter for a unit held by the unit registry.

use crate::error::{OmniError, OmniResult};
use crate::mem::{AtomicOp, MemAccessSize, MemTarget};
use crate::unit::Unit;
use std::sync::{Arc, Mutex};

/// A `MemTarget` view over an addressable unit.
///
/// The registry owns the unit; this handle shares the same `Arc`, so bus
/// accesses are forwarded to the component's `MemTarget` implementation.
pub struct UnitMemTarget {
    unit: Arc<Mutex<Box<dyn Unit>>>,
}

impl UnitMemTarget {
    /// Wrap a registered unit.
    pub fn new(unit: Arc<Mutex<Box<dyn Unit>>>) -> Self {
        Self { unit }
    }

    fn with_target<R>(&self, f: impl FnOnce(&dyn MemTarget) -> R) -> OmniResult<R> {
        let guard = self
            .unit
            .lock()
            .map_err(|_| OmniError::Internal("unit registry mutex poisoned".into()))?;
        let target = guard.as_mem_target().ok_or_else(|| {
            OmniError::Internal(format!("unit '{}' is not addressable", guard.id()))
        })?;
        Ok(f(target))
    }
}

impl MemTarget for UnitMemTarget {
    fn target_id(&self) -> u32 {
        self.with_target(|target| target.target_id()).unwrap_or(0)
    }

    fn base(&self) -> u64 {
        self.with_target(|target| target.base()).unwrap_or(0)
    }

    fn size(&self) -> u64 {
        self.with_target(|target| target.size()).unwrap_or(0)
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        self.with_target(|target| target.read(offset, size))?
    }

    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> OmniResult<()> {
        self.with_target(|target| target.write(offset, size, value))?
    }

    fn read_from(&self, offset: u64, size: MemAccessSize, initiator: u32) -> OmniResult<u64> {
        self.with_target(|target| target.read_from(offset, size, initiator))?
    }

    fn write_from(
        &self,
        offset: u64,
        size: MemAccessSize,
        value: u64,
        initiator: u32,
    ) -> OmniResult<()> {
        self.with_target(|target| target.write_from(offset, size, value, initiator))?
    }

    fn atomic_load(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        self.with_target(|target| target.atomic_load(offset, size))?
    }

    fn atomic_rmw(
        &self,
        offset: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> OmniResult<u64> {
        self.with_target(|target| target.atomic_rmw(offset, size, op, src))?
    }

    fn atomic_cas(
        &self,
        offset: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> OmniResult<u64> {
        self.with_target(|target| target.atomic_cas(offset, size, expected, new))?
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> OmniResult<()> {
        self.with_target(|target| target.read_bulk(offset, buf))?
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> OmniResult<()> {
        self.with_target(|target| target.write_bulk(offset, buf))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::{MemAccessSize, MemTarget};
    use crate::unit::{Unit, UnitCaps, UnitId};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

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
}
