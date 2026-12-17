//! Type-erased runtime services shared across domains during realization.
//!
//! Composite components and platform hooks use keys to find handles that the
//! realizer or another domain published (for example host memory views,
//! interrupt sinks or adapter bridge state). Values stay type-erased so
//! foundation contracts never depend on component crates.

use crate::dma_port::DmaPortLookup;
use crate::error::{OmniError, OmniResult};
use crate::host::HostMemory;
use crate::iommu::TranslationDomainLookup;
use crate::mem::MemTarget;
use crate::pio::PioHost;
use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Thread-safe map of runtime services keyed by a stable platform-local name.
#[derive(Clone, Default)]
pub struct SharedServices {
    inner: Arc<Mutex<BTreeMap<String, Arc<dyn Any + Send + Sync>>>>,
}

impl SharedServices {
    /// Create an empty service table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Publish a type-erased value under `key`, rejecting duplicates.
    pub fn insert(
        &self,
        key: impl Into<String>,
        value: Arc<dyn Any + Send + Sync>,
    ) -> OmniResult<()> {
        let key = key.into();
        let mut services = self
            .lock()
            .map_err(|_| OmniError::Internal("shared services lock poisoned".into()))?;
        if services.contains_key(&key) {
            return Err(OmniError::InvalidConfig(format!(
                "shared service '{key}' is already registered"
            )));
        }
        services.insert(key, value);
        Ok(())
    }

    /// Publish a typed value under `key`.
    pub fn insert_typed<T: Any + Send + Sync>(
        &self,
        key: impl Into<String>,
        value: Arc<T>,
    ) -> OmniResult<()> {
        self.insert(key, value)
    }

    /// Replace a service value (used when a composite is realized more than once).
    pub fn replace(
        &self,
        key: impl Into<String>,
        value: Arc<dyn Any + Send + Sync>,
    ) -> OmniResult<()> {
        let key = key.into();
        let mut services = self
            .lock()
            .map_err(|_| OmniError::Internal("shared services lock poisoned".into()))?;
        services.insert(key, value);
        Ok(())
    }

    /// Replace a typed service value.
    pub fn replace_typed<T: Any + Send + Sync>(
        &self,
        key: impl Into<String>,
        value: Arc<T>,
    ) -> OmniResult<()> {
        self.replace(key, value)
    }

    /// Look up a type-erased value.
    pub fn get(&self, key: &str) -> Option<Arc<dyn Any + Send + Sync>> {
        let services = self.lock().ok()?;
        services.get(key).cloned()
    }

    /// Snapshot of registered service keys.
    pub fn keys(&self) -> Vec<String> {
        self.lock()
            .map(|services| services.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Look up a typed value, returning `None` when missing or of another type.
    pub fn get_typed<T: Any + Send + Sync>(&self, key: &str) -> Option<Arc<T>> {
        let value = self.get(key)?;
        value.downcast::<T>().ok()
    }

    fn lock(
        &self,
    ) -> std::sync::LockResult<
        std::sync::MutexGuard<'_, BTreeMap<String, Arc<dyn Any + Send + Sync>>>,
    > {
        self.inner.lock()
    }
}

/// Type-erased holder for a host memory service (valid for `Any` downcasts).
#[derive(Clone)]
pub struct HostMemoryService(pub Arc<dyn HostMemory>);

/// Type-erased holder for an address-space target service.
#[derive(Clone)]
pub struct MemTargetService(pub Arc<dyn MemTarget>);

/// Service key for the platform's boundary DMA port registry.
pub const DMA_PORT_SERVICE_KEY: &str = "boundary.dma_ports";
/// Service key for the platform's TranslationDomain programming registry.
pub const TRANSLATION_DOMAIN_SERVICE_KEY: &str = "boundary.translation_domains";

/// Type-erased holder for the boundary DMA port lookup service.
#[derive(Clone)]
pub struct DmaPortService(pub Arc<dyn DmaPortLookup>);

/// Type-erased holder for the TranslationDomain programming lookup service.
#[derive(Clone)]
pub struct TranslationDomainService(pub Arc<dyn TranslationDomainLookup>);

/// Service key prefix for a machine host's [`PioHost`] service.
pub const PIO_HOST_SERVICE_PREFIX: &str = "pio.host:";

/// Build the service key for host `host_id`.
pub fn pio_host_service_key(host_id: &str) -> String {
    format!("{PIO_HOST_SERVICE_PREFIX}{host_id}")
}

/// Type-erased holder for a machine host's PIO attach interface.
#[derive(Clone)]
pub struct PioHostService(pub Arc<dyn PioHost>);

/// Find the PIO host service published under `host_id`.
pub fn find_pio_host(services: &SharedServices, host_id: &str) -> Option<Arc<dyn PioHost>> {
    services
        .get_typed::<PioHostService>(&pio_host_service_key(host_id))
        .map(|service| Arc::clone(&service.0))
}

/// Find any published PIO host service (used when a device omits `host` and
/// the platform has a single machine host).
pub fn find_any_pio_host(services: &SharedServices) -> Option<Arc<dyn PioHost>> {
    for key in services.keys() {
        if key.starts_with(PIO_HOST_SERVICE_PREFIX) {
            if let Some(service) = services.get_typed::<PioHostService>(&key) {
                return Some(Arc::clone(&service.0));
            }
        }
    }
    None
}

impl std::fmt::Debug for SharedServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedServices").finish_non_exhaustive()
    }
}
