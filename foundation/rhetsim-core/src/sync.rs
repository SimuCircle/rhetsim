//! Poison-tolerant locking helpers.
//!
//! Runtime state uses ordinary `std::sync` mutexes and rwlocks. A panic while
//! a lock is held poisons it; every later unwrap/expect on the lock would
//! turn that single failure into a simulator-wide double panic. The unified
//! policy is to recover the inner guard through [`PoisonError::into_inner`] at
//! every production lock site:
//!
//! * `Mutex` → [`MutexExt::lock_or_recover`]
//! * `RwLock` readers → [`RwLockExt::read_or_recover`]
//! * `RwLock` writers → [`RwLockExt::write_or_recover`]
//!
//! No production code should call `.lock()/.read()/.write()` followed by
//! `.unwrap()`, `.expect()`, `.ok()`, or an `if let Ok(...)` that silently
//! drops the critical section on poison.

use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Lock `mutex`, recovering the guard if the lock was poisoned.
pub fn lock_or_recover<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Read-lock `lock`, recovering the guard if the lock was poisoned.
pub fn read_or_recover<T: ?Sized>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// Write-lock `lock`, recovering the guard if the lock was poisoned.
pub fn write_or_recover<T: ?Sized>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

/// Extension methods for `Mutex` using the runtime poison-recovery policy.
pub trait MutexExt<T: ?Sized> {
    /// Acquire the mutex, recovering from a poisoned lock.
    fn lock_or_recover(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> MutexExt<T> for Mutex<T> {
    fn lock_or_recover(&self) -> MutexGuard<'_, T> {
        lock_or_recover(self)
    }
}

/// Extension methods for `RwLock` using the runtime poison-recovery policy.
pub trait RwLockExt<T: ?Sized> {
    /// Acquire a shared read guard, recovering from a poisoned lock.
    fn read_or_recover(&self) -> RwLockReadGuard<'_, T>;
    /// Acquire an exclusive write guard, recovering from a poisoned lock.
    fn write_or_recover(&self) -> RwLockWriteGuard<'_, T>;
}

impl<T: ?Sized> RwLockExt<T> for RwLock<T> {
    fn read_or_recover(&self) -> RwLockReadGuard<'_, T> {
        read_or_recover(self)
    }

    fn write_or_recover(&self) -> RwLockWriteGuard<'_, T> {
        write_or_recover(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn mutex_recovers_after_panic_poison() {
        let lock = Arc::new(Mutex::new(1u32));
        let poison = Arc::clone(&lock);
        let _ = std::thread::spawn(move || {
            let _guard = poison.lock().expect("poison test lock");
            panic!("poison");
        })
        .join();
        let mut guard = lock.lock_or_recover();
        *guard += 1;
        assert_eq!(*guard, 2);
    }

    #[test]
    fn rwlock_recovers_after_panic_poison() {
        let lock = Arc::new(RwLock::new(vec![0u32]));
        let poison = Arc::clone(&lock);
        let _ = std::thread::spawn(move || {
            let _guard = poison.write().expect("poison test lock");
            panic!("poison");
        })
        .join();
        lock.write_or_recover().push(1);
        assert_eq!(*lock.read_or_recover(), vec![0, 1]);
    }
}
