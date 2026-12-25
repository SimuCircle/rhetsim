//! I9 domain lifecycle tests: cascading reset, subtree unrealize,
//! InFlight/NoWakeSource error paths.

use rhetsim_core::error::RhetError;
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::unit::{QuiesceStatus, Unit, UnitId};
use rhetsim_kit::{
    ComponentCatalog, ComponentCategory, ComponentClass, DomainPath, ExecutionScopeState,
    PowerAction,
};
use rhetsim_manifest::{load_document_from_str, BoundaryState, DomainPowerState, ManifestDocument};
use rhetsim_realizer::{Platform, Realizer};
use std::path::Path;
use std::sync::{Arc, Mutex};

const NESTED_LIFECYCLE: &str = r#"
schema_version = 2
name = "lifecycle-nested"

[[domains]]
id = "root"

[[domains.buses]]
kind = "mem"
id = "root-bus"
initiators = []
targets = []

[[domains]]
id = "parent"
parent = "root"
execution = { local = "deterministic" }

[[domains.units]]
id = "rec0"
kind = "test-lifecycle"

[[domains.buses]]
kind = "mem"
id = "parent-bus"
initiators = []
targets = []

[[domains]]
id = "child"
parent = "parent"
execution = { local = "deterministic" }

[[domains.units]]
id = "rec0"
kind = "test-lifecycle"

[[domains.buses]]
kind = "mem"
id = "child-bus"
initiators = []
targets = []

[[domains]]
id = "grandchild"
parent = "child"
execution = { local = "deterministic" }

[[domains.units]]
id = "rec0"
kind = "test-lifecycle"

[[domains.buses]]
kind = "mem"
id = "grandchild-bus"
initiators = []
targets = []

[[domains]]
id = "sibling"
parent = "root"
execution = { local = "deterministic" }

[[domains.units]]
id = "rec0"
kind = "test-lifecycle"

[[domains.buses]]
kind = "mem"
id = "sibling-bus"
initiators = []
targets = []

[[boundaries]]
id = "mbox0"
kind = "channel"

[[boundaries.sides]]
domain = "parent"
view = "mbox0"
window_base = 0x10000000

[[boundaries.sides]]
domain = "child"
view = "mbox0"
window_base = 0x0
"#;

const BUSY_LIFECYCLE: &str = r#"
schema_version = 2
name = "lifecycle-busy"

[[domains]]
id = "root"

[[domains.buses]]
kind = "mem"
id = "root-bus"
initiators = []
targets = []

[[domains]]
id = "child"
parent = "root"
execution = { local = "deterministic" }

[[domains.units]]
id = "busy0"
kind = "test-lifecycle"
[domains.units.config]
quiesce = "busy"

[[domains.buses]]
kind = "mem"
id = "child-bus"
initiators = []
targets = []
"#;

const PENDING_LIFECYCLE: &str = r#"
schema_version = 2
name = "lifecycle-pending"

[[domains]]
id = "root"

[[domains.buses]]
kind = "mem"
id = "root-bus"
initiators = []
targets = []

[[domains]]
id = "child"
parent = "root"
execution = { local = "deterministic" }

[[domains.units]]
id = "pending0"
kind = "test-lifecycle"
[domains.units.config]
quiesce = "pending"

[[domains.buses]]
kind = "mem"
id = "child-bus"
initiators = []
targets = []
"#;

const SRAM_LIFECYCLE: &str = r#"
schema_version = 2
name = "lifecycle-sram"

[[domains]]
id = "root"

[[domains.buses]]
kind = "mem"
id = "root-bus"
initiators = []
targets = []

[[domains]]
id = "child"
parent = "root"
execution = { local = "deterministic" }

[[domains.units]]
id = "sram0"
kind = "rhetsim-mem-sram"
[domains.units.config]
size = 0x1000
base = 0x80000000

[[domains.buses]]
kind = "mem"
id = "child-bus"
initiators = []
targets = [ { unit = "sram0", base = 0x80000000 } ]
"#;

const WAKE_LIFECYCLE: &str = r#"
schema_version = 2
name = "lifecycle-wake"

[[domains]]
id = "root"

[[domains.buses]]
kind = "mem"
id = "root-bus"
initiators = []
targets = []

[[domains]]
id = "child"
parent = "root"
execution = { local = "deterministic" }
wake = [{ channel = "mbox0" }]

[[domains.buses]]
kind = "mem"
id = "child-bus"
initiators = []
targets = []

[[boundaries]]
id = "mbox0"
kind = "channel"

[[boundaries.sides]]
domain = "root"
window_base = 0x10000000

[[boundaries.sides]]
domain = "child"
window_base = 0x0
"#;

struct LifecycleUnit {
    id: UnitId,
    log: Arc<Mutex<Vec<String>>>,
    quiesce: QuiesceStatus,
}

impl Unit for LifecycleUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "test-lifecycle"
    }

    fn reset(&mut self) -> rhetsim_core::error::RhetResult<()> {
        self.log
            .lock()
            .expect("log")
            .push(format!("reset:{}", self.id));
        Ok(())
    }

    fn unrealize(&mut self) -> rhetsim_core::error::RhetResult<()> {
        self.log
            .lock()
            .expect("log")
            .push(format!("unrealize:{}", self.id));
        Ok(())
    }

    fn quiesce(&mut self) -> QuiesceStatus {
        self.log
            .lock()
            .expect("log")
            .push(format!("quiesce:{}", self.id));
        self.quiesce
    }
}

rhetsim_kit::unit::unit_capabilities! {
    LifecycleUnit {
    }
}

fn catalog(log: Arc<Mutex<Vec<String>>>) -> ComponentCatalog {
    let class = ComponentClass::builder("test-lifecycle", ComponentCategory::Misc)
        .unit_caps::<LifecycleUnit>()
        .unit_factory(move |ctx| {
            let quiesce = match ctx.config.get("quiesce").and_then(|value| value.as_str()) {
                Some("pending") => QuiesceStatus::Pending,
                Some("busy") => QuiesceStatus::Busy,
                _ => QuiesceStatus::Ready,
            };
            Ok(Box::new(LifecycleUnit {
                id: ctx.id.clone(),
                log: Arc::clone(&log),
                quiesce,
            }))
        })
        .build()
        .expect("lifecycle class");
    let mut catalog = ComponentCatalog::new();
    catalog.insert(class).expect("insert class");
    catalog
        .insert(rhetsim_mem_sram::sram_class().expect("SRAM class"))
        .expect("insert SRAM class");
    catalog
}

fn realize(text: &str, log: Arc<Mutex<Vec<String>>>) -> Platform {
    let loaded = load_document_from_str(text).expect("load fixture");
    let ManifestDocument::Expanded(expanded) = loaded.document else {
        panic!("expected expanded manifest");
    };
    Realizer::with_catalog(Arc::new(catalog(log)))
        .realize_expanded(&expanded, Path::new(""))
        .expect("realize lifecycle platform")
}

fn take_log(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    std::mem::take(&mut *log.lock().expect("log"))
}

fn bus<'a>(
    platform: &'a Platform,
    domain: &str,
    bus_id: &str,
) -> &'a rhetsim_core::bus::mem_bus::MemBus {
    platform
        .domains
        .iter()
        .find(|entry| entry.path.as_str() == domain)
        .unwrap_or_else(|| panic!("missing domain {domain}"))
        .buses
        .mem_buses
        .get(bus_id)
        .unwrap_or_else(|| panic!("missing bus {bus_id}"))
}

#[test]
fn parent_reset_cascades_top_down_and_clears_boundary() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut platform = realize(NESTED_LIFECYCLE, Arc::clone(&log));
    let parent = DomainPath::new("parent");
    let child = DomainPath::new("parent.child");
    {
        let parent_bus = bus(&platform, "parent", "parent-bus");
        parent_bus
            .write(
                0x1000_0000,
                MemAccessSize::U32,
                0xdead_beef,
                0,
                SecurityWorld::Root,
            )
            .expect("write parent window");
        let child_bus = bus(&platform, "parent.child", "child-bus");
        assert_eq!(
            child_bus
                .read(0, MemAccessSize::U32, 0, SecurityWorld::Root)
                .expect("read child window"),
            0xdead_beef
        );
    }
    // Start scopes so reset can restart them.
    let ids: Vec<_> = platform.scopes().iter().map(|scope| scope.id()).collect();
    for id in ids {
        platform.start_scope(id).expect("start scope");
    }

    platform
        .reset_domain(&parent)
        .expect("reset parent subtree");
    assert_eq!(
        take_log(&log),
        vec![
            "quiesce:parent.rec0",
            "quiesce:parent.child.rec0",
            "quiesce:parent.child.grandchild.rec0",
            "reset:parent.rec0",
            "reset:parent.child.rec0",
            "reset:parent.child.grandchild.rec0",
        ]
    );
    assert_eq!(
        bus(&platform, "parent.child", "child-bus")
            .read(0, MemAccessSize::U32, 0, SecurityWorld::Root)
            .expect("read cleared child window"),
        0
    );
    assert_eq!(
        platform.boundary("mbox0").expect("mbox0").state(),
        BoundaryState::Armed
    );
    assert!(platform
        .scope_for_domain(&child)
        .is_some_and(|scope| scope.state() == ExecutionScopeState::Running));
    // Sibling and root units were not reset.
    assert!(take_log(&log).is_empty());

    // PowerAction::Reset shares the same cascade.
    platform
        .set_power(&parent, PowerAction::Reset)
        .expect("reset power action");
    assert_eq!(
        take_log(&log),
        vec![
            "quiesce:parent.rec0",
            "quiesce:parent.child.rec0",
            "quiesce:parent.child.grandchild.rec0",
            "reset:parent.rec0",
            "reset:parent.child.rec0",
            "reset:parent.child.grandchild.rec0",
        ]
    );
}

#[test]
fn unrealize_subtree_is_top_down_and_fails_afterwards() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut platform = realize(NESTED_LIFECYCLE, Arc::clone(&log));
    let parent = DomainPath::new("parent");
    let child = DomainPath::new("parent.child");
    let grandchild = DomainPath::new("parent.child.grandchild");

    // Power-off preserves domains, descendants and boundaries.
    platform.set_power(&child, PowerAction::Off).expect("off");
    assert_eq!(platform.power_state(&child), Some(DomainPowerState::Off));
    assert!(platform.domain(&child).is_some());
    assert!(platform.domain(&grandchild).is_some());
    assert!(platform.boundary("mbox0").is_some());
    platform.set_power(&child, PowerAction::On).expect("on");
    take_log(&log);

    platform
        .unrealize_domain(&child)
        .expect("unrealize child subtree");
    assert_eq!(
        take_log(&log),
        vec![
            "quiesce:parent.child.rec0",
            "quiesce:parent.child.grandchild.rec0",
            "unrealize:parent.child.rec0",
            "unrealize:parent.child.grandchild.rec0",
        ]
    );
    assert!(platform.domain(&child).is_none());
    assert!(platform.domain(&grandchild).is_none());
    assert!(platform.domain(&parent).is_some());
    assert!(platform.boundary("mbox0").is_some());
    assert_eq!(
        platform.boundary("mbox0").expect("mbox0").state(),
        BoundaryState::Quiesced
    );

    assert!(matches!(
        platform.reset_domain(&child),
        Err(RhetError::InvalidState(_))
    ));
    assert!(matches!(
        platform.unrealize_domain(&child),
        Err(RhetError::InvalidState(_))
    ));
    assert!(matches!(
        platform.unrealize_domain(&DomainPath::root()),
        Err(RhetError::NotSupported(_))
    ));
    // Parent subtree contains an already unrealized child: no partial
    // unrealize and the parent stays live.
    assert!(matches!(
        platform.unrealize_domain(&parent),
        Err(RhetError::InvalidState(_))
    ));
    assert!(platform.domain(&parent).is_some());
    assert!(take_log(&log).is_empty());
}

#[test]
fn busy_or_pending_quiesce_returns_in_flight_without_state_change() {
    for (fixture, unit) in [
        (BUSY_LIFECYCLE, "child.busy0"),
        (PENDING_LIFECYCLE, "child.pending0"),
    ] {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut platform = realize(fixture, Arc::clone(&log));
        let child = DomainPath::new("child");
        let reset_error = platform
            .set_power(&child, PowerAction::Reset)
            .expect_err("non-ready quiesce must reject reset");
        assert!(
            matches!(reset_error, RhetError::InFlight(_)),
            "{reset_error}"
        );
        let unrealize_error = platform
            .unrealize_domain(&child)
            .expect_err("non-ready quiesce must reject unrealize");
        assert!(
            matches!(unrealize_error, RhetError::InFlight(_)),
            "{unrealize_error}"
        );
        assert_eq!(platform.power_state(&child), Some(DomainPowerState::On));
        assert!(platform.domain(&child).is_some());
        let entries = take_log(&log);
        assert_eq!(
            entries,
            vec![format!("quiesce:{unit}"), format!("quiesce:{unit}"),]
        );
    }
}

#[test]
fn wake_source_resolution_reports_no_wake_source_or_armed_channel() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let platform = realize(NESTED_LIFECYCLE, Arc::clone(&log));
    let error = platform
        .resolve_wake_source(&DomainPath::new("parent.child"))
        .expect_err("no wake declaration");
    assert!(matches!(error, RhetError::NoWakeSource(_)), "{error}");

    let platform = realize(WAKE_LIFECYCLE, Arc::clone(&log));
    assert_eq!(
        platform
            .resolve_wake_source(&DomainPath::new("child"))
            .expect("armed wake channel"),
        "mbox0"
    );
}

#[test]
fn reset_domain_reaches_unit_factory_memory_reset() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut platform = realize(SRAM_LIFECYCLE, Arc::clone(&log));
    let host = platform
        .host_memory("child.sram0")
        .expect("SRAM host memory view");
    host.write_bytes(0x10, &[1, 2, 3, 4]).expect("write SRAM");
    platform
        .reset_domain(&DomainPath::new("child"))
        .expect("reset child");
    let mut bytes = [0u8; 4];
    host.read_bytes(0x10, &mut bytes).expect("read SRAM");
    assert_eq!(bytes, [0; 4], "Sram::reset must be reachable via Unit");
}
