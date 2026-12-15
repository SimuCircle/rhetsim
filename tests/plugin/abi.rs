//! A7.1 — dynamic plugin ABI v1 loader, conformance and static/dynamic parity.

#[path = "../support/mod.rs"]
mod support;
use rhetsim_component::class::ComponentSource;
use rhetsim_component::rhetsim_core::unit::UnitCaps;
use rhetsim_component_test::{Conformance, TestPlatform};
use rhetsim_plugin_host::{load_plugin, PluginError};
use serde_json::json;

fn fixture_library() -> std::path::PathBuf {
    support::build_workspace_cdylib(
        "rhetsim-plugin-timer-fixture",
        "rhetsim_plugin_timer_fixture",
    )
}

fn timer_case(platform: &TestPlatform) -> Result<(), String> {
    platform
        .mmio_write(
            0x00,
            rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
            1,
        )
        .map_err(|error| error.to_string())?;
    platform.clock().advance_by(500);
    let status = platform
        .mmio_read(
            0x04,
            rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
        )
        .map_err(|error| error.to_string())?;
    if status != 0 {
        return Err(format!("timer expired early: status={status}"));
    }
    if platform.irq().map(|irq| irq.is_asserted()).unwrap_or(false) {
        return Err("IRQ asserted before deadline".to_string());
    }
    platform.clock().advance_by(500);
    let status = platform
        .mmio_read(
            0x04,
            rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
        )
        .map_err(|error| error.to_string())?;
    if status != 1 {
        return Err(format!("timer did not expire: status={status}"));
    }
    if !platform.irq().map(|irq| irq.is_asserted()).unwrap_or(false) {
        return Err("IRQ not asserted after expiry".to_string());
    }
    let count = platform
        .mmio_read(
            0x08,
            rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
        )
        .map_err(|error| error.to_string())?;
    if count != 1000 {
        return Err(format!("unexpected count {count}"));
    }
    platform
        .mmio_write(
            0x00,
            rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
            0,
        )
        .map_err(|error| error.to_string())?;
    if platform.irq().map(|irq| irq.is_asserted()).unwrap_or(true) {
        return Err("IRQ stayed asserted after disable".to_string());
    }
    Ok(())
}

#[test]
fn fixture_plugin_conformance_matches_static_class() {
    let library = fixture_library();
    let plugin = load_plugin(&library).expect("load fixture plugin");
    assert_eq!(plugin.name, "fixture-plugin-timer");
    assert_eq!(plugin.abi_major, 1);
    assert_eq!(plugin.classes.len(), 2);
    let class = plugin
        .class("fixture-plugin-timer")
        .expect("timer plugin class")
        .clone();
    assert_eq!(class.source, ComponentSource::External);
    assert!(class.caps.contains(UnitCaps::ADDRESSABLE));
    assert!(class.caps.contains(UnitCaps::IRQ_SOURCE));
    assert_eq!(class.fidelities.len(), 1);
    assert!(class
        .validate_config_value(&json!({"period_ns": 1000}))
        .is_ok());
    let error = class
        .validate_config_value(&json!({"unknown": 1}))
        .expect_err("unknown config field");
    assert!(error.contains("unknown field"), "{error}");
    assert!(class
        .validate_config_value(&json!({"period_ns": "x"}))
        .is_err());

    let config = json!({"period_ns": 1000});
    let plugin_report = Conformance::new(class)
        .config(config.clone())
        .case("timer_expires", timer_case)
        .run();
    assert!(
        plugin_report.passed(),
        "plugin conformance failed:\n{}",
        plugin_report.to_json()
    );
    let static_report =
        Conformance::new(rhetsim_plugin_timer_fixture::static_timer_class().expect("static class"))
            .config(config)
            .case("timer_expires", timer_case)
            .run();
    assert!(
        static_report.passed(),
        "static conformance failed:\n{}",
        static_report.to_json()
    );
    assert_eq!(
        plugin_report.to_json(),
        static_report.to_json(),
        "static/dynamic conformance reports diverged"
    );
}

#[test]
fn fixture_dma_class_uses_host_dma_callbacks() {
    let library = fixture_library();
    let plugin = load_plugin(&library).expect("load fixture plugin");
    let class = plugin
        .class("fixture-plugin-dma")
        .expect("DMA plugin class")
        .clone();
    let report = Conformance::new(class)
        .config(json!({}))
        .case("dma_copy", |platform| {
            let ram_base = rhetsim_component_test::RAM_BASE;
            platform
                .bus_write(
                    ram_base,
                    rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
                    0x1122_3344,
                )
                .map_err(|error| error.to_string())?;
            platform
                .bus_write(
                    ram_base + 4,
                    rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
                    0x5566_7788,
                )
                .map_err(|error| error.to_string())?;
            platform
                .mmio_write(
                    0x00,
                    rhetsim_component::rhetsim_core::mem::MemAccessSize::U64,
                    ram_base,
                )
                .map_err(|error| error.to_string())?;
            platform
                .mmio_write(
                    0x08,
                    rhetsim_component::rhetsim_core::mem::MemAccessSize::U64,
                    ram_base + 0x100,
                )
                .map_err(|error| error.to_string())?;
            platform
                .mmio_write(
                    0x10,
                    rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
                    8,
                )
                .map_err(|error| error.to_string())?;
            platform
                .mmio_write(
                    0x14,
                    rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
                    1,
                )
                .map_err(|error| error.to_string())?;
            let status = platform
                .mmio_read(
                    0x18,
                    rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
                )
                .map_err(|error| error.to_string())?;
            if status != 1 {
                return Err(format!("DMA did not complete: status={status}"));
            }
            let first = platform
                .bus_read(
                    ram_base + 0x100,
                    rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
                )
                .map_err(|error| error.to_string())?;
            let second = platform
                .bus_read(
                    ram_base + 0x104,
                    rhetsim_component::rhetsim_core::mem::MemAccessSize::U32,
                )
                .map_err(|error| error.to_string())?;
            if first != 0x1122_3344 || second != 0x5566_7788 {
                return Err(format!("DMA copy mismatch: {first:#x} {second:#x}"));
            }
            let traces = platform.trace_events();
            if !traces
                .iter()
                .any(|event| event.category == "dma" && event.message.contains("completed"))
            {
                return Err(format!("DMA trace callback missing: {traces:?}"));
            }
            Ok(())
        })
        .run();
    assert!(
        report.passed(),
        "DMA conformance failed:\n{}",
        report.to_json()
    );
}

fn compile_c(
    source: &str,
    include_root: &std::path::Path,
    dir: &std::path::Path,
    name: &str,
) -> std::path::PathBuf {
    let source_path = dir.join(format!("{name}.c"));
    std::fs::write(&source_path, source).expect("write C source");
    let output = dir.join(format!("lib{name}.so"));
    let status = std::process::Command::new("cc")
        .args(["-shared", "-fPIC", "-std=c11", "-Wall", "-Wextra", "-I"])
        .arg(include_root)
        .arg(&source_path)
        .arg("-o")
        .arg(&output)
        .status()
        .expect("run cc");
    assert!(status.success(), "failed to compile {name}.c");
    output
}

#[test]
fn c_template_plugin_loads_and_conforms() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-c-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let source = support::repo_root().join("templates/plugin-timer-c/timer_plugin.c");
    let output = dir.join("librhetsim_timer_c.so");
    let status = std::process::Command::new("cc")
        .args(["-shared", "-fPIC", "-std=c11", "-Wall", "-Wextra", "-I"])
        .arg(&include)
        .arg(&source)
        .arg("-o")
        .arg(&output)
        .status()
        .expect("run cc for C template");
    assert!(status.success(), "C template failed to compile");
    let plugin = load_plugin(&output).expect("load C template plugin");
    assert_eq!(plugin.name, "template-plugin-timer-c");
    let class = plugin
        .class("template-plugin-timer-c")
        .expect("C timer class")
        .clone();
    assert_eq!(class.source, ComponentSource::External);
    assert!(class
        .validate_config_value(&json!({"period_ns": 1000}))
        .is_ok());
    assert!(class.validate_config_value(&json!({"unknown": 1})).is_err());
    let report = Conformance::new(class)
        .config(json!({"period_ns": 1000}))
        .case("timer_expires", timer_case)
        .run();
    assert!(
        report.passed(),
        "C template conformance failed:\n{}",
        report.to_json()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn plugin_panic_error_code_is_isolated_and_reported() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-panic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let plugin = compile_c(
        r#"
#include "rhetsim_plugin.h"
#include <string.h>
static void *panic_create(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    (void)host;
    if (err != NULL) {
        err->code = RH_ERR_PANIC;
        const char *message = "simulated plugin panic";
        size_t len = strlen(message);
        if (err->message != NULL && err->message_capacity > 0) {
            size_t copy = len < err->message_capacity ? len : err->message_capacity;
            memcpy(err->message, message, copy);
            err->message_length = copy;
        }
    }
    return NULL;
}
static void panic_destroy(void *unit) { (void)unit; }
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = panic_create,
    .destroy = panic_destroy,
};
static const RhClassDescV1 CLASS = {
    .struct_size = (uint32_t)sizeof(RhClassDescV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = { "panic-plugin", sizeof("panic-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .category = RH_CATEGORY_MISC,
    .roles = RH_ROLE_MMIO_DEVICE,
    .caps = 0,
    .fidelities = RH_FIDELITY_FUNCTIONAL,
    .concurrency = RH_CONCURRENCY_HOST_LOCKED,
    .ops = &OPS,
};
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "panic-plugin", sizeof("panic-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .class_count = 1,
    .classes = &CLASS,
};
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host;
    (void)err;
    return &PLUGIN;
}
"#,
        &include,
        &dir,
        "panic_plugin",
    );
    let loaded = load_plugin(&plugin).expect("load panic plugin");
    let class = loaded.class("panic-plugin").expect("class").clone();
    let report = Conformance::new(class).config(json!({})).run();
    assert!(!report.passed(), "panic plugin unexpectedly passed");
    let realize = report
        .cases
        .iter()
        .find(|case| case.name == "realize")
        .expect("realize case");
    assert!(
        realize.detail.contains("plugin panicked")
            && realize.detail.contains("simulated plugin panic"),
        "unexpected realize error: {}",
        realize.detail
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn loader_rejects_missing_symbol_version_and_invalid_class() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-abi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");

    let empty = compile_c(
        "int placeholder(void) { return 0; }\n",
        &include,
        &dir,
        "empty",
    );
    let missing = load_plugin(&empty).expect_err("missing entry symbol");
    assert!(
        matches!(missing, PluginError::MissingSymbol { .. }),
        "{missing}"
    );

    let bad_version = compile_c(
        r#"
#include "rhetsim_plugin.h"
static RhPluginV1 plugin;
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host;
    (void)err;
    plugin.struct_size = (uint32_t)sizeof(RhPluginV1);
    plugin.abi_major = 2;
    plugin.abi_minor = 0;
    plugin.name.data = "bad";
    plugin.name.len = 3;
    plugin.version.data = "0.1.0";
    plugin.version.len = 5;
    plugin.class_count = 0;
    plugin.classes = 0;
    return &plugin;
}
"#,
        &include,
        &dir,
        "bad_version",
    );
    let version_error = load_plugin(&bad_version).expect_err("bad ABI version");
    assert!(
        matches!(version_error, PluginError::Version { .. }),
        "{version_error}"
    );

    let bad_class = compile_c(
        r#"
#include "rhetsim_plugin.h"
static RhHostApiV1 host_api;
static RhClassDescV1 class_desc;
static RhPluginV1 plugin;
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host;
    (void)err;
    (void)host_api;
    class_desc.struct_size = (uint32_t)sizeof(RhClassDescV1);
    class_desc.abi_major = RH_PLUGIN_ABI_MAJOR;
    class_desc.abi_minor = RH_PLUGIN_ABI_MINOR;
    class_desc.kind.data = "bad-class";
    class_desc.kind.len = 9;
    class_desc.version.data = "0.1.0";
    class_desc.version.len = 5;
    class_desc.category = RH_CATEGORY_IO;
    class_desc.roles = RH_ROLE_MMIO_DEVICE;
    class_desc.caps = RH_CAP_ADDRESSABLE;
    class_desc.fidelities = RH_FIDELITY_FUNCTIONAL;
    class_desc.singleton = 0;
    class_desc.concurrency = RH_CONCURRENCY_HOST_LOCKED;
    class_desc.ops = 0;
    plugin.struct_size = (uint32_t)sizeof(RhPluginV1);
    plugin.abi_major = RH_PLUGIN_ABI_MAJOR;
    plugin.abi_minor = RH_PLUGIN_ABI_MINOR;
    plugin.name.data = "bad";
    plugin.name.len = 3;
    plugin.version.data = "0.1.0";
    plugin.version.len = 5;
    plugin.class_count = 1;
    plugin.classes = &class_desc;
    return &plugin;
}
"#,
        &include,
        &dir,
        "bad_class",
    );
    let invalid = load_plugin(&bad_class).expect_err("invalid class");
    assert!(matches!(invalid, PluginError::Invalid { .. }), "{invalid}");
    let _ = std::fs::remove_dir_all(&dir);
}
