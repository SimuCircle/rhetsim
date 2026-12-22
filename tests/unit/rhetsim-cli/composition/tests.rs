use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_kit::class::{ComponentCategory, ComponentClass};
use rhetsim_kit::unit::Unit;

fn extra_class(kind: &str) -> ComponentClass {
    ComponentClass::builder(kind, ComponentCategory::Misc)
        .unit_factory(|_| -> RhetResult<Box<dyn Unit>> {
            Err(RhetError::InvalidConfig("unused test class".to_string()))
        })
        .build()
        .expect("extra class")
}

#[test]
fn composition_state_can_be_reset_for_repeated_runs() {
    rhetsim_cli::reset_composition_state();
    let class = extra_class("test-extra-composition-class");
    rhetsim_cli::register_extra_component_class(class.clone()).expect("register");
    assert!(rhetsim_cli::catalog()
        .expect("catalog")
        .get("test-extra-composition-class")
        .is_some());
    assert!(rhetsim_cli::register_extra_component_class(class).is_err());

    rhetsim_cli::reset_composition_state();
    assert!(rhetsim_cli::catalog()
        .expect("catalog")
        .get("test-extra-composition-class")
        .is_none());
    rhetsim_cli::register_extra_component_class(extra_class("test-extra-composition-class"))
        .expect("re-register after reset");
    rhetsim_cli::reset_composition_state();
}
