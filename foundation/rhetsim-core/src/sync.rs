//! Poison-tolerant locking helpers.
//!
//! Runtime state uses ordinary `std::sync` mutexes and rwlocks. A panic while
//! a lock is held poisons it; every later unwrap/expect on the lock would
//! turn that single failure into a simulator-wide double panic. The unified
//! policy is to recover the inner guard through [`PoisonError::into_inner`] at
//! every production lock site:
//!
//! * `Mutex` → [`MutexExt::lock_or_recover`] / [`MutexExt::get_mut_or_recover`]
//! * `RwLock` readers → [`RwLockExt::read_or_recover`]
//! * `RwLock` writers → [`RwLockExt::write_or_recover`]
//! * `Condvar` waits → [`CondvarExt::wait_or_recover`] /
//!   [`CondvarExt::wait_timeout_or_recover`]
//!
//! No production code should call `.lock()/.read()/.write()/.get_mut()/
//! .wait()/.wait_timeout()` followed by `.unwrap()`, `.expect()`, `.ok()`,
//! `.map()`, `.map_err()`, or an `if let Ok(...)` that silently drops the
//! critical section on poison.

use std::sync::{
    Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    WaitTimeoutResult,
};
use std::time::Duration;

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

/// Wait on `condvar` with `guard`, recovering the guard if the wait re-poisons it.
pub fn condvar_wait<'a, T>(condvar: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    condvar.wait(guard).unwrap_or_else(PoisonError::into_inner)
}

/// Timed `condvar` wait, recovering the guard if the wait re-poisons it.
pub fn condvar_wait_timeout<'a, T>(
    condvar: &Condvar,
    guard: MutexGuard<'a, T>,
    timeout: Duration,
) -> (MutexGuard<'a, T>, WaitTimeoutResult) {
    condvar
        .wait_timeout(guard, timeout)
        .unwrap_or_else(PoisonError::into_inner)
}

/// Extension methods for `Condvar` using the runtime poison-recovery policy.
pub trait CondvarExt {
    /// Wait on the condvar, recovering the guard if the wait re-poisons it.
    fn wait_or_recover<'a, T>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T>;
    /// Timed wait, recovering the guard if the wait re-poisons it.
    fn wait_timeout_or_recover<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        timeout: Duration,
    ) -> (MutexGuard<'a, T>, WaitTimeoutResult);
}

impl CondvarExt for Condvar {
    fn wait_or_recover<'a, T>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        condvar_wait(self, guard)
    }

    fn wait_timeout_or_recover<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        timeout: Duration,
    ) -> (MutexGuard<'a, T>, WaitTimeoutResult) {
        condvar_wait_timeout(self, guard, timeout)
    }
}

/// Extension methods for `Mutex` using the runtime poison-recovery policy.
pub trait MutexExt<T: ?Sized> {
    /// Acquire the mutex, recovering from a poisoned lock.
    fn lock_or_recover(&self) -> MutexGuard<'_, T>;
    /// Borrow the inner value without locking, recovering from a poisoned lock.
    fn get_mut_or_recover(&mut self) -> &mut T;
}

impl<T: ?Sized> MutexExt<T> for Mutex<T> {
    fn lock_or_recover(&self) -> MutexGuard<'_, T> {
        lock_or_recover(self)
    }

    fn get_mut_or_recover(&mut self) -> &mut T {
        self.get_mut().unwrap_or_else(PoisonError::into_inner)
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
    fn get_mut_recovers_poisoned_mutex() {
        let arc = Arc::new(Mutex::new(1u32));
        let poison = Arc::clone(&arc);
        let _ = std::thread::spawn(move || {
            let _guard = poison.lock().expect("poison test lock");
            panic!("poison");
        })
        .join();
        let mut mutex = Arc::try_unwrap(arc).expect("single owner");
        let value = mutex.get_mut_or_recover();
        *value += 1;
        assert_eq!(*value, 2);
    }

    #[test]
    fn condvar_wait_hands_back_the_guard_on_notify() {
        let pair = Arc::new((Mutex::new(0u32), Condvar::new()));
        let waiter_pair = Arc::clone(&pair);
        let waiter = std::thread::spawn(move || {
            let (lock, condvar) = &*waiter_pair;
            let mut guard = lock.lock_or_recover();
            *guard = 7;
            condvar.notify_one();
        });
        let (lock, condvar) = &*pair;
        let guard = lock.lock_or_recover();
        // The waiter cannot touch the value before this call releases the
        // lock, so the notify ordering is deterministic.
        let guard = condvar.wait_or_recover(guard);
        assert_eq!(*guard, 7);
        waiter.join().expect("waiter");
    }

    #[test]
    fn condvar_waits_recover_poisoned_guards() {
        let pair = Arc::new((Mutex::new(0u32), Condvar::new()));
        let poison = Arc::clone(&pair);
        let _ = std::thread::spawn(move || {
            let _guard = poison.0.lock().expect("poison test lock");
            panic!("poison");
        })
        .join();
        let (lock, condvar) = &*pair;
        let poisoned = lock.lock().expect_err("still poisoned").into_inner();
        // `Condvar::wait` on a poisoned guard blocks until a notify, so use
        // the bounded timed form; the guard comes back either way and stays
        // usable.
        let (guard, _timed_out) =
            condvar.wait_timeout_or_recover(poisoned, Duration::from_millis(1));
        drop(guard);
        let mut guard = lock.lock_or_recover();
        *guard += 1;
        assert_eq!(*guard, 1);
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
