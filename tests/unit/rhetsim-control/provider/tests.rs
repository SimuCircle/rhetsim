use rhetsim_control::machine_provider::*;
use rhetsim_control::request::MachineRef;
use rhetsim_control::request::Overrides;
use rhetsim_core::error::OmniError;
use rhetsim_core::error::OmniResult;
use rhetsim_manifest::Manifest;
use std::sync::Arc;

struct DummyProvider;

impl MachineProvider for DummyProvider {
    fn name(&self) -> &'static str {
        "dummy"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["dummy-alias"]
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
fn registry_resolves_an_alias() {
    let mut registry = MachineRegistry::new();
    registry.register(Arc::new(DummyProvider)).unwrap();
    let provider = registry.resolve(&MachineRef::new("dummy-alias")).unwrap();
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
