//! Virtio-IOMMU contract: endpoint ids and access-platform wrapper.

use crate::{BackendStats, VirtioBackend, VirtioDesc};
use rhetsim_core::error::RhetResult;
use rhetsim_core::mem::GuestMem;
use std::sync::Arc;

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
/// the access-platform feature. When an identity memory view is supplied,
/// unnegotiated access uses that untranslated view instead of forcing
/// translation.
pub struct AccessPlatformBackend {
    inner: Box<dyn VirtioBackend>,
    identity_mem: Option<Arc<dyn GuestMem>>,
    access_platform: bool,
}

impl AccessPlatformBackend {
    pub fn new(inner: Box<dyn VirtioBackend>) -> Self {
        Self {
            inner,
            identity_mem: None,
            access_platform: false,
        }
    }

    /// Wrap `inner` with an untranslated guest-memory fallback used until the
    /// driver negotiates `VIRTIO_F_ACCESS_PLATFORM`.
    pub fn with_identity(inner: Box<dyn VirtioBackend>, identity_mem: Arc<dyn GuestMem>) -> Self {
        Self {
            inner,
            identity_mem: Some(identity_mem),
            access_platform: false,
        }
    }

    /// Whether the driver negotiated `VIRTIO_F_ACCESS_PLATFORM`.
    pub fn access_platform_negotiated(&self) -> bool {
        self.access_platform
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
    ) -> RhetResult<Option<u32>> {
        if !self.access_platform {
            if let Some(identity) = &self.identity_mem {
                return self.inner.handle(queue, chain, identity.as_ref());
            }
        }
        self.inner.handle(queue, chain, mem)
    }

    fn negotiate_features(&mut self, features: u64) -> RhetResult<()> {
        crate::validate_negotiated_features(self.features(), features)?;
        let access_platform = features & VIRTIO_F_ACCESS_PLATFORM != 0;
        let inner_features = self.inner.features();
        let inner_requested = if inner_features & VIRTIO_F_ACCESS_PLATFORM != 0 {
            features
        } else {
            features & !VIRTIO_F_ACCESS_PLATFORM
        };
        self.inner.negotiate_features(inner_requested)?;
        self.access_platform = access_platform;
        Ok(())
    }

    fn reset(&mut self) {
        self.access_platform = false;
        self.inner.reset();
    }

    fn has_pending(&self) -> bool {
        self.inner.has_pending()
    }

    fn stats(&self) -> Option<BackendStats> {
        self.inner.stats()
    }
}
