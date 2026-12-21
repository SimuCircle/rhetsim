use rhetsim_core::error::RhetError;
use rhetsim_kit::BoundaryId;
use rhetsim_kit::BoundarySideId;
use rhetsim_kit::DomainPath;
use rhetsim_kit::DomainPowerState;
use rhetsim_kit::PowerAction;
use rhetsim_kit::PowerGrant;
use rhetsim_realizer::power_manager::*;

fn root() -> DomainPath {
    DomainPath::root()
}

fn dpu() -> DomainPath {
    DomainPath::new("dpu0")
}

fn manager(always_on: bool) -> PowerManager {
    PowerManager::new(vec![(root(), false), (dpu(), always_on)], Vec::new())
}

fn grant(actions: &[PowerAction]) -> PowerGrant {
    PowerGrant {
        boundary: BoundaryId::new("mbox0"),
        side: BoundarySideId::A,
        requester: root(),
        target: dpu(),
        actions: actions.iter().copied().collect(),
    }
}

#[test]
fn power_initial_states_are_on() {
    let power = manager(false);
    assert_eq!(power.state(&root()), Some(DomainPowerState::On));
    assert_eq!(power.state(&dpu()), Some(DomainPowerState::On));
    assert!(!power.is_always_on(&dpu()));
}

#[test]
fn power_grants_authorize_actions() {
    let power = PowerManager::new(
        vec![(root(), false), (dpu(), false)],
        vec![grant(&[PowerAction::Off, PowerAction::On])],
    );
    let boundary = BoundaryId::new("mbox0");
    power
        .authorize(&boundary, BoundarySideId::A, &dpu(), PowerAction::Off)
        .expect("granted off");
    power
        .authorize(&boundary, BoundarySideId::A, &dpu(), PowerAction::On)
        .expect("granted on");
    assert!(power
        .authorize(&boundary, BoundarySideId::A, &dpu(), PowerAction::Reset)
        .is_err());
    assert!(power
        .authorize(&boundary, BoundarySideId::B, &dpu(), PowerAction::Off)
        .is_err());
    assert!(power
        .authorize(
            &BoundaryId::new("other"),
            BoundarySideId::A,
            &dpu(),
            PowerAction::Off
        )
        .is_err());
}

#[test]
fn always_on_off_is_denied() {
    let mut power = manager(true);
    let error = match power.begin(&dpu(), PowerAction::Off) {
        Ok(_) => panic!("always_on off must fail"),
        Err(error) => error,
    };
    assert!(matches!(error, RhetError::PermissionDenied(_)), "{error}");
}

#[test]
fn invalid_power_transitions() {
    let mut power = manager(false);
    assert!(power.begin(&dpu(), PowerAction::Resume).is_err());
    assert!(power.begin(&dpu(), PowerAction::On).is_err());
    let suspend = power.begin(&dpu(), PowerAction::Suspend).expect("suspend");
    power.finish(&suspend, true);
    assert_eq!(power.state(&dpu()), Some(DomainPowerState::Suspended));
    assert!(power.begin(&dpu(), PowerAction::Suspend).is_err());
    let resume = power.begin(&dpu(), PowerAction::Resume).expect("resume");
    power.finish(&resume, true);
    assert_eq!(power.state(&dpu()), Some(DomainPowerState::On));
    let off = power.begin(&dpu(), PowerAction::Off).expect("off");
    power.finish(&off, true);
    assert_eq!(power.state(&dpu()), Some(DomainPowerState::Off));
    assert!(power.begin(&dpu(), PowerAction::Off).is_err());
    assert!(power.begin(&dpu(), PowerAction::Suspend).is_err());
    let on = power.begin(&dpu(), PowerAction::On).expect("on");
    power.finish(&on, true);
    assert_eq!(power.state(&dpu()), Some(DomainPowerState::On));
}

#[test]
fn transitioning_returns_busy() {
    let mut power = manager(false);
    let transition = power.begin(&dpu(), PowerAction::Off).expect("first");
    assert_eq!(power.state(&dpu()), Some(DomainPowerState::Transitioning));
    let error = match power.begin(&dpu(), PowerAction::Off) {
        Ok(_) => panic!("second begin must fail"),
        Err(error) => error,
    };
    assert!(matches!(error, RhetError::Busy(_)), "{error}");
    power.finish(&transition, true);
    assert_eq!(power.state(&dpu()), Some(DomainPowerState::Off));
}

#[test]
fn suspend_resume_and_reset() {
    let mut power = manager(false);
    let suspend = power.begin(&dpu(), PowerAction::Suspend).expect("suspend");
    power.finish(&suspend, true);
    assert_eq!(power.state(&dpu()), Some(DomainPowerState::Suspended));
    let resume = power.begin(&dpu(), PowerAction::Resume).expect("resume");
    power.finish(&resume, true);
    assert_eq!(power.state(&dpu()), Some(DomainPowerState::On));
    let reset = power.begin(&dpu(), PowerAction::Reset).expect("reset");
    assert_eq!(reset.to, DomainPowerState::On);
    power.finish(&reset, true);
    assert_eq!(power.state(&dpu()), Some(DomainPowerState::On));
}
