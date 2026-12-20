use rhetsim_core::pio::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct Counter {
    hits: AtomicUsize,
    claim: bool,
}

impl IoPortDevice for Counter {
    fn pio_read(&self, _port: u16, data: &mut [u8]) -> bool {
        self.hits.fetch_add(1, Ordering::SeqCst);
        data.fill(0x5a);
        self.claim
    }

    fn pio_write(&self, _port: u16, _data: &[u8]) -> bool {
        self.hits.fetch_add(1, Ordering::SeqCst);
        self.claim
    }
}

#[test]
fn dispatches_to_matching_regions_and_falls_through_on_false() {
    let bus = PioBus::new();
    let first = Arc::new(Counter {
        hits: AtomicUsize::new(0),
        claim: false,
    });
    let second = Arc::new(Counter {
        hits: AtomicUsize::new(0),
        claim: true,
    });
    bus.attach(0xcf8, 8, first.clone())
        .expect("attach first region");
    bus.attach(0xcf9, 1, second.clone())
        .expect("attach second region");
    let mut byte = [0u8; 1];
    assert!(bus.read(0xcf9, &mut byte));
    assert_eq!(byte, [0x5a]);
    assert_eq!(first.hits.load(Ordering::SeqCst), 1);
    assert_eq!(second.hits.load(Ordering::SeqCst), 1);
    assert!(!bus.read(0x300, &mut byte));
    assert!(bus.attach(0xfff8, 16, second).is_err());
    assert!(bus.attach(0x100, 0, first).is_err());
}

#[test]
fn wide_access_starting_in_region_is_dispatched() {
    let bus = PioBus::new();
    let device = Arc::new(Counter {
        hits: AtomicUsize::new(0),
        claim: true,
    });
    bus.attach(0x510, 2, Arc::clone(&device) as Arc<dyn IoPortDevice>)
        .expect("attach fw_cfg window");
    let mut data = [0u8; 4];
    assert!(bus.read(0x511, &mut data));
    assert_eq!(data, [0x5a; 4]);
    assert_eq!(device.hits.load(Ordering::SeqCst), 1);
}
