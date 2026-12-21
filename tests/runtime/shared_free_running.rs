//! Generic free-running shared-device group tests.

use rhetsim_control::execute::build_platform;
use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::checker::CheckerMode;
use rhetsim_kit::{ComponentCatalog, ExecutionBinding, ExecutionScopeKind};
use rhetsim_manifest::{
    BusDesc, DomainDesc, ExpandedManifest, ExpandedUnit, ManifestDocument, MemTargetDesc,
    SharedDevicesDesc, EXPANDED_SCHEMA_VERSION,
};
use std::path::Path;
use std::sync::Arc;

fn unit(id: &str, kind: &str, config: serde_json::Value) -> ExpandedUnit {
    ExpandedUnit {
        id: id.to_string(),
        kind: kind.to_string(),
        backend: BackendKind::default(),
        timing: TimingKind::default(),
        fidelity: None,
        config,
        execution: None,
        depends_on: Vec::new(),
    }
}

fn domain(
    id: &str,
    parent: Option<&str>,
    execution: ExecutionBinding,
    units: Vec<ExpandedUnit>,
    shared_root: bool,
) -> DomainDesc {
    DomainDesc {
        id: id.to_string(),
        parent: parent.map(str::to_string),
        execution,
        always_on: false,
        initial_power: Default::default(),
        wake: Vec::new(),
        boot: None,
        shared_devices: shared_root.then(|| SharedDevicesDesc {
            domain: "root".to_string(),
        }),
        clock: None,
        units,
        buses: Vec::new(),
    }
}

#[test]
fn shared_free_running_domains_reuse_one_root_timer_group() {
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_cpu_mock::mock_mttcg_cpu_class().expect("mock mttcg cpu"))
        .expect("insert cpu");
    catalog
        .insert(rhetsim_intc_clint::clint_class().expect("clint"))
        .expect("insert clint");
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("dram"))
        .expect("insert dram");

    let mut root = domain(
        "root",
        None,
        ExecutionBinding::Inherit,
        vec![
            unit(
                "clint0",
                "rhetsim-intc-clint",
                serde_json::json!({"base": 0x0200_0000u64, "num_harts": 2}),
            ),
            unit(
                "dram0",
                "rhetsim-mem-dram",
                serde_json::json!({"base": 0x8000_0000u64, "size": 0x1000}),
            ),
        ],
        false,
    );
    root.buses.push(BusDesc::Mem {
        id: "sys".to_string(),
        overlap: false,
        initiators: Vec::new(),
        targets: vec![MemTargetDesc {
            unit: "dram0".to_string(),
            base: 0x8000_0000,
            size: None,
            visible_to: None,
        }],
    });
    let child_a = domain(
        "a",
        Some("root"),
        ExecutionBinding::Local(ExecutionScopeKind::FreeRunning),
        vec![unit(
            "cpu-a",
            rhetsim_cpu_mock::MTTCG_KIND,
            serde_json::json!({}),
        )],
        true,
    );
    let child_b = domain(
        "b",
        Some("root"),
        ExecutionBinding::Local(ExecutionScopeKind::FreeRunning),
        vec![unit(
            "cpu-b",
            rhetsim_cpu_mock::MTTCG_KIND,
            serde_json::json!({}),
        )],
        true,
    );
    let manifest = ExpandedManifest {
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "shared-free-running".to_string(),
        boot: Default::default(),
        domains: vec![root, child_a, child_b],
        boundaries: Vec::new(),
        power_grants: Vec::new(),
        profile: None,
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
    };

    let built = build_platform(
        &ManifestDocument::Expanded(manifest),
        Path::new("."),
        CheckerMode::Off,
        None,
        catalog,
        None,
        None,
    )
    .expect("build shared free-running platform");
    assert_eq!(built.free_running.len(), 2);
    let first = built.free_running[0].1.platform.shared_clock();
    let second = built.free_running[1].1.platform.shared_clock();
    assert!(
        Arc::ptr_eq(&first, &second),
        "shared-device scopes must reuse the provider timer clock instead of per-scope fallback clocks"
    );
    built.free_running[0].1.platform.tick(3);
    assert_eq!(built.free_running[1].1.platform.mtime(), 3);
}
