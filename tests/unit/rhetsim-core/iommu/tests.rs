use rhetsim_core::checker::Checker;
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::checker::MemChecker;
use rhetsim_core::iommu::*;
use rhetsim_core::irq::MsiDesc;
use std::sync::Arc;

fn desc(vector: u32, data: u32) -> MsiDesc {
    MsiDesc {
        addr: 0xfee0_0000,
        data,
        vector,
    }
}

#[test]
fn domains_isolate_devices() {
    let iommu = Iommu::new();
    iommu
        .map(DomainId(1), 0x1000, 0x2000, 0x8000, IommuPerms::rw())
        .expect("domain 1 map");
    iommu
        .map(DomainId(2), 0x1000, 0x2000, 0x9000, IommuPerms::rw())
        .expect("domain 2 map");
    iommu.attach(DeviceId(10), DomainId(1));
    iommu.attach(DeviceId(20), DomainId(2));

    assert_eq!(
        iommu
            .translate(DeviceId(10), 0x1100, 8, IommuAccess::Read)
            .expect("device A"),
        0x8100
    );
    assert_eq!(
        iommu
            .translate(DeviceId(20), 0x1100, 8, IommuAccess::Write)
            .expect("device B"),
        0x9100
    );
    assert!(iommu
        .translate(DeviceId(30), 0x1100, 8, IommuAccess::Read)
        .is_err());
    // Device A cannot use domain 2's address space; it only sees domain 1.
    iommu.unmap(DomainId(1), 0x1000, 0x2000);
    assert!(iommu
        .translate(DeviceId(10), 0x1100, 8, IommuAccess::Read)
        .is_err());
    assert!(iommu
        .translate(DeviceId(20), 0x1100, 8, IommuAccess::Read)
        .is_ok());
}

#[test]
fn permissions_are_enforced() {
    let iommu = Iommu::new();
    iommu
        .map(DomainId(1), 0x1000, 0x2000, 0x8000, IommuPerms::ro())
        .expect("map");
    iommu.attach(DeviceId(1), DomainId(1));
    assert!(iommu
        .translate(DeviceId(1), 0x1000, 8, IommuAccess::Read)
        .is_ok());
    let error = iommu
        .translate(DeviceId(1), 0x1000, 8, IommuAccess::Write)
        .expect_err("write must be denied");
    assert!(error.to_string().contains("write access"), "{error}");
}

#[test]
fn unmap_splits_mappings() {
    let iommu = Iommu::new();
    iommu
        .map(DomainId(1), 0x1000, 0x3000, 0x8000, IommuPerms::rw())
        .expect("map");
    iommu.attach(DeviceId(1), DomainId(1));
    iommu.unmap(DomainId(1), 0x1800, 0x2000);
    assert_eq!(
        iommu
            .translate(DeviceId(1), 0x1000, 0x100, IommuAccess::Read)
            .expect("low half"),
        0x8000
    );
    assert_eq!(
        iommu
            .translate(DeviceId(1), 0x2000, 0x100, IommuAccess::Read)
            .expect("high half"),
        0x9000
    );
    assert!(iommu
        .translate(DeviceId(1), 0x1800, 1, IommuAccess::Read)
        .is_err());
}

#[test]
fn violations_are_reported_to_the_checker() {
    let checker = Arc::new(MemChecker::new(CheckerMode::Warn));
    let iommu = Iommu::with_checker(Arc::clone(&checker) as Arc<dyn Checker>);
    iommu.attach(DeviceId(7), DomainId(1));
    assert!(iommu
        .translate(DeviceId(7), 0x1000, 8, IommuAccess::Read)
        .is_err());
    let violations = checker.violations();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].rule, "iommu_unmapped");
    assert_eq!(violations[0].initiator, 7);

    let fail = Arc::new(MemChecker::new(CheckerMode::Fail));
    let iommu = Iommu::with_checker(Arc::clone(&fail) as Arc<dyn Checker>);
    let error = iommu
        .translate(DeviceId(9), 0x2000, 4, IommuAccess::Write)
        .expect_err("fail mode");
    assert!(error.to_string().contains("iommu_no_domain"), "{error}");
}

#[test]
fn irq_remap_delivers_the_programmed_vector() {
    let table = IrqRemapTable::new();
    let device = DeviceId(3);
    table
        .program(device, 0, desc(0, 0x1234))
        .expect("program vector 0");
    table
        .program(device, 1, desc(1, 0x5678))
        .expect("program vector 1");
    assert_eq!(table.lookup(device, 0).expect("vector 0").data, 0x1234);
    assert_eq!(table.lookup(device, 1).expect("vector 1").data, 0x5678);
    assert!(table.lookup(device, 2).is_err());
    table.mask(device, 0, true).expect("mask");
    assert!(table.lookup(device, 0).is_err());
    table.mask(device, 0, false).expect("unmask");
    assert!(table.lookup(device, 0).is_ok());
    table.invalidate_device(device);
    assert!(!table.has_entries(device));
    assert!(table.lookup(device, 1).is_err());
}

#[test]
fn flr_detaches_the_device_and_invalidates_only_its_irqs() {
    let iommu = Iommu::new();
    iommu
        .map(DomainId(1), 0x1000, 0x2000, 0x8000, IommuPerms::rw())
        .expect("map");
    iommu.attach(DeviceId(1), DomainId(1));
    iommu.attach(DeviceId(2), DomainId(1));
    iommu
        .program_irq(DeviceId(1), 0, desc(0, 1))
        .expect("irq 1");
    iommu
        .program_irq(DeviceId(2), 0, desc(0, 2))
        .expect("irq 2");

    iommu.reset_device(DeviceId(1));

    assert!(iommu
        .translate(DeviceId(1), 0x1000, 8, IommuAccess::Read)
        .is_err());
    assert!(!iommu.has_irq_entries(DeviceId(1)));
    // Domain mappings and the other device stay intact.
    assert!(iommu
        .translate(DeviceId(2), 0x1000, 8, IommuAccess::Read)
        .is_ok());
    assert!(iommu.lookup_irq(DeviceId(2), 0).is_ok());
}

#[test]
fn reset_domain_clears_devices_and_irqs() {
    let iommu = Iommu::new();
    iommu
        .map(DomainId(5), 0x1000, 0x2000, 0x8000, IommuPerms::rw())
        .expect("map");
    iommu.attach(DeviceId(1), DomainId(5));
    iommu.program_irq(DeviceId(1), 0, desc(0, 1)).expect("irq");
    iommu.reset_domain(DomainId(5));
    assert!(iommu
        .translate(DeviceId(1), 0x1000, 8, IommuAccess::Read)
        .is_err());
    assert!(!iommu.has_irq_entries(DeviceId(1)));
}

#[test]
fn invalid_vectors_are_reported_to_the_checker() {
    let checker = Arc::new(MemChecker::new(CheckerMode::Warn));
    let table = IrqRemapTable::with_checker(Arc::clone(&checker) as Arc<dyn Checker>);
    assert!(table.lookup(DeviceId(4), 9).is_err());
    let violations = checker.violations();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].rule, "iommu_irq_unmapped");
    assert_eq!(violations[0].addr, 9);
}

#[test]
fn endpoint_and_domain_caps_are_enforced() {
    let state = TranslationState::new();
    for stream in 0..MAX_IOMMU_ENDPOINTS as u32 {
        state.attach(stream, DomainId(1)).expect("attach endpoint");
    }
    let error = state
        .attach(MAX_IOMMU_ENDPOINTS as u32, DomainId(1))
        .expect_err("endpoint cap");
    assert!(
        matches!(error, rhetsim_core::error::RhetError::InvalidConfig(_)),
        "{error}"
    );
    state.detach(0).expect("detach");
    state
        .attach(MAX_IOMMU_ENDPOINTS as u32, DomainId(1))
        .expect("slot freed by detach");

    let state = TranslationState::new();
    for domain in 0..MAX_IOMMU_DOMAINS as u32 {
        state
            .attach(domain, DomainId(domain + 1))
            .expect("attach domain");
    }
    let error = state
        .attach(MAX_IOMMU_DOMAINS as u32, DomainId(9999))
        .expect_err("domain cap");
    assert!(
        matches!(error, rhetsim_core::error::RhetError::InvalidConfig(_)),
        "{error}"
    );
}

#[test]
fn mapping_caps_are_enforced_per_domain_and_total() {
    let iommu = Iommu::new();
    for index in 0..MAX_IOMMU_MAPPINGS_PER_DOMAIN as u64 {
        iommu
            .map(
                DomainId(1),
                index * 0x1000,
                (index + 1) * 0x1000,
                0x10_0000 + index * 0x1000,
                IommuPerms::rw(),
            )
            .expect("per-domain mapping");
    }
    let error = iommu
        .map(DomainId(1), 0x100_0000, 0x100_1000, 0, IommuPerms::rw())
        .expect_err("per-domain mapping cap");
    assert!(
        matches!(error, rhetsim_core::error::RhetError::InvalidConfig(_)),
        "{error}"
    );

    let iommu = Iommu::new();
    for domain in 0..4u32 {
        for index in 0..MAX_IOMMU_MAPPINGS_PER_DOMAIN as u64 {
            iommu
                .map(
                    DomainId(domain + 1),
                    index * 0x1000,
                    (index + 1) * 0x1000,
                    0x8000_0000 + index * 0x1000,
                    IommuPerms::rw(),
                )
                .expect("total mapping");
        }
    }
    let error = iommu
        .map(DomainId(5), 0, 0x1000, 0, IommuPerms::rw())
        .expect_err("total mapping cap");
    assert!(
        matches!(error, rhetsim_core::error::RhetError::InvalidConfig(_)),
        "{error}"
    );
    assert!(error.to_string().contains("total mapping limit"), "{error}");
}

#[test]
fn access_views_preserve_first_match_and_survive_unmap() {
    let iommu = Iommu::new();
    iommu
        .map(DomainId(1), 0, 0x10000, 0x1000, IommuPerms::ro())
        .expect("first ro mapping");
    iommu
        .map(DomainId(1), 0, 0x10000, 0x2000, IommuPerms::rw())
        .expect("second rw mapping");
    iommu.attach(DeviceId(1), DomainId(1));
    assert_eq!(
        iommu
            .translate(DeviceId(1), 0x100, 0x10, IommuAccess::Read)
            .expect("read first"),
        0x1100
    );
    assert_eq!(
        iommu
            .translate(DeviceId(1), 0x100, 0x10, IommuAccess::Write)
            .expect("write falls through to second"),
        0x2100
    );
    iommu.unmap(DomainId(1), 0, 0x8000);
    assert_eq!(
        iommu
            .translate(DeviceId(1), 0x8000, 0x10, IommuAccess::Read)
            .expect("read after unmap"),
        0x9000
    );
    assert_eq!(
        iommu
            .translate(DeviceId(1), 0x8000, 0x10, IommuAccess::Write)
            .expect("write after unmap"),
        0xA000
    );
    assert!(iommu
        .translate(DeviceId(1), 0x7fff, 1, IommuAccess::Read)
        .is_err());
}
