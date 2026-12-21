use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::checker::*;
use rhetsim_core::error::RhetResult;
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::mem::{MemAttrs, MemTarget};
use rhetsim_core::security::SecurityWorld;
use std::sync::Arc;

struct TestRam {
    size: usize,
}

impl MemTarget for TestRam {
    fn target_id(&self) -> u32 {
        7
    }

    fn base(&self) -> u64 {
        0x1000
    }

    fn size(&self) -> u64 {
        self.size as u64
    }

    fn read(&self, _offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
        Ok(0)
    }

    fn write(&self, _offset: u64, _size: MemAccessSize, _val: u64) -> RhetResult<()> {
        Ok(())
    }
}

fn bus() -> Arc<MemBus> {
    let mut bus = MemBus::new("checker-test");
    bus.map(
        Arc::new(TestRam { size: 0x102 }) as Arc<dyn MemTarget>,
        0x1000,
        MemAttrs::rw(),
        None,
    )
    .expect("map rw");
    bus.map(
        Arc::new(TestRam { size: 0x102 }) as Arc<dyn MemTarget>,
        0x2000,
        MemAttrs::ro(),
        None,
    )
    .expect("map ro");
    Arc::new(bus)
}

#[test]
fn fail_mode_reports_misalignment_bounds_and_read_only() {
    let bus = bus();
    let checker = Arc::new(MemChecker::new(CheckerMode::Fail));
    bus.set_checker(checker.clone());

    let error = bus
        .read(0x1001, MemAccessSize::U32, 1, SecurityWorld::Normal)
        .expect_err("misaligned read");
    assert!(error.to_string().contains("misaligned"), "{error}");

    let error = bus
        .read(0x1100, MemAccessSize::U32, 1, SecurityWorld::Normal)
        .expect_err("out-of-bounds read");
    // In Fail mode the checker aborts first with the violation text;
    // Warn/Off mode hard rejection is covered by the bus rule tests.
    assert!(error.to_string().contains("out_of_bounds"), "{error}");

    let error = bus
        .write(0x2000, MemAccessSize::U32, 0, 1, SecurityWorld::Normal)
        .expect_err("read-only write");
    assert!(error.to_string().contains("read_only"), "{error}");

    let error = bus
        .read(0x3000, MemAccessSize::U32, 1, SecurityWorld::Normal)
        .expect_err("unmapped read");
    assert!(error.to_string().contains("unmapped"), "{error}");

    let violations = checker.violations();
    assert_eq!(violations.len(), 4);
    assert_eq!(violations[0].rule, "misaligned");
    assert_eq!(violations[1].rule, "out_of_bounds");
    assert_eq!(violations[2].rule, "read_only");
    assert_eq!(violations[3].rule, "unmapped");
}

#[test]
fn warn_mode_records_but_allows_the_access() {
    let bus = bus();
    let checker = Arc::new(MemChecker::new(CheckerMode::Warn));
    bus.set_checker(checker.clone());

    let value = bus
        .read(0x1001, MemAccessSize::U32, 1, SecurityWorld::Normal)
        .expect("warn mode read");
    assert_eq!(value, 0);
    assert_eq!(checker.violations().len(), 1);
}

#[test]
fn no_checker_means_no_overhead_or_violations() {
    let bus = bus();
    assert!(bus.checker().is_none());
    bus.read(0x1001, MemAccessSize::U32, 1, SecurityWorld::Normal)
        .expect("unchecked read");
}

#[test]
fn summary_groups_rules_in_name_order() {
    let bus = bus();
    let checker = Arc::new(MemChecker::new(CheckerMode::Warn));
    bus.set_checker(checker.clone());
    let _ = bus.read(0x1001, MemAccessSize::U32, 1, SecurityWorld::Normal); // misaligned
    let _ = bus.read(0x3000, MemAccessSize::U32, 1, SecurityWorld::Normal); // unmapped
    let _ = bus.read(0x3004, MemAccessSize::U32, 1, SecurityWorld::Normal); // unmapped
    let summary = ViolationSummary::from_violations(&checker.violations());
    assert_eq!(summary.total, 3);
    assert_eq!(
        summary.by_rule,
        vec![("misaligned".to_string(), 1), ("unmapped".to_string(), 2)]
    );
}

#[test]
fn recorded_violations_are_bounded() {
    use rhetsim_core::mem::MemAccessKind;
    let checker = MemChecker::new(CheckerMode::Warn);
    for index in 0..(MAX_VIOLATIONS as u64 + 100) {
        checker.record(Violation {
            rule: "unmapped",
            addr: index,
            size: MemAccessSize::U8,
            kind: MemAccessKind::Read,
            initiator: 0,
            detail: "bounded test".to_string(),
        });
    }
    assert_eq!(checker.violations().len(), MAX_VIOLATIONS);
}
