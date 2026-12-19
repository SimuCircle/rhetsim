use rhetsim_kit::power::*;
#[test]
fn power_action_names_are_stable() {
    assert_eq!(PowerAction::On.name(), "on");
    assert_eq!(PowerAction::Off.name(), "off");
    assert_eq!(PowerAction::Suspend.name(), "suspend");
    assert_eq!(PowerAction::Resume.name(), "resume");
    assert_eq!(PowerAction::Reset.name(), "reset");
    assert_eq!(DomainPowerState::On.name(), "on");
    assert_eq!(DomainPowerState::Suspended.name(), "suspended");
    assert_eq!(DomainPowerState::Resetting.name(), "resetting");
    assert_eq!(DomainPowerState::Transitioning.name(), "transitioning");
    assert_eq!(DomainPowerState::Error.name(), "error");
}

#[test]
fn guest_action_and_state_codes_are_stable() {
    for (action, code) in [
        (PowerAction::On, 0),
        (PowerAction::Off, 1),
        (PowerAction::Suspend, 2),
        (PowerAction::Resume, 3),
        (PowerAction::Reset, 4),
    ] {
        assert_eq!(action.code(), code);
        assert_eq!(PowerAction::from_code(code), Some(action));
    }
    assert_eq!(PowerAction::from_code(5), None);
    for (state, code) in [
        (DomainPowerState::Off, 0),
        (DomainPowerState::On, 1),
        (DomainPowerState::Suspended, 2),
        (DomainPowerState::Resetting, 3),
        (DomainPowerState::Transitioning, 4),
        (DomainPowerState::Error, 5),
    ] {
        assert_eq!(state.code(), code);
    }
}
