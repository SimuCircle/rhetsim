//! Virtio-IOMMU contract: endpoint ids and access-platform wrapper.

use crate::{BackendStats, VirtioBackend, VirtioDesc};
use rhetsim_core::error::OmniResult;
use rhetsim_core::mem::GuestMem;

pub const VIRTIO_F_ACCESS_PLATFORM: u64 = 1 << 33;

/// VIOT endpoint ID for a PCI function.
///
/// The ACPI VIOT PCI range numbers endpoints as `endpoint_start +
/// ((bus - range_start_bus) << 8) + device << 3 + function`; this matches the
/// IDs Linux derives from the table.
pub fn viot_endpoint(bdf: (u8, u8, u8), range_start_bus: u8) -> u32 {
    let bus_offset = u32::from(bdf.0.wrapping_sub(range_start_bus));
    let devfn = (u32::from(bdf.1) << 3) | u32::from(bdf.2);
    (bus_offset << 8) | devfn
}

/// Virtio backend wrapper advertising `VIRTIO_F_ACCESS_PLATFORM`.
///
/// A virtio-iommu only drives DMA translation for functions that negotiate
/// the access-platform feature; this wrapper adds the feature bit and
/// forwards everything else to the inner backend.
pub struct AccessPlatformBackend {
    inner: Box<dyn VirtioBackend>,
}

impl AccessPlatformBackend {
    pub fn new(inner: Box<dyn VirtioBackend>) -> Self {
        Self { inner }
    }
}

impl VirtioBackend for AccessPlatformBackend {
    fn device_type(&self) -> u16 {
        self.inner.device_type()
    }

    fn class_code(&self) -> u32 {
        self.inner.class_code()
    }

    fn features(&self) -> u64 {
        self.inner.features() | VIRTIO_F_ACCESS_PLATFORM
    }

    fn num_queues(&self) -> u16 {
        self.inner.num_queues()
    }

    fn handles_queue(&self, queue: u16) -> bool {
        self.inner.handles_queue(queue)
    }

    fn rx_queue(&self) -> Option<u16> {
        self.inner.rx_queue()
    }

    fn config_read(&self, offset: u64) -> u8 {
        self.inner.config_read(offset)
    }

    fn handle(
        &mut self,
        queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> OmniResult<Option<u32>> {
        self.inner.handle(queue, chain, mem)
    }

    fn reset(&mut self) {
        self.inner.reset();
    }

    fn stats(&self) -> Option<BackendStats> {
        self.inner.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VirtioBackend;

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
            _chain: &[crate::VirtioDesc],
            _mem: &dyn crate::GuestMem,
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
            wrapped.features() & crate::VIRTIO_F_ACCESS_PLATFORM,
            0,
            "access-platform feature is added"
        );
    }
}
