use rhetsim_core::error::OmniResult;
use rhetsim_core::mem::GuestMem;
use rhetsim_virtio_api::iommu::*;
use rhetsim_virtio_api::VirtioBackend;
use rhetsim_virtio_api::VirtioDesc;
use std::sync::{Arc, Mutex};

struct RxBackend;

impl VirtioBackend for RxBackend {
    fn device_type(&self) -> u16 {
        1
    }
    fn class_code(&self) -> u32 {
        0x020000
    }
    fn features(&self) -> u64 {
        0
    }
    fn num_queues(&self) -> u16 {
        3
    }
    fn config_read(&self, _offset: u64) -> u8 {
        0
    }
    fn handles_queue(&self, queue: u16) -> bool {
        queue != 1
    }
    fn rx_queue(&self) -> Option<u16> {
        Some(1)
    }
    fn handle(
        &mut self,
        _queue: u16,
        _chain: &[rhetsim_virtio_api::VirtioDesc],
        _mem: &dyn GuestMem,
    ) -> OmniResult<Option<u32>> {
        Ok(None)
    }
    fn reset(&mut self) {}
}

#[test]
fn access_platform_backend_forwards_rx_queue_info() {
    let wrapped = AccessPlatformBackend::new(Box::new(RxBackend));
    assert!(!wrapped.handles_queue(1), "handles_queue must forward");
    assert!(wrapped.handles_queue(0));
    assert_eq!(wrapped.rx_queue(), Some(1), "rx_queue must forward");
    assert_ne!(
        wrapped.features() & rhetsim_virtio_api::VIRTIO_F_ACCESS_PLATFORM,
        0,
        "access-platform feature is added"
    );
}

struct TagMem(u8);

impl GuestMem for TagMem {
    fn read_guest(&self, _addr: u64, len: usize) -> OmniResult<Vec<u8>> {
        Ok(vec![self.0; len])
    }

    fn write_guest(&self, _addr: u64, _bytes: &[u8]) -> OmniResult<()> {
        Ok(())
    }
}

struct MemRecordingBackend {
    features: u64,
    seen: Arc<Mutex<Vec<u8>>>,
}

impl VirtioBackend for MemRecordingBackend {
    fn device_type(&self) -> u16 {
        2
    }
    fn class_code(&self) -> u32 {
        0x0100_0000
    }
    fn features(&self) -> u64 {
        self.features
    }
    fn num_queues(&self) -> u16 {
        1
    }
    fn config_read(&self, _offset: u64) -> u8 {
        0
    }
    fn handle(
        &mut self,
        _queue: u16,
        _chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> OmniResult<Option<u32>> {
        let tag = mem.read_guest(0, 1)?[0];
        self.seen.lock().unwrap().push(tag);
        Ok(Some(1))
    }
    fn reset(&mut self) {}
}

#[test]
fn access_platform_wrapper_uses_identity_until_negotiated() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let backend = MemRecordingBackend {
        features: rhetsim_virtio_api::VIRTIO_F_VERSION_1,
        seen: Arc::clone(&seen),
    };
    let mut wrapped =
        AccessPlatformBackend::with_identity(Box::new(backend), Arc::new(TagMem(0x11)));
    let translated = TagMem(0x22);
    let chain = [VirtioDesc {
        addr: 0,
        len: 1,
        flags: 0,
    }];

    assert_eq!(wrapped.handle(0, &chain, &translated).unwrap(), Some(1));
    assert!(!wrapped.access_platform_negotiated());
    assert_eq!(seen.lock().unwrap().last().copied(), Some(0x11));

    // Negotiating only VERSION_1 keeps the untranslated identity view.
    wrapped
        .negotiate_features(rhetsim_virtio_api::VIRTIO_F_VERSION_1)
        .unwrap();
    wrapped.handle(0, &chain, &translated).unwrap();
    assert!(!wrapped.access_platform_negotiated());
    assert_eq!(seen.lock().unwrap().last().copied(), Some(0x11));

    // Translation activates only after ACCESS_PLATFORM is negotiated.
    wrapped
        .negotiate_features(
            rhetsim_virtio_api::VIRTIO_F_VERSION_1 | rhetsim_virtio_api::VIRTIO_F_ACCESS_PLATFORM,
        )
        .unwrap();
    wrapped.handle(0, &chain, &translated).unwrap();
    assert!(wrapped.access_platform_negotiated());
    assert_eq!(seen.lock().unwrap().last().copied(), Some(0x22));

    wrapped.reset();
    wrapped.handle(0, &chain, &translated).unwrap();
    assert!(!wrapped.access_platform_negotiated());
    assert_eq!(seen.lock().unwrap().last().copied(), Some(0x11));

    assert!(wrapped
        .negotiate_features(
            rhetsim_virtio_api::VIRTIO_F_VERSION_1
                | rhetsim_virtio_api::VIRTIO_F_ACCESS_PLATFORM
                | (1 << 5)
        )
        .is_err());
    assert!(wrapped
        .negotiate_features(rhetsim_virtio_api::VIRTIO_F_ACCESS_PLATFORM)
        .is_err());
}
