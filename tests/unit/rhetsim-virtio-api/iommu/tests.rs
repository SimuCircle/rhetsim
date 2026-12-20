use rhetsim_core::error::OmniResult;
use rhetsim_core::mem::GuestMem;
use rhetsim_virtio_api::iommu::*;
use rhetsim_virtio_api::VirtioBackend;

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
