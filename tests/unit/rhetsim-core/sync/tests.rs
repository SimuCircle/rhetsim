use rhetsim_core::sync::*;
use std::sync::Arc;
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::RwLock;
use std::time::Duration;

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
    let (guard, _timed_out) = condvar.wait_timeout_or_recover(poisoned, Duration::from_millis(1));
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
