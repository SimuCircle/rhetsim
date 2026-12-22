//! P0 acceptance: a minimal virtual CPU component runs entirely through the
//! generic manifest → catalog → realizer → scheduler pipeline.

use rhetsim_control::execute::build_platform;
use rhetsim_control::{RunOptions, SchedulerRuntime, SessionRuntime};
use rhetsim_core::checker::CheckerMode;
use rhetsim_core::error::RhetError;
use rhetsim_core::host::{ExitKind, ExitRequest};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::UnitId;
use rhetsim_fixture_vcpu::{virtual_cpu_class, OP_POWEROFF, OP_WRITE8};
use rhetsim_kit::behavior::{BootBehavior, BootRequirements, ComponentBehavior};
use rhetsim_kit::system_desc::{
    SystemDescFormat, SystemDescriptionBehavior, SystemDescriptionRequirement,
};
use rhetsim_kit::{ComponentCatalog, ComponentCategory, ComponentClass, ComponentRole, DomainPath};
use rhetsim_manifest::{load_from_str, DomainView, Expander, ManifestDocument, Validator};
use rhetsim_realizer::system_desc::{generate_dtb_tree, SystemDtbOptions};
use rhetsim_realizer::{plan_boot_assets, validate_boot_requirements};
use std::path::{Path, PathBuf};

const UART_BASE: u64 = 0x1000_0000;

fn catalog() -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(virtual_cpu_class().expect("virtual CPU class"))
        .expect("insert vcpu");
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("dram class"))
        .expect("insert dram");
    catalog
        .insert(rhetsim_io_uart::uart_class().expect("uart class"))
        .expect("insert uart");
    catalog
}

fn manifest_toml(with_memory: bool, with_console: bool, with_firmware: bool) -> String {
    let mut text = String::from("name = \"vcpu-platform\"\n");
    if with_firmware {
        text.push_str("\n[boot]\nfirmware = \"program.bin\"\nfirmware_addr = 0x80000000\n");
    }
    if with_memory {
        text.push_str(
            "\n[[units]]\nid = \"dram0\"\nkind = \"rhetsim-mem-dram\"\n\
             [units.config]\nbase = 0x80000000\nsize_mb = 1\n",
        );
    }
    if with_console {
        text.push_str(
            "\n[[units]]\nid = \"uart0\"\nkind = \"rhetsim-io-uart\"\n\
             [units.config]\nbase = 0x10000000\n",
        );
    }
    text.push_str(
        "\n[[units]]\nid = \"vcpu0\"\nkind = \"rhetsim-fixture-vcpu\"\n\
         [units.config]\nmem_base = 0x80000000\n",
    );
    let mut targets = Vec::new();
    if with_memory {
        targets.push("{ unit = \"dram0\", base = 0x80000000, size = 1048576 }");
    }
    if with_console {
        targets.push("{ unit = \"uart0\", base = 0x10000000, size = 256 }");
    }
    text.push_str(
        "\n[[buses]]\nkind = \"mem\"\nid = \"sys-bus\"\ninitiators = [\"vcpu0\"]\ntargets = [",
    );
    text.push_str(&targets.join(", "));
    text.push_str("]\n");
    text
}

fn program(marker: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for &byte in marker {
        bytes.push(OP_WRITE8);
        bytes.extend_from_slice(&UART_BASE.to_le_bytes());
        bytes.push(byte);
    }
    bytes.push(OP_POWEROFF);
    bytes.push(0x42);
    bytes
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-cpu-as-unit-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn fixture_is_not_in_the_production_catalog() {
    let production = rhetsim_cli::catalog().expect("production catalog");
    assert!(production.get(rhetsim_fixture_vcpu::KIND).is_none());
}

#[test]
fn class_behavior_metadata_roundtrips() {
    let class = virtual_cpu_class().expect("vcpu class");
    let behaviour = class.behavior.clone();
    let encoded = serde_json::to_value(&behaviour).expect("serialize behavior");
    let decoded: ComponentBehavior = serde_json::from_value(encoded).expect("deserialize behavior");
    assert_eq!(decoded, behaviour);
    assert_eq!(class.profiles.len(), 1);
    assert_eq!(class.profiles[0].name, "vcpu-minimal");
    let descriptor = serde_json::to_value(class.descriptor()).expect("descriptor");
    assert_eq!(descriptor["kind"], rhetsim_fixture_vcpu::KIND);
    assert_eq!(
        descriptor["behavior"]["boot"]["requirements"]["services"][0]["role"],
        "main_memory"
    );
}

#[test]
fn virtual_cpu_runs_through_the_generic_pipeline() {
    let dir = temp_dir("run");
    let marker = b"VCPU_GENERIC_OK\n";
    let program_path = dir.join("program.bin");
    std::fs::write(&program_path, program(marker)).expect("write program");
    let manifest = load_from_str(&manifest_toml(true, true, true)).expect("parse manifest");
    let catalog = catalog();

    let report = Validator::new()
        .validate_with_catalog(&manifest, &catalog)
        .expect("validate");
    assert!(report.is_ok(), "{:?}", report.errors);

    let expanded = Expander::new()
        .expand_with_catalog(&manifest, &catalog)
        .expect("expand");
    validate_boot_requirements(&DomainView::root(&expanded).expect("root view"), &catalog)
        .expect("boot requirements");
    let plan = plan_boot_assets(&expanded, &dir, &catalog).expect("boot asset plan");
    let root_plan = plan
        .domain(&DomainPath::root())
        .expect("root boot asset plan");
    assert!(root_plan.runnable, "{:?}", root_plan.reason);
    assert_eq!(
        root_plan
            .asset("firmware")
            .and_then(|asset| asset.resolved_path.as_deref()),
        Some(Path::new(&program_path))
    );

    let dtb = generate_dtb_tree(
        &manifest,
        &catalog,
        &SystemDtbOptions {
            model: Some("rhetsim,vcpu".to_string()),
            bootargs: None,
            initrd: None,
        },
    )
    .expect("generate DTB");
    let cpu = dtb.find("/cpus/cpu@0").expect("vcpu node");
    assert_eq!(cpu.string("compatible"), Some("rhetsim,fixture-vcpu"));
    assert!(dtb.find("/memory@80000000").is_some());

    let built = build_platform(
        &ManifestDocument::Author(manifest),
        &dir,
        CheckerMode::Off,
        None,
        catalog,
        None,
        None,
    )
    .expect("realize platform");
    let options = RunOptions {
        run_time_ns: 1000,
        quantum_ns: 100,
        steps: None,
        free_running_max_steps: None,
        max_reboots: 0,
        checker_mode: CheckerMode::Off,
        timeline: None,
    };
    let mut runtime = SchedulerRuntime::new(built, &options, 0);
    runtime.start().expect("start scopes");
    runtime.step(1000).expect("step platform");

    let exit = runtime.built().take_exit_request();
    assert_eq!(
        exit,
        Some(ExitRequest {
            kind: ExitKind::PowerOff,
            code: Some(0x42),
        })
    );
    let uart = runtime
        .built()
        .platform
        .root()
        .units
        .get(&UnitId::new("uart0"))
        .expect("uart unit");
    let console = {
        let guard = uart.lock_or_recover();
        guard
            .capability_owned::<rhetsim_kit::unit::ConsoleIoCapability>()
            .expect("uart console")
    };
    assert_eq!(console.take_output(), marker);
    drop(runtime);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_services_and_assets_fail_generic_validation() {
    let catalog = catalog();

    let missing_console = load_from_str(&manifest_toml(true, false, true)).expect("parse");
    let expanded = Expander::new()
        .expand_with_catalog(&missing_console, &catalog)
        .expect("expand");
    let error =
        validate_boot_requirements(&DomainView::root(&expanded).expect("root view"), &catalog)
            .expect_err("missing console must fail")
            .to_string();
    assert!(error.contains("console"), "{error}");

    let missing_memory = load_from_str(&manifest_toml(false, true, true)).expect("parse");
    let expanded = Expander::new()
        .expand_with_catalog(&missing_memory, &catalog)
        .expect("expand");
    let error =
        validate_boot_requirements(&DomainView::root(&expanded).expect("root view"), &catalog)
            .expect_err("missing memory must fail")
            .to_string();
    assert!(error.contains("main_memory"), "{error}");

    let missing_firmware = load_from_str(&manifest_toml(true, true, false)).expect("parse");
    let expanded = Expander::new()
        .expand_with_catalog(&missing_firmware, &catalog)
        .expect("expand");
    let error =
        validate_boot_requirements(&DomainView::root(&expanded).expect("root view"), &catalog)
            .expect_err("missing firmware must fail")
            .to_string();
    assert!(error.contains("firmware"), "{error}");
    let plan = plan_boot_assets(&expanded, Path::new("."), &catalog).expect("plan");
    let root_plan = plan.domain(&DomainPath::root()).expect("root plan");
    assert!(!root_plan.runnable);
    assert!(root_plan
        .reason
        .as_deref()
        .is_some_and(|reason| reason.contains("firmware")));
}

#[test]
fn unsupported_description_format_is_rejected_by_catalog_and_conformance() {
    let behavior = ComponentBehavior::new()
        .with_system_description(SystemDescriptionBehavior {
            formats: vec![SystemDescFormat::Dtb],
            interrupt_spec: None,
        })
        .with_boot(BootBehavior {
            description: Some(SystemDescriptionRequirement {
                format: SystemDescFormat::Acpi,
            }),
            requirements: BootRequirements::default(),
        });
    let error = match ComponentClass::builder("bad-format", ComponentCategory::Cpu)
        .behavior(behavior)
        .roles(&[
            ComponentRole::Executable,
            ComponentRole::BootProtocol,
            ComponentRole::SystemDescriber,
        ])
        .unit_factory(|_| Err(RhetError::InvalidConfig("unused".to_string())))
        .build()
    {
        Ok(_) => panic!("mismatched system description format must be rejected"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("system description format 'acpi'"),
        "{error}"
    );

    let mut class = virtual_cpu_class().expect("vcpu class");
    class
        .behavior
        .boot
        .as_mut()
        .expect("boot behavior")
        .description = Some(SystemDescriptionRequirement {
        format: SystemDescFormat::Acpi,
    });
    let error = rhetsim_kit::conformance::check_metadata(&class)
        .expect_err("conformance metadata must reject the unsupported format");
    assert!(
        error.contains("system description format 'acpi'"),
        "{error}"
    );
    let report = rhetsim_component_conformance::Conformance::new(class)
        .config(serde_json::json!({}))
        .run();
    let metadata = report
        .cases
        .iter()
        .find(|case| case.name == "metadata")
        .expect("metadata case");
    assert!(!metadata.ok, "metadata case unexpectedly passed");
    assert!(
        metadata.detail.contains("system description format 'acpi'"),
        "{}",
        metadata.detail
    );
}
