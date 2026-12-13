//! Machine-provider contract and registry.

use crate::request::{MachineRef, Overrides};
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_manifest::Manifest;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Produces an author manifest from a machine's defaults plus overrides.
///
/// A provider does not instantiate or execute anything.
pub trait MachineProvider: Send + Sync {
    /// Stable provider name used by [`MachineRef`].
    fn name(&self) -> &'static str;

    /// Build the author manifest. This is pure data production; realization
    /// and execution happen in `execute`.
    fn build(&self, overrides: &Overrides) -> OmniResult<Manifest>;
}

/// Registry of machine providers keyed by [`MachineProvider::name`].
#[derive(Default)]
pub struct MachineRegistry {
    providers: BTreeMap<String, Arc<dyn MachineProvider>>,
}

impl MachineRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a provider. Duplicate names are rejected.
    pub fn register(&mut self, provider: Arc<dyn MachineProvider>) -> OmniResult<()> {
        let name = provider.name().to_string();
        if self.providers.contains_key(&name) {
            return Err(OmniError::InvalidConfig(format!(
                "machine provider '{name}' is already registered"
            )));
        }
        self.providers.insert(name, provider);
        Ok(())
    }

    /// Look up a provider by name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn MachineProvider>> {
        self.providers.get(name).cloned()
    }

    /// Resolve a [`MachineRef`], reporting the registered names on failure.
    pub fn resolve(&self, machine: &MachineRef) -> OmniResult<Arc<dyn MachineProvider>> {
        self.get(machine.as_str()).ok_or_else(|| {
            let names = self.names().join(", ");
            OmniError::InvalidConfig(format!(
                "unknown machine '{machine}' (registered: {names})"
            ))
        })
    }

    /// Registered provider names, sorted.
    pub fn names(&self) -> Vec<&str> {
        self.providers.keys().map(String::as_str).collect()
    }

    /// Whether the registry has no providers.
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyProvider;

    impl MachineProvider for DummyProvider {
        fn name(&self) -> &'static str {
            "dummy"
        }

        fn build(&self, _overrides: &Overrides) -> OmniResult<Manifest> {
            Err(OmniError::InvalidConfig("dummy provider".to_string()))
        }
    }

    #[test]
    fn registry_resolves_a_registered_provider() {
        let mut registry = MachineRegistry::new();
        registry.register(Arc::new(DummyProvider)).unwrap();
        assert_eq!(registry.names(), vec!["dummy"]);
        let provider = registry.resolve(&MachineRef::new("dummy")).unwrap();
        assert_eq!(provider.name(), "dummy");
    }

    #[test]
    fn registry_rejects_duplicates() {
        let mut registry = MachineRegistry::new();
        registry.register(Arc::new(DummyProvider)).unwrap();
        assert!(registry.register(Arc::new(DummyProvider)).is_err());
    }

    #[test]
    fn unknown_machine_lists_registered_names() {
        let registry = MachineRegistry::new();
        let error = match registry.resolve(&MachineRef::new("missing")) {
            Ok(_) => panic!("missing machine must fail"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("missing"));
    }
}
