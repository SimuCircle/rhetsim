//! MemTarget adapter for a unit held by the unit registry.

use crate::error::{RhetError, RhetResult};
use crate::mem::{AtomicOp, DirectMemory, MemAccessSize, MemTarget};
use crate::sync::MutexExt;
use crate::unit::Unit;
use std::cell::RefCell;
use std::sync::{Arc, Mutex};

thread_local! {
    /// Active `UnitMemTarget` units on the current thread (by registry Arc).
    static UNIT_MEM_TARGET_STACK: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

struct DepthGuard {
    key: usize,
}

impl DepthGuard {
    fn enter(key: usize) -> Option<Self> {
        UNIT_MEM_TARGET_STACK.with(|stack| {
            let mut stack = stack.borrow_mut();
            if stack.contains(&key) {
                return None;
            }
            stack.push(key);
            Some(Self { key })
        })
    }
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        UNIT_MEM_TARGET_STACK.with(|stack| {
            let mut stack = stack.borrow_mut();
            if let Some(position) = stack.iter().rposition(|key| *key == self.key) {
                stack.remove(position);
            }
        });
    }
}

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

    fn with_target<R>(&self, f: impl FnOnce(&dyn MemTarget) -> R) -> RhetResult<R> {
        let key = Arc::as_ptr(&self.unit) as usize;
        let Some(_guard) = DepthGuard::enter(key) else {
            return Err(RhetError::PermissionDenied(
                "reentrant unit memory access is not allowed".into(),
            ));
        };
        let guard = self.unit.lock_or_recover();
        let target = guard
            .capability::<crate::unit::MemTargetCapability>()
            .ok_or_else(|| {
                RhetError::Internal(format!("unit '{}' is not addressable", guard.id()))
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

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        self.with_target(|target| target.read(offset, size))?
    }

    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        self.with_target(|target| target.write(offset, size, value))?
    }

    fn read_from(&self, offset: u64, size: MemAccessSize, initiator: u32) -> RhetResult<u64> {
        self.with_target(|target| target.read_from(offset, size, initiator))?
    }

    fn write_from(
        &self,
        offset: u64,
        size: MemAccessSize,
        value: u64,
        initiator: u32,
    ) -> RhetResult<()> {
        self.with_target(|target| target.write_from(offset, size, value, initiator))?
    }

    fn atomic_load(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        self.with_target(|target| target.atomic_load(offset, size))?
    }

    fn atomic_rmw(
        &self,
        offset: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> RhetResult<u64> {
        self.with_target(|target| target.atomic_rmw(offset, size, op, src))?
    }

    fn atomic_cas(
        &self,
        offset: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> RhetResult<u64> {
        self.with_target(|target| target.atomic_cas(offset, size, expected, new))?
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        self.with_target(|target| target.read_bulk(offset, buf))?
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> RhetResult<()> {
        self.with_target(|target| target.write_bulk(offset, buf))?
    }

    fn direct_memory(&self) -> Option<DirectMemory> {
        self.with_target(|target| target.direct_memory())
            .ok()
            .flatten()
    }

    fn write_bulk_chunks(&self, chunks: &[(u64, &[u8])]) -> RhetResult<()> {
        self.with_target(|target| target.write_bulk_chunks(chunks))?
    }
}
