//! A7.1 — dynamic plugin ABI v1 loader, conformance and static/dynamic parity.

#[path = "../support/mod.rs"]
mod support;
use rhetsim_component_conformance::{Conformance, TestPlatform};
use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::{FidelityLevel, TimingKind};
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_core::registry::UnitRegistry;
use rhetsim_core::security::{MemSecurity, SecurityWorld};
use rhetsim_core::service::SharedServices;
use rhetsim_core::unit::{RealizeCtx, Unit, UnitId};
use rhetsim_kit::bus::irq_bus::IrqRouter;
use rhetsim_kit::class::ComponentSource;
use rhetsim_kit::unit::{MemTargetCapability, UnitCaps};
use rhetsim_kit::{
    Clock, ComponentBuildCtx, ComponentCatalog, ComponentClass, ComponentFactory, DomainPath,
    ExecutionBinding,
};
use rhetsim_manifest::{
    BoundaryDesc, BoundaryKind, BoundaryOwner, BoundarySideDesc, BoundarySideId, BoundarySync,
    BusDesc, DmaPortDesc, DomainDesc, ExpandedManifest, ExpandedUnit, IommuPermsDesc,
    MemTargetDesc, StreamDesc, TranslationDomainDesc, TranslationMapDesc, EXPANDED_SCHEMA_VERSION,
};
use rhetsim_plugin_host::{load_plugin, PluginError};
use rhetsim_realizer::Realizer;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

fn fixture_library() -> std::path::PathBuf {
    support::build_workspace_cdylib(
        "rhetsim-plugin-timer-fixture",
        "rhetsim_plugin_timer_fixture",
    )
}

fn timer_case(platform: &TestPlatform) -> Result<(), String> {
    platform
        .mmio_write(0x00, rhetsim_kit::mem::MemAccessSize::U32, 1)
        .map_err(|error| error.to_string())?;
    platform.clock().advance_by(500);
    let status = platform
        .mmio_read(0x04, rhetsim_kit::mem::MemAccessSize::U32)
        .map_err(|error| error.to_string())?;
    if status != 0 {
        return Err(format!("timer expired early: status={status}"));
    }
    if platform.irq().map(|irq| irq.is_asserted()).unwrap_or(false) {
        return Err("IRQ asserted before deadline".to_string());
    }
    platform.clock().advance_by(500);
    let status = platform
        .mmio_read(0x04, rhetsim_kit::mem::MemAccessSize::U32)
        .map_err(|error| error.to_string())?;
    if status != 1 {
        return Err(format!("timer did not expire: status={status}"));
    }
    if !platform.irq().map(|irq| irq.is_asserted()).unwrap_or(false) {
        return Err("IRQ not asserted after expiry".to_string());
    }
    let count = platform
        .mmio_read(0x08, rhetsim_kit::mem::MemAccessSize::U32)
        .map_err(|error| error.to_string())?;
    if count != 1000 {
        return Err(format!("unexpected count {count}"));
    }
    platform
        .mmio_write(0x00, rhetsim_kit::mem::MemAccessSize::U32, 0)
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
        .roles
        .contains(&rhetsim_kit::ComponentRole::MmioDevice));
    assert!(class.roles.contains(&rhetsim_kit::ComponentRole::IrqSource));
    assert_eq!(class.profiles.len(), 1);
    assert_eq!(class.profiles[0].name, "timer-v1");
    let descriptor = serde_json::to_value(class.descriptor()).expect("class descriptor");
    assert!(descriptor["roles"]
        .as_array()
        .expect("roles array")
        .contains(&json!("mmio_device")));
    assert_eq!(descriptor["profiles"][0]["name"], "timer-v1");
    // ABI v1 carries roles/caps/profiles as discovery metadata, but not
    // ComponentBehavior (boot.requirements etc.).
    assert!(class.behavior.boot.is_none());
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
            let ram_base = rhetsim_component_conformance::RAM_BASE;
            platform
                .bus_write(ram_base, rhetsim_kit::mem::MemAccessSize::U32, 0x1122_3344)
                .map_err(|error| error.to_string())?;
            platform
                .bus_write(
                    ram_base + 4,
                    rhetsim_kit::mem::MemAccessSize::U32,
                    0x5566_7788,
                )
                .map_err(|error| error.to_string())?;
            platform
                .mmio_write(0x00, rhetsim_kit::mem::MemAccessSize::U64, ram_base)
                .map_err(|error| error.to_string())?;
            platform
                .mmio_write(0x08, rhetsim_kit::mem::MemAccessSize::U64, ram_base + 0x100)
                .map_err(|error| error.to_string())?;
            platform
                .mmio_write(0x10, rhetsim_kit::mem::MemAccessSize::U32, 8)
                .map_err(|error| error.to_string())?;
            platform
                .mmio_write(0x14, rhetsim_kit::mem::MemAccessSize::U32, 1)
                .map_err(|error| error.to_string())?;
            let status = platform
                .mmio_read(0x18, rhetsim_kit::mem::MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            if status != 1 {
                return Err(format!("DMA did not complete: status={status}"));
            }
            let first = platform
                .bus_read(ram_base + 0x100, rhetsim_kit::mem::MemAccessSize::U32)
                .map_err(|error| error.to_string())?;
            let second = platform
                .bus_read(ram_base + 0x104, rhetsim_kit::mem::MemAccessSize::U32)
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

#[cfg(unix)]
#[test]
fn failed_plugin_create_destroys_non_null_handle() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-cleanup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let plugin = compile_c(
        r#"
#include "rhetsim_plugin.h"
#include <string.h>
static int unit_storage;
static int create_calls = 0;
static int destroy_calls = 0;
int rh_test_create_count(void) { return create_calls; }
int rh_test_destroy_count(void) { return destroy_calls; }
static void *failing_create(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    (void)host;
    create_calls++;
    if (err != NULL) {
        err->code = RH_ERR_INVALID_CONFIG;
        const char *message = "create failed";
        size_t len = strlen(message);
        if (err->message != NULL && err->message_capacity > 0) {
            size_t copy = len < err->message_capacity ? len : err->message_capacity;
            memcpy(err->message, message, copy);
            err->message_length = copy;
        }
    }
    return &unit_storage;
}
static void cleanup_destroy(void *unit) {
    if (unit == &unit_storage) {
        destroy_calls++;
    }
}
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = failing_create,
    .destroy = cleanup_destroy,
};
static const RhClassDescV1 CLASS = {
    .struct_size = (uint32_t)sizeof(RhClassDescV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = { "fail-create-cleanup", sizeof("fail-create-cleanup") - 1 },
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
    .name = { "fail-create-cleanup", sizeof("fail-create-cleanup") - 1 },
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
        "fail_create_cleanup",
    );
    let loaded = load_plugin(&plugin).expect("load cleanup plugin");
    let class = loaded.class("fail-create-cleanup").expect("class").clone();
    let report = Conformance::new(class).config(json!({})).run();
    assert!(!report.passed(), "failing create must not pass conformance");
    let realize = report
        .cases
        .iter()
        .find(|case| case.name == "realize")
        .expect("realize case");
    assert!(
        realize.detail.contains("create failed"),
        "unexpected realize error: {}",
        realize.detail
    );
    let path = std::ffi::CString::new(plugin.to_string_lossy().as_bytes()).expect("plugin path");
    // SAFETY: the path is a valid NUL-terminated string and the handle is
    // closed below after reading the exported counter.
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    assert!(!handle.is_null(), "dlopen cleanup plugin");
    let read_counter = |name: &str| {
        let symbol = std::ffi::CString::new(name).expect("symbol");
        // SAFETY: `handle` is a live library handle and each symbol is exported
        // as `int (void)`.
        let pointer = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
        assert!(!pointer.is_null(), "dlsym {name}");
        // SAFETY: the exported symbol has C signature `int (void)`.
        let counter: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(pointer) };
        unsafe { counter() }
    };
    let creates = read_counter("rh_test_create_count");
    let destroys = read_counter("rh_test_destroy_count");
    assert!(creates >= 1, "failing create was never invoked");
    assert_eq!(
        destroys, creates,
        "every failed create must destroy its non-null handle"
    );
    unsafe { libc::dlclose(handle) };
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

fn minimal_c_plugin(ops_decl: &str, class_decl: &str, plugin_decl: &str) -> String {
    format!(
        r#"
#include "rhetsim_plugin.h"
static int dummy_unit;
static void *create_unit(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {{
    (void)id;
    (void)config;
    (void)host;
    (void)err;
    return &dummy_unit;
}}
static void destroy_unit(void *unit) {{ (void)unit; }}
{ops_decl}
{class_decl}
{plugin_decl}
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {{
    (void)host;
    (void)err;
    return &PLUGIN;
}}
"#
    )
}

const MINIMAL_OPS: &str = r#"
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = create_unit,
    .destroy = destroy_unit,
};
"#;

fn minimal_class(kind_expr: &str, ops_expr: &str) -> String {
    format!(
        r#"
static const RhClassDescV1 CLASS = {{
    .struct_size = (uint32_t)sizeof(RhClassDescV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = {kind_expr},
    .version = {{ "0.1.0", sizeof("0.1.0") - 1 }},
    .category = RH_CATEGORY_MISC,
    .roles = RH_ROLE_MMIO_DEVICE,
    .caps = 0,
    .fidelities = RH_FIDELITY_FUNCTIONAL,
    .singleton = 0,
    .concurrency = RH_CONCURRENCY_HOST_LOCKED,
    .ops = {ops_expr},
}};
"#
    )
}

#[test]
fn malformed_plugin_metadata_is_rejected_safely() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-malformed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");

    let plugin = |count: u32, classes_ptr: &str| {
        format!(
            r#"
static const RhPluginV1 PLUGIN = {{
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = {{ "malformed-plugin", sizeof("malformed-plugin") - 1 }},
    .version = {{ "0.1.0", sizeof("0.1.0") - 1 }},
    .class_count = {count},
    .classes = {classes_ptr},
}};
"#
        )
    };

    // 1. Truncated plugin structure size.
    let src = r#"
#include "rhetsim_plugin.h"
static const RhPluginV1 PLUGIN;
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host; (void)err; return &PLUGIN;
}
"#;
    let lib = compile_c(src, &include, &dir, "truncated_plugin");
    assert!(matches!(
        load_plugin(&lib).expect_err("truncated plugin"),
        PluginError::Invalid { .. }
    ));

    // 2. Non-null class count with a null class table.
    let src = minimal_c_plugin(
        MINIMAL_OPS,
        &minimal_class(r#"{ "malformed", 9 }"#, "&OPS"),
        &plugin(1, "0"),
    );
    let lib = compile_c(&src, &include, &dir, "null_classes");
    assert!(matches!(
        load_plugin(&lib).expect_err("null classes"),
        PluginError::Invalid { .. }
    ));

    // 3. Truncated ops vtable header.
    let src = minimal_c_plugin(
        r#"
static const RhUnitOpsV1 OPS = {
    .struct_size = 0,
    .create = create_unit,
    .destroy = destroy_unit,
};
"#,
        &minimal_class(r#"{ "malformed", 9 }"#, "&OPS"),
        &plugin(1, "&CLASS"),
    );
    let lib = compile_c(&src, &include, &dir, "truncated_ops");
    assert!(matches!(
        load_plugin(&lib).expect_err("truncated ops"),
        PluginError::Invalid { .. }
    ));

    // 4. Null required create/destroy function pointers.
    let src = minimal_c_plugin(
        r#"
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = 0,
    .destroy = 0,
};
"#,
        &minimal_class(r#"{ "malformed", 9 }"#, "&OPS"),
        &plugin(1, "&CLASS"),
    );
    let lib = compile_c(&src, &include, &dir, "null_ops_callbacks");
    assert!(matches!(
        load_plugin(&lib).expect_err("null ops callbacks"),
        PluginError::Invalid { .. }
    ));

    // 5. Invalid UTF-8 in class metadata.
    let src = minimal_c_plugin(
        MINIMAL_OPS,
        &minimal_class(r#"{ "\xff", 1 }"#, "&OPS"),
        &plugin(1, "&CLASS"),
    );
    let lib = compile_c(&src, &include, &dir, "invalid_utf8");
    assert!(matches!(
        load_plugin(&lib).expect_err("invalid UTF-8 kind"),
        PluginError::Invalid { .. }
    ));

    // 6. Duplicate class kinds.
    let class = minimal_class(r#"{ "malformed", 9 }"#, "&OPS");
    let classes = format!("{class}\nstatic const RhClassDescV1 CLASSES[2] = {{ CLASS, CLASS }};\n");
    let src = minimal_c_plugin(MINIMAL_OPS, &classes, &plugin(2, "CLASSES"));
    let lib = compile_c(&src, &include, &dir, "duplicate_kind");
    assert!(matches!(
        load_plugin(&lib).expect_err("duplicate class kind"),
        PluginError::Invalid { .. }
    ));

    // 7. Absurd class count is rejected before building a slice.
    let src = minimal_c_plugin(
        MINIMAL_OPS,
        &minimal_class(r#"{ "malformed", 9 }"#, "&OPS"),
        &plugin(100_000, "&CLASS"),
    );
    let lib = compile_c(&src, &include, &dir, "huge_class_count");
    assert!(matches!(
        load_plugin(&lib).expect_err("huge class count"),
        PluginError::Invalid { .. }
    ));

    // 8. Class descriptor stride smaller than the required base layout.
    let class = minimal_class(r#"{ "malformed", 9 }"#, "&OPS").replace(
        ".struct_size = (uint32_t)sizeof(RhClassDescV1),",
        ".struct_size = 16u,",
    );
    let src = minimal_c_plugin(MINIMAL_OPS, &class, &plugin(1, "&CLASS"));
    let lib = compile_c(&src, &include, &dir, "tiny_class_stride");
    assert!(matches!(
        load_plugin(&lib).expect_err("tiny class stride"),
        PluginError::Invalid { .. }
    ));

    // 9. Class descriptor stride above the host limit.
    let class = minimal_class(r#"{ "malformed", 9 }"#, "&OPS").replace(
        ".struct_size = (uint32_t)sizeof(RhClassDescV1),",
        ".struct_size = RH_MAX_CLASS_DESC_BYTES + 1u,",
    );
    let src = minimal_c_plugin(MINIMAL_OPS, &class, &plugin(1, "&CLASS"));
    let lib = compile_c(&src, &include, &dir, "huge_class_stride");
    let error = load_plugin(&lib).expect_err("huge class stride");
    match &error {
        PluginError::Invalid { message, .. } => {
            assert!(message.contains("exceeds limit"), "{message}");
        }
        other => panic!("expected PluginError::Invalid, got {other}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_callbacks_tolerate_invalid_plugin_arguments() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-hostcb-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let src = r#"
#include "rhetsim_plugin.h"

static void *checked_create(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    (void)err;
    static int unit;
    RhErrorV1 scratch = {0};
    RhStr empty = {0};
    if (host->now_ns(NULL) != 0) {
        return NULL;
    }
    host->trace_emit(NULL, empty, empty);
    if (host->dma_read(NULL, 0, NULL, 8, &scratch) != RH_ERR_INVALID_ARG) {
        return NULL;
    }
    if (host->dma_read(host->userdata, 0, NULL, 8, &scratch) != RH_ERR_INVALID_ARG) {
        return NULL;
    }
    if (host->dma_write(host->userdata, 0, NULL, 8, &scratch) != RH_ERR_INVALID_ARG) {
        return NULL;
    }
    if (host->irq_set(host->userdata, 99, 1, &scratch) != RH_ERR_INVALID_ARG) {
        return NULL;
    }
    if (host->dma_read(host->userdata, 0, NULL, 0, &scratch) != RH_ERR_DMA) {
        return NULL;
    }
    return &unit;
}
static void checked_destroy(void *unit) { (void)unit; }
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = checked_create,
    .destroy = checked_destroy,
};
static const RhClassDescV1 CLASS = {
    .struct_size = (uint32_t)sizeof(RhClassDescV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = { "hostcb-plugin", sizeof("hostcb-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .category = RH_CATEGORY_MISC,
    .roles = RH_ROLE_MMIO_DEVICE | RH_ROLE_DMA_INITIATOR,
    .caps = 0,
    .fidelities = RH_FIDELITY_FUNCTIONAL,
    .singleton = 0,
    .concurrency = RH_CONCURRENCY_HOST_LOCKED,
    .ops = &OPS,
};
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "hostcb-plugin", sizeof("hostcb-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .class_count = 1,
    .classes = &CLASS,
};
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host;
    (void)err;
    return &PLUGIN;
}
"#;
    let lib = compile_c(src, &include, &dir, "hostcb_plugin");
    let loaded = load_plugin(&lib).expect("load callback plugin");
    let class = loaded.class("hostcb-plugin").expect("class").clone();
    let report = Conformance::new(class).config(json!({})).run();
    assert!(
        report.passed(),
        "host callback plugin conformance failed:\n{}",
        report.to_json()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_dma_requires_dma_initiator_role() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-dma-role-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let src = r#"
#include "rhetsim_plugin.h"

static void *mmio_create(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    (void)err;
    static int unit;
    RhErrorV1 scratch = {0};
    uint8_t byte = 0;
    if (host->dma_read(host->userdata, 0, &byte, 1, &scratch) != RH_ERR_NOT_SUPPORTED) {
        return NULL;
    }
    if (host->dma_write(host->userdata, 0, &byte, 1, &scratch) != RH_ERR_NOT_SUPPORTED) {
        return NULL;
    }
    return &unit;
}
static void mmio_destroy(void *unit) { (void)unit; }
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = mmio_create,
    .destroy = mmio_destroy,
};
static const RhClassDescV1 CLASS = {
    .struct_size = (uint32_t)sizeof(RhClassDescV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = { "mmio-only-plugin", sizeof("mmio-only-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .category = RH_CATEGORY_MISC,
    .roles = RH_ROLE_MMIO_DEVICE,
    .caps = 0,
    .fidelities = RH_FIDELITY_FUNCTIONAL,
    .singleton = 0,
    .concurrency = RH_CONCURRENCY_HOST_LOCKED,
    .ops = &OPS,
};
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "mmio-only-plugin", sizeof("mmio-only-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .class_count = 1,
    .classes = &CLASS,
};
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host;
    (void)err;
    return &PLUGIN;
}
"#;
    let lib = compile_c(src, &include, &dir, "mmio_only_plugin");
    let loaded = load_plugin(&lib).expect("load MMIO-only plugin");
    let class = loaded.class("mmio-only-plugin").expect("class").clone();
    let report = Conformance::new(class).config(json!({})).run();
    assert!(
        report.passed(),
        "MMIO-only plugin should load and reject DMA callbacks:\n{}",
        report.to_json()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn schema_without_validator_is_discovery_only_and_conformance_rejects_strict_schema() {
    let dir =
        std::env::temp_dir().join(format!("rhetsim-plugin-schema-only-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let src = r#"
#include "rhetsim_plugin.h"
#define RH_STR_LITERAL(value) { (value), sizeof(value) - 1 }
static int dummy_unit;
static void *create_unit(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    (void)host;
    (void)err;
    return &dummy_unit;
}
static void destroy_unit(void *unit) { (void)unit; }
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = create_unit,
    .destroy = destroy_unit,
};
static const char SCHEMA[] =
    "{\"$schema\":\"http://json-schema.org/draft-07/schema#\","
    "\"type\":\"object\","
    "\"properties\":{\"period_ns\":{\"type\":\"integer\"}},"
    "\"additionalProperties\":false}";
static const RhClassDescV1 CLASS = {
    .struct_size = (uint32_t)sizeof(RhClassDescV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = RH_STR_LITERAL("schema-only-plugin"),
    .version = RH_STR_LITERAL("0.1.0"),
    .category = RH_CATEGORY_MISC,
    .roles = RH_ROLE_MMIO_DEVICE,
    .caps = 0,
    .fidelities = RH_FIDELITY_FUNCTIONAL,
    .singleton = 0,
    .concurrency = RH_CONCURRENCY_HOST_LOCKED,
    .config_schema = RH_STR_LITERAL(SCHEMA),
    .ops = &OPS,
};
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = RH_STR_LITERAL("schema-only-plugin"),
    .version = RH_STR_LITERAL("0.1.0"),
    .class_count = 1,
    .classes = &CLASS,
};
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host;
    (void)err;
    return &PLUGIN;
}
"#;
    let lib = compile_c(src, &include, &dir, "schema_only_plugin");
    let loaded = load_plugin(&lib).expect("schema-only plugin loads");
    let class = loaded.class("schema-only-plugin").expect("class").clone();
    assert!(class
        .schema_json
        .as_ref()
        .is_some_and(|schema| schema["additionalProperties"] == json!(false)));
    // Without validate_config the host only checks JSON object shape; the
    // schema is discovery/conformance metadata, not a host-run validator.
    assert!(
        class.validate_config_value(&json!({"unknown": 1})).is_ok(),
        "host must not execute JSON Schema when validate_config is absent"
    );
    let shape_error = class
        .validate_config_value(&json!(["not", "an", "object"]))
        .expect_err("non-object config shape rejected");
    assert!(
        shape_error.contains("config must be a JSON object"),
        "{shape_error}"
    );
    let report = Conformance::new(class).config(json!({"unknown": 1})).run();
    assert!(
        !report.passed(),
        "strict schema without validate_config must fail conformance:\n{}",
        report.to_json()
    );
    let config_case = report
        .cases
        .iter()
        .find(|case| case.name == "config")
        .expect("config case");
    assert!(
        config_case
            .detail
            .contains("unknown config field was accepted"),
        "{}",
        config_case.detail
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn analytical_fidelity_plugin_is_rejected_at_load() {
    let dir =
        std::env::temp_dir().join(format!("rhetsim-plugin-analytical-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let src = r#"
#include "rhetsim_plugin.h"
static int dummy_unit;
static void *create_unit(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    (void)host;
    (void)err;
    return &dummy_unit;
}
static void destroy_unit(void *unit) { (void)unit; }
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = create_unit,
    .destroy = destroy_unit,
};
static const RhClassDescV1 CLASS = {
    .struct_size = (uint32_t)sizeof(RhClassDescV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = { "analytical-plugin", sizeof("analytical-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .category = RH_CATEGORY_MISC,
    .roles = RH_ROLE_MMIO_DEVICE,
    .caps = 0,
    .fidelities = RH_FIDELITY_FUNCTIONAL | RH_FIDELITY_ANALYTICAL,
    .singleton = 0,
    .concurrency = RH_CONCURRENCY_HOST_LOCKED,
    .ops = &OPS,
};
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "analytical-plugin", sizeof("analytical-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .class_count = 1,
    .classes = &CLASS,
};
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host;
    (void)err;
    return &PLUGIN;
}
"#;
    let lib = compile_c(src, &include, &dir, "analytical_plugin");
    let error = load_plugin(&lib).expect_err("analytical plugin without models must be rejected");
    match &error {
        PluginError::Invalid { message, .. } => {
            assert!(
                message.contains("ABI v1 supports only functional fidelity (declared 'analytical'); non-functional models require ABI v2"),
                "{message}"
            );
        }
        other => panic!("expected PluginError::Invalid, got {other}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn plugin_role_mask_matches_supported_v1_roles() {
    use rhetsim_kit::class::ComponentRole;
    use rhetsim_plugin_abi::{
        RH_ROLE_DMA_INITIATOR, RH_ROLE_IRQ_SOURCE, RH_ROLE_MEMORY, RH_ROLE_MMIO_DEVICE,
    };

    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-roles-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let plugin_decl = r#"
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "role-plugin", sizeof("role-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .class_count = 1,
    .classes = &CLASS,
};
"#;

    for (index, (bit, role)) in [
        (RH_ROLE_MMIO_DEVICE, ComponentRole::MmioDevice),
        (RH_ROLE_IRQ_SOURCE, ComponentRole::IrqSource),
        (RH_ROLE_DMA_INITIATOR, ComponentRole::DmaInitiator),
        (RH_ROLE_MEMORY, ComponentRole::Memory),
    ]
    .into_iter()
    .enumerate()
    {
        let class = minimal_class(r#"{ "role-plugin", 11 }"#, "&OPS").replace(
            ".roles = RH_ROLE_MMIO_DEVICE,",
            &format!(".roles = {bit:#x}u,"),
        );
        let src = minimal_c_plugin(MINIMAL_OPS, &class, plugin_decl);
        let lib = compile_c(&src, &include, &dir, &format!("supported_role_{index}"));
        let loaded = load_plugin(&lib).unwrap_or_else(|error| panic!("role bit {bit:#x}: {error}"));
        let class = loaded.class("role-plugin").expect("loaded role class");
        assert_eq!(class.roles, vec![role], "role bit {bit:#x}");
    }

    for (index, bit) in [
        1u32 << 2,
        1 << 4,
        1 << 6,
        1 << 7,
        1 << 8,
        1 << 9,
        1 << 10,
        1 << 11,
        1 << 12,
        1 << 13,
        1 << 14,
        1 << 15,
        1 << 20,
    ]
    .into_iter()
    .enumerate()
    {
        let class = minimal_class(r#"{ "role-plugin", 11 }"#, "&OPS").replace(
            ".roles = RH_ROLE_MMIO_DEVICE,",
            &format!(".roles = {bit:#x}u,"),
        );
        let src = minimal_c_plugin(MINIMAL_OPS, &class, plugin_decl);
        let lib = compile_c(&src, &include, &dir, &format!("unsupported_role_{index}"));
        let error = load_plugin(&lib).expect_err("unsupported role bit must be rejected");
        match &error {
            PluginError::Invalid { message, .. } => {
                assert!(
                    message.contains("unsupported role bits"),
                    "role bit {bit:#x}: {message}"
                );
            }
            other => panic!("expected PluginError::Invalid for role bit {bit:#x}, got {other}"),
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn plugin_profiles_metadata_is_loaded_from_json() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-profiles-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let class = minimal_class(r#"{ "profiled-plugin", 15 }"#, "&OPS").replace(
        ".ops = &OPS,",
        r#".ops = &OPS,
    .profiles = { "[{\"name\":\"demo-v1\",\"aliases\":[\"demo\"],\"summary\":\"Demo profile\"},{\"name\":\"demo-v2\"}]", sizeof("[{\"name\":\"demo-v1\",\"aliases\":[\"demo\"],\"summary\":\"Demo profile\"},{\"name\":\"demo-v2\"}]") - 1 },"#,
    );
    let src = minimal_c_plugin(
        MINIMAL_OPS,
        &class,
        r#"
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "profiled-plugin", sizeof("profiled-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .class_count = 1,
    .classes = &CLASS,
};
"#,
    );
    let lib = compile_c(&src, &include, &dir, "profiled_plugin");
    let loaded = load_plugin(&lib).expect("load profiled plugin");
    let class = loaded.class("profiled-plugin").expect("class");
    assert_eq!(class.profiles.len(), 2);
    assert_eq!(class.profiles[0].name, "demo-v1");
    assert_eq!(class.profiles[0].aliases, vec!["demo".to_string()]);
    assert_eq!(class.profiles[0].summary, "Demo profile");
    assert_eq!(class.profiles[1].name, "demo-v2");
    assert!(class.profiles[1].aliases.is_empty());
    assert!(class.profiles[1].summary.is_empty());

    let bad = minimal_class(r#"{ "bad-profiles", 12 }"#, "&OPS").replace(
        ".ops = &OPS,",
        r#".ops = &OPS,
    .profiles = { "not-json", sizeof("not-json") - 1 },"#,
    );
    let src = minimal_c_plugin(
        MINIMAL_OPS,
        &bad,
        r#"
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "bad-profiles", sizeof("bad-profiles") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .class_count = 1,
    .classes = &CLASS,
};
"#,
    );
    let lib = compile_c(&src, &include, &dir, "bad_profiles_plugin");
    assert!(matches!(
        load_plugin(&lib).expect_err("invalid profiles JSON"),
        PluginError::Invalid { .. }
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_smaller_class_descriptor_layout_remains_loadable() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-legacy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let src = r#"
#include "rhetsim_plugin.h"
typedef struct LegacyClassDescV1 {
    uint32_t struct_size;
    uint32_t abi_major;
    uint32_t abi_minor;
    RhStr kind;
    RhStr version;
    uint32_t category;
    uint32_t roles;
    uint32_t caps;
    uint32_t fidelities;
    uint32_t singleton;
    uint32_t concurrency;
    RhStr config_schema;
    RhStr irq_ports;
    const RhUnitOpsV1 *ops;
} LegacyClassDescV1;
_Static_assert(sizeof(LegacyClassDescV1) == sizeof(RhClassDescV1) - sizeof(RhStr),
    "legacy layout must be the v1 base layout");
static int unit_a;
static int unit_b;
static void *create_a(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id; (void)config; (void)host; (void)err; return &unit_a;
}
static void *create_b(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id; (void)config; (void)host; (void)err; return &unit_b;
}
static void destroy_unit(void *unit) { (void)unit; }
static const RhUnitOpsV1 OPS_A = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = create_a,
    .destroy = destroy_unit,
};
static const RhUnitOpsV1 OPS_B = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = create_b,
    .destroy = destroy_unit,
};
static const LegacyClassDescV1 CLASSES[2] = {
    {
        .struct_size = (uint32_t)sizeof(LegacyClassDescV1),
        .abi_major = RH_PLUGIN_ABI_MAJOR,
        .abi_minor = RH_PLUGIN_ABI_MINOR,
        .kind = { "legacy-a", 8 },
        .version = { "0.1.0", 5 },
        .category = RH_CATEGORY_MISC,
        .roles = RH_ROLE_MMIO_DEVICE,
        .caps = 0,
        .fidelities = RH_FIDELITY_FUNCTIONAL,
        .singleton = 0,
        .concurrency = RH_CONCURRENCY_HOST_LOCKED,
        .ops = &OPS_A,
    },
    {
        .struct_size = (uint32_t)sizeof(LegacyClassDescV1),
        .abi_major = RH_PLUGIN_ABI_MAJOR,
        .abi_minor = RH_PLUGIN_ABI_MINOR,
        .kind = { "legacy-b", 8 },
        .version = { "0.1.0", 5 },
        .category = RH_CATEGORY_MISC,
        .roles = RH_ROLE_MMIO_DEVICE,
        .caps = 0,
        .fidelities = RH_FIDELITY_FUNCTIONAL,
        .singleton = 0,
        .concurrency = RH_CONCURRENCY_HOST_LOCKED,
        .ops = &OPS_B,
    },
};
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "legacy-plugin", 13 },
    .version = { "0.1.0", 5 },
    .class_count = 2,
    .classes = (const RhClassDescV1 *)CLASSES,
};
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host; (void)err; return &PLUGIN;
}
"#;
    let lib = compile_c(src, &include, &dir, "legacy_plugin");
    let loaded = load_plugin(&lib).expect("load legacy plugin");
    assert_eq!(loaded.classes.len(), 2);
    let first = loaded.class("legacy-a").expect("legacy-a class");
    assert!(first.profiles.is_empty());
    assert_eq!(first.source, ComponentSource::External);
    let second = loaded.class("legacy-b").expect("legacy-b class");
    assert!(second.profiles.is_empty());

    let truncated = r#"
#include "rhetsim_plugin.h"
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = 0,
    .destroy = 0,
};
static const RhClassDescV1 CLASS = {
    .struct_size = 8,
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = { "truncated-class", 15 },
    .version = { "0.1.0", 5 },
    .ops = &OPS,
};
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "truncated-class-plugin", 22 },
    .version = { "0.1.0", 5 },
    .class_count = 1,
    .classes = &CLASS,
};
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host; (void)err; return &PLUGIN;
}
"#;
    let lib = compile_c(truncated, &include, &dir, "truncated_class_plugin");
    assert!(matches!(
        load_plugin(&lib).expect_err("truncated class descriptor"),
        PluginError::Invalid { .. }
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn plugin_entry_forged_error_buffer_is_ignored() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-entry-err-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let src = r#"
#include "rhetsim_plugin.h"
#include <stdint.h>
#include <stddef.h>
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host;
    if (err != NULL) {
        err->code = RH_ERR_INVALID_CONFIG;
        err->message = (char *)(uintptr_t)1;
        err->message_capacity = (size_t)-1;
        err->message_length = (size_t)-1;
    }
    return NULL;
}
"#;
    let lib = compile_c(src, &include, &dir, "forged_entry_error");
    let error = load_plugin(&lib).expect_err("forged entry error buffer");
    match &error {
        PluginError::Invalid { message, .. } => {
            assert!(message.contains("plugin entry returned null"), "{message}");
        }
        other => panic!("expected PluginError::Invalid, got {other}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_callbacks_reject_oversized_lengths_and_pointer_overflows() {
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-plugin-hostcb-limits-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let src = r#"
#include "rhetsim_plugin.h"
#include <stdint.h>
#include <stddef.h>

static int dummy_unit;

static int check_callbacks(const RhHostUnitV1 *host) {
    RhErrorV1 scratch = {0};
    RhStr invalid = { (const char *)(uintptr_t)1, (size_t)-1 };
    RhStr empty = {0};
    uint8_t byte = 0;
    host->trace_emit(NULL, empty, empty);
    if (host->now_ns(NULL) != 0) {
        return 0;
    }
    host->trace_emit(host->userdata, invalid, empty);
    host->trace_emit(host->userdata, empty, invalid);
    host->trace_emit(host->userdata, invalid, invalid);
    if (host->dma_read(host->userdata, 0, NULL, 8, &scratch) != RH_ERR_INVALID_ARG) {
        return 0;
    }
    if (host->dma_write(host->userdata, 0, NULL, 8, &scratch) != RH_ERR_INVALID_ARG) {
        return 0;
    }
    if (host->dma_read(host->userdata, 0, &byte, (size_t)RH_MAX_DMA_BYTES + 1, &scratch) != RH_ERR_INVALID_ARG) {
        return 0;
    }
    if (host->dma_write(host->userdata, 0, &byte, (size_t)RH_MAX_DMA_BYTES + 1, &scratch) != RH_ERR_INVALID_ARG) {
        return 0;
    }
    if (host->dma_read(host->userdata, 0, (uint8_t *)(uintptr_t)(UINTPTR_MAX - 3), 8, &scratch) != RH_ERR_INVALID_ARG) {
        return 0;
    }
    if (host->dma_write(host->userdata, 0, (const uint8_t *)(uintptr_t)(UINTPTR_MAX - 3), 8, &scratch) != RH_ERR_INVALID_ARG) {
        return 0;
    }
    if (host->dma_read(host->userdata, UINT64_MAX - 3, &byte, 8, &scratch) != RH_ERR_ADDRESS) {
        return 0;
    }
    if (host->dma_write(host->userdata, UINT64_MAX - 3, &byte, 8, &scratch) != RH_ERR_ADDRESS) {
        return 0;
    }
    RhErrorV1 forged = {
        .code = 0,
        .message = (char *)(uintptr_t)1,
        .message_capacity = (size_t)-1,
        .message_length = 0,
    };
    if (host->dma_read(host->userdata, UINT64_MAX - 3, &byte, 8, &forged) != RH_ERR_ADDRESS) {
        return 0;
    }
    // Host callbacks only write through the host-owned error buffer for the
    // active plugin call; a forged/plugin-local pointer is left untouched.
    if (forged.code != 0 || forged.message_length != 0) {
        return 0;
    }
    if (host->dma_read(host->userdata, 0, NULL, 0, &scratch) != RH_ERR_DMA) {
        return 0;
    }
    if (host->irq_set(host->userdata, 99, 1, &scratch) != RH_ERR_INVALID_ARG) {
        return 0;
    }
    return 1;
}

static void *checked_create(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    (void)err;
    if (host == NULL || !check_callbacks(host)) {
        return NULL;
    }
    return &dummy_unit;
}
static void checked_destroy(void *unit) { (void)unit; }
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = checked_create,
    .destroy = checked_destroy,
};
static const RhClassDescV1 CLASS = {
    .struct_size = (uint32_t)sizeof(RhClassDescV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = { "hostcb-limits-plugin", sizeof("hostcb-limits-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .category = RH_CATEGORY_MISC,
    .roles = RH_ROLE_MMIO_DEVICE | RH_ROLE_DMA_INITIATOR,
    .caps = 0,
    .fidelities = RH_FIDELITY_FUNCTIONAL,
    .singleton = 0,
    .concurrency = RH_CONCURRENCY_HOST_LOCKED,
    .ops = &OPS,
};
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "hostcb-limits-plugin", sizeof("hostcb-limits-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .class_count = 1,
    .classes = &CLASS,
};
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)err;
    RhStr invalid = { (const char *)(uintptr_t)1, (size_t)-1 };
    host->log(RH_LOG_INFO, invalid);
    return &PLUGIN;
}
"#;
    let lib = compile_c(src, &include, &dir, "hostcb_limits_plugin");
    let loaded = load_plugin(&lib).expect("load host callback limits plugin");
    let class = loaded.class("hostcb-limits-plugin").expect("class").clone();
    let report = Conformance::new(class).config(json!({})).run();
    assert!(
        report.passed(),
        "host callback limits plugin failed:\n{}",
        report.to_json()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_callbacks_treat_forged_userdata_and_error_pointers_as_opaque() {
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-plugin-hostcb-forged-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let src = r#"
#include "rhetsim_plugin.h"
#include <stdint.h>
#include <stddef.h>

static int dummy_unit;

static void *opaque_create(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    (void)err;
    if (host == NULL || host->userdata == NULL) {
        return NULL;
    }
    void *forged_userdata = (void *)(uintptr_t)1;
    RhErrorV1 *forged_error = (RhErrorV1 *)(uintptr_t)1;
    RhStr text = { "probe", 5 };
    if (host->now_ns(forged_userdata) != 0) {
        return NULL;
    }
    host->trace_emit(forged_userdata, text, text);
    if (host->dma_read(forged_userdata, 0, NULL, 8, forged_error) != RH_ERR_INVALID_ARG) {
        return NULL;
    }
    if (host->dma_write(forged_userdata, 0, NULL, 8, forged_error) != RH_ERR_INVALID_ARG) {
        return NULL;
    }
    if (host->irq_set(forged_userdata, 0, 1, forged_error) != RH_ERR_INVALID_ARG) {
        return NULL;
    }
    // A valid userdata with an arbitrary error pointer must not be
    // dereferenced by host callbacks; only the return code is observable.
    if (host->dma_read(host->userdata, 0, NULL, 8, forged_error) != RH_ERR_INVALID_ARG) {
        return NULL;
    }
    if (host->dma_write(host->userdata, 0, NULL, 8, forged_error) != RH_ERR_INVALID_ARG) {
        return NULL;
    }
    if (host->irq_set(host->userdata, 0, 1, forged_error) != RH_ERR_IRQ) {
        return NULL;
    }
    if (host->dma_read(host->userdata, 0, NULL, 0, forged_error) != RH_ERR_DMA) {
        return NULL;
    }
    return &dummy_unit;
}
static void opaque_destroy(void *unit) { (void)unit; }
static const RhUnitOpsV1 OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = opaque_create,
    .destroy = opaque_destroy,
};
static const RhClassDescV1 CLASS = {
    .struct_size = (uint32_t)sizeof(RhClassDescV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = { "opaque-hostcb-plugin", sizeof("opaque-hostcb-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .category = RH_CATEGORY_MISC,
    .roles = RH_ROLE_MMIO_DEVICE | RH_ROLE_IRQ_SOURCE | RH_ROLE_DMA_INITIATOR,
    .caps = RH_CAP_IRQ_SOURCE,
    .fidelities = RH_FIDELITY_FUNCTIONAL,
    .singleton = 0,
    .concurrency = RH_CONCURRENCY_HOST_LOCKED,
    .ops = &OPS,
    .irq_ports = { "irq", sizeof("irq") - 1 },
};
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "opaque-hostcb-plugin", sizeof("opaque-hostcb-plugin") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .class_count = 1,
    .classes = &CLASS,
};
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host;
    (void)err;
    return &PLUGIN;
}
"#;
    let lib = compile_c(src, &include, &dir, "opaque_hostcb_plugin");
    let loaded = load_plugin(&lib).expect("load opaque host callback plugin");
    let class = loaded.class("opaque-hostcb-plugin").expect("class").clone();
    let report = Conformance::new(class).config(json!({})).run();
    assert!(
        report.passed(),
        "opaque host callback plugin failed:\n{}",
        report.to_json()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn loader_rejects_invalid_semver_and_abi_minor_mismatch() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-semver-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");

    let plugin_decl = |version: &str| {
        format!(
            r#"
static const RhPluginV1 PLUGIN = {{
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = {{ "semver-plugin", sizeof("semver-plugin") - 1 }},
    .version = {{ "{version}", sizeof("{version}") - 1 }},
    .class_count = 1,
    .classes = &CLASS,
}};
"#
        )
    };

    let src = minimal_c_plugin(
        MINIMAL_OPS,
        &minimal_class(r#"{ "semver-class", 12 }"#, "&OPS"),
        &plugin_decl("1.2"),
    );
    let lib = compile_c(&src, &include, &dir, "bad_plugin_semver");
    let error = load_plugin(&lib).expect_err("invalid plugin SemVer");
    match &error {
        PluginError::Invalid { message, .. } => {
            assert!(
                message.contains("plugin version '1.2' is not valid SemVer"),
                "{message}"
            );
        }
        other => panic!("expected PluginError::Invalid, got {other}"),
    }

    let bad_class = minimal_class(r#"{ "semver-class", 12 }"#, "&OPS").replace(
        ".version = { \"0.1.0\", sizeof(\"0.1.0\") - 1 },",
        ".version = { \"1.2\", sizeof(\"1.2\") - 1 },",
    );
    let src = minimal_c_plugin(MINIMAL_OPS, &bad_class, &plugin_decl("0.1.0"));
    let lib = compile_c(&src, &include, &dir, "bad_class_semver");
    let error = load_plugin(&lib).expect_err("invalid class SemVer");
    match &error {
        PluginError::Invalid { message, .. } => {
            assert!(
                message.contains("class 'semver-class': version '1.2' is not valid SemVer"),
                "{message}"
            );
        }
        other => panic!("expected PluginError::Invalid, got {other}"),
    }

    let minor_mismatch = plugin_decl("0.1.0").replace(
        ".abi_minor = RH_PLUGIN_ABI_MINOR,",
        ".abi_minor = RH_PLUGIN_ABI_MINOR + 1,",
    );
    let src = minimal_c_plugin(
        MINIMAL_OPS,
        &minimal_class(r#"{ "semver-class", 12 }"#, "&OPS"),
        &minor_mismatch,
    );
    let lib = compile_c(&src, &include, &dir, "newer_minor_plugin");
    let error = load_plugin(&lib).expect_err("newer ABI minor");
    assert!(
        matches!(error, PluginError::Version { .. }),
        "expected PluginError::Version, got {error}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn plugin_call_error_buffers_are_ignored_when_forged() {
    let dir = std::env::temp_dir().join(format!("rhetsim-plugin-call-err-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let include = support::repo_root().join("foundation/rhetsim-plugin-abi/include");
    let src = r#"
#include "rhetsim_plugin.h"
#include <stdint.h>
#include <stddef.h>

static int dummy_unit;
static char forged_host_buffer[64];

static void forge_error(RhErrorV1 *err) {
    if (err != NULL) {
        err->code = RH_ERR_INVALID_CONFIG;
        err->message = (char *)(uintptr_t)1;
        err->message_capacity = (size_t)-1;
        err->message_length = (size_t)-1;
    }
}

static int forge_validate(RhStr config, RhErrorV1 *err) {
    (void)config;
    forge_error(err);
    return RH_ERR_INVALID_CONFIG;
}

static void *forge_create(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    (void)host;
    forge_error(err);
    return NULL;
}

static void *good_create(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    (void)host;
    (void)err;
    return &dummy_unit;
}

static int forge_reset(void *unit, RhErrorV1 *err) {
    (void)unit;
    forge_error(err);
    return RH_ERR_INVALID_CONFIG;
}

static void *host_call_create(RhStr id, RhStr config, const RhHostUnitV1 *host, RhErrorV1 *err) {
    (void)id;
    (void)config;
    char *original_message = err->message;
    for (size_t i = 0; i < sizeof(forged_host_buffer); ++i) {
        forged_host_buffer[i] = 'Z';
    }
    err->message = forged_host_buffer;
    err->message_capacity = sizeof(forged_host_buffer);
    err->message_length = 0;
    unsigned char byte = 0;
    (void)host->dma_read(host->userdata, UINT64_MAX - 3, &byte, 8, err);
    int corrupted = forged_host_buffer[0] != 'Z';
    err->message = original_message;
    err->message_capacity = 4096;
    err->message_length = 0;
    (void)host->dma_read(host->userdata, UINT64_MAX - 3, &byte, 8, err);
    if (err->message_length != 0) {
        corrupted = 1;
    }
    err->code = 0;
    err->message_length = 0;
    return corrupted ? NULL : &dummy_unit;
}

static void destroy_unit(void *unit) { (void)unit; }

static const RhUnitOpsV1 OPS_CREATE = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = forge_create,
    .destroy = destroy_unit,
};
static const RhUnitOpsV1 OPS_VALIDATE = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = good_create,
    .destroy = destroy_unit,
    .validate_config = forge_validate,
};
static const RhUnitOpsV1 OPS_RESET = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = good_create,
    .destroy = destroy_unit,
    .reset = forge_reset,
};
static const RhUnitOpsV1 OPS_HOST_CALL = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = host_call_create,
    .destroy = destroy_unit,
};
static const RhClassDescV1 CLASSES[4] = {
    {
        .struct_size = (uint32_t)sizeof(RhClassDescV1),
        .abi_major = RH_PLUGIN_ABI_MAJOR,
        .abi_minor = RH_PLUGIN_ABI_MINOR,
        .kind = { "forged-create", sizeof("forged-create") - 1 },
        .version = { "0.1.0", sizeof("0.1.0") - 1 },
        .category = RH_CATEGORY_MISC,
        .roles = RH_ROLE_MMIO_DEVICE,
        .caps = 0,
        .fidelities = RH_FIDELITY_FUNCTIONAL,
        .singleton = 0,
        .concurrency = RH_CONCURRENCY_HOST_LOCKED,
        .ops = &OPS_CREATE,
    },
    {
        .struct_size = (uint32_t)sizeof(RhClassDescV1),
        .abi_major = RH_PLUGIN_ABI_MAJOR,
        .abi_minor = RH_PLUGIN_ABI_MINOR,
        .kind = { "forged-validate", sizeof("forged-validate") - 1 },
        .version = { "0.1.0", sizeof("0.1.0") - 1 },
        .category = RH_CATEGORY_MISC,
        .roles = RH_ROLE_MMIO_DEVICE,
        .caps = 0,
        .fidelities = RH_FIDELITY_FUNCTIONAL,
        .singleton = 0,
        .concurrency = RH_CONCURRENCY_HOST_LOCKED,
        .ops = &OPS_VALIDATE,
    },
    {
        .struct_size = (uint32_t)sizeof(RhClassDescV1),
        .abi_major = RH_PLUGIN_ABI_MAJOR,
        .abi_minor = RH_PLUGIN_ABI_MINOR,
        .kind = { "forged-reset", sizeof("forged-reset") - 1 },
        .version = { "0.1.0", sizeof("0.1.0") - 1 },
        .category = RH_CATEGORY_MISC,
        .roles = RH_ROLE_MMIO_DEVICE,
        .caps = 0,
        .fidelities = RH_FIDELITY_FUNCTIONAL,
        .singleton = 0,
        .concurrency = RH_CONCURRENCY_HOST_LOCKED,
        .ops = &OPS_RESET,
    },
    {
        .struct_size = (uint32_t)sizeof(RhClassDescV1),
        .abi_major = RH_PLUGIN_ABI_MAJOR,
        .abi_minor = RH_PLUGIN_ABI_MINOR,
        .kind = { "forged-host-call", sizeof("forged-host-call") - 1 },
        .version = { "0.1.0", sizeof("0.1.0") - 1 },
        .category = RH_CATEGORY_MISC,
        .roles = RH_ROLE_MMIO_DEVICE,
        .caps = 0,
        .fidelities = RH_FIDELITY_FUNCTIONAL,
        .singleton = 0,
        .concurrency = RH_CONCURRENCY_HOST_LOCKED,
        .ops = &OPS_HOST_CALL,
    },
};
static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = { "forged-call-errors", sizeof("forged-call-errors") - 1 },
    .version = { "0.1.0", sizeof("0.1.0") - 1 },
    .class_count = 4,
    .classes = CLASSES,
};
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    (void)host;
    (void)err;
    return &PLUGIN;
}
"#;
    let lib = compile_c(src, &include, &dir, "forged_call_errors");
    let loaded = load_plugin(&lib).expect("load forged error plugin");

    let validate_class = loaded.class("forged-validate").expect("class").clone();
    let config_error = validate_class
        .validate_config_value(&json!({}))
        .expect_err("forged validate error");
    assert!(
        config_error.contains("error code 2"),
        "unexpected config error: {config_error}"
    );
    let create_class = loaded.class("forged-create").expect("class").clone();
    let report = Conformance::new(create_class).config(json!({})).run();
    assert!(!report.passed(), "forged create error unexpectedly passed");
    let realize = report
        .cases
        .iter()
        .find(|case| case.name == "realize")
        .expect("realize case");
    assert!(
        realize.detail.contains("plugin create returned null"),
        "unexpected realize error: {}",
        realize.detail
    );

    let reset_class = loaded.class("forged-reset").expect("class").clone();
    let report = Conformance::new(reset_class).config(json!({})).run();
    assert!(!report.passed(), "forged reset error unexpectedly passed");
    let reset = report
        .cases
        .iter()
        .find(|case| case.name == "reset")
        .expect("reset case");
    assert!(
        reset.detail.contains("plugin error code 2"),
        "unexpected reset error: {}",
        reset.detail
    );

    let host_call_class = loaded.class("forged-host-call").expect("class").clone();
    let report = Conformance::new(host_call_class).config(json!({})).run();
    assert!(
        report.passed(),
        "host callback accepted a forged error buffer:\n{}",
        report.to_json()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ── Boundary DMA port binding, role enforcement and static/dynamic parity ──

fn dma_test_manifest(port_id: &str) -> ExpandedManifest {
    let unit = |id: &str, kind: &str, config: serde_json::Value| ExpandedUnit {
        id: id.to_string(),
        kind: kind.to_string(),
        backend: BackendKind::default(),
        timing: TimingKind::default(),
        fidelity: None,
        config,
        execution: None,
        depends_on: Vec::new(),
    };
    let side = |domain: &str| BoundarySideDesc {
        domain: domain.to_string(),
        view: None,
        bus: None,
        window_base: 0,
        window_size: 0,
        irq: None,
        irq_sink: None,
    };
    let root = DomainDesc {
        id: "root".to_string(),
        parent: None,
        execution: ExecutionBinding::Inherit,
        always_on: false,
        boot: None,
        units: vec![unit(
            "dram0",
            "rhetsim-mem-dram",
            json!({"size": 4096, "base": 0x8000_0000u64}),
        )],
        buses: vec![BusDesc::Mem {
            id: "sys".to_string(),
            overlap: false,
            initiators: Vec::new(),
            targets: vec![MemTargetDesc {
                unit: "dram0".to_string(),
                base: 0x8000_0000,
                size: None,
                visible_to: None,
            }],
        }],
        initial_power: Default::default(),
        wake: Vec::new(),
        shared_devices: None,
        clock: None,
    };
    let dev0 = DomainDesc {
        id: "dev0".to_string(),
        parent: Some("root".to_string()),
        execution: ExecutionBinding::Passive,
        always_on: false,
        boot: None,
        units: vec![unit("dma0", "fixture-plugin-dma", json!({}))],
        buses: Vec::new(),
        initial_power: Default::default(),
        wake: Vec::new(),
        shared_devices: None,
        clock: None,
    };
    let translation = BoundaryDesc {
        id: "smmu0".to_string(),
        kind: BoundaryKind::TranslationDomain,
        owner: BoundaryOwner::Platform,
        sync: BoundarySync::default(),
        declarative: false,
        sides: vec![side("root"), side("dev0")],
        dma_ports: vec![DmaPortDesc {
            id: port_id.to_string(),
            requester_side: BoundarySideId::B,
            target_side: BoundarySideId::A,
            stream_id: 7,
            target_bus: Some("sys".to_string()),
            translation: Some("smmu0".to_string()),
            identity: false,
            priority: None,
        }],
        translation: Some(TranslationDomainDesc {
            streams: vec![StreamDesc {
                id: 7,
                domain: Some("dev0".to_string()),
            }],
            mappings: vec![TranslationMapDesc {
                stream: 7,
                iova_start: 0x1000,
                iova_end: 0x2000,
                pa_start: 0x8000_0000,
                perms: IommuPermsDesc::Rw,
            }],
            default_domain: None,
            ats: false,
            pri: false,
        }),
        ..BoundaryDesc::default()
    };
    ExpandedManifest {
        schema_version: EXPANDED_SCHEMA_VERSION,
        name: "plugin-dma-port".to_string(),
        boot: Default::default(),
        domains: vec![root, dev0],
        boundaries: vec![translation],
        power_grants: Vec::new(),
        profile: None,
        slots: Vec::new(),
        slot_templates: Vec::new(),
        domain_templates: Vec::new(),
    }
}

fn realize_dma_platform(
    port_id: &str,
    dma_class: ComponentClass,
) -> Result<rhetsim_realizer::Platform, String> {
    let mut catalog = ComponentCatalog::new();
    catalog
        .insert(rhetsim_mem_dram::dram_class().expect("dram class"))
        .expect("insert dram class");
    catalog.insert(dma_class).expect("insert dma class");
    Realizer::with_catalog(Arc::new(catalog))
        .realize_expanded(&dma_test_manifest(port_id), Path::new("."))
        .map_err(|error| error.to_string())
}

fn unit_mmio_write(unit: &dyn Unit, offset: u64, value: u64, size: MemAccessSize) {
    let target = unit
        .capability::<MemTargetCapability>()
        .expect("unit memory target");
    target
        .write(offset, size, value)
        .unwrap_or_else(|error| panic!("MMIO write at {offset:#x}: {error}"));
}

fn unit_mmio_read(unit: &dyn Unit, offset: u64, size: MemAccessSize) -> u64 {
    let target = unit
        .capability::<MemTargetCapability>()
        .expect("unit memory target");
    target
        .read(offset, size)
        .unwrap_or_else(|error| panic!("MMIO read at {offset:#x}: {error}"))
}

#[test]
fn plugin_dma_binds_translated_boundary_port_and_matches_static_class() {
    let library = fixture_library();
    let plugin = load_plugin(&library).expect("load fixture plugin");
    let dynamic = plugin
        .class("fixture-plugin-dma")
        .expect("dynamic DMA class")
        .clone();
    let static_class = rhetsim_plugin_timer_fixture::static_dma_class().expect("static DMA class");

    let mut outcomes = Vec::new();
    for (label, class) in [("dynamic", dynamic), ("static", static_class)] {
        let platform = realize_dma_platform("dev0.dma0.dma", class)
            .unwrap_or_else(|error| panic!("{label}: realize failed: {error}"));
        let unit = platform
            .unit(&UnitId::new("dev0.dma0"))
            .expect("dev0.dma0 unit");
        let dram = platform.host_memory("dram0").expect("dram0 host memory");
        dram.write_bytes(0, &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88])
            .expect("seed source");
        dram.write_bytes(0x100, &[0u8; 8])
            .expect("clear destination");

        {
            let guard = unit.lock().unwrap_or_else(|poison| poison.into_inner());
            unit_mmio_write(&**guard, 0x00, 0x1000, MemAccessSize::U64);
            unit_mmio_write(&**guard, 0x08, 0x1100, MemAccessSize::U64);
            unit_mmio_write(&**guard, 0x10, 8, MemAccessSize::U32);
            unit_mmio_write(&**guard, 0x14, 1, MemAccessSize::U32);
        }
        let copied_status = {
            let guard = unit.lock().unwrap_or_else(|poison| poison.into_inner());
            unit_mmio_read(&**guard, 0x18, MemAccessSize::U32) as u32
        };
        let mut copied = [0u8; 8];
        dram.read_bytes(0x100, &mut copied)
            .expect("read destination");

        {
            let guard = unit.lock().unwrap_or_else(|poison| poison.into_inner());
            unit_mmio_write(&**guard, 0x08, 0x3000, MemAccessSize::U64);
            unit_mmio_write(&**guard, 0x10, 4, MemAccessSize::U32);
            unit_mmio_write(&**guard, 0x14, 1, MemAccessSize::U32);
        }
        let fault_status = {
            let guard = unit.lock().unwrap_or_else(|poison| poison.into_inner());
            unit_mmio_read(&**guard, 0x18, MemAccessSize::U32) as u32
        };
        let mut after_fault = [0u8; 8];
        dram.read_bytes(0x100, &mut after_fault)
            .expect("read destination after fault");
        let stats = platform
            .dma_ports
            .get("dev0.dma0.dma")
            .expect("boundary DMA port")
            .stats();
        assert_eq!(copied_status, 1, "{label}: translated DMA copy");
        assert_eq!(
            copied,
            [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88],
            "{label}: copied bytes"
        );
        assert_eq!(fault_status, 3, "{label}: unmapped IOVA must fault");
        assert_eq!(after_fault, copied, "{label}: faulted write must not land");
        assert!(
            stats.reads >= 1 && stats.writes >= 1 && stats.faults >= 1,
            "{label}: DMA must use the boundary port stats={stats:?}"
        );
        outcomes.push((copied_status, copied, fault_status, after_fault, stats));
    }
    assert_eq!(outcomes[0], outcomes[1], "static/dynamic DMA port parity");
}

#[test]
fn plugin_dma_fails_closed_when_boundary_ports_exist_without_match() {
    let library = fixture_library();
    let plugin = load_plugin(&library).expect("load fixture plugin");
    let dynamic = plugin
        .class("fixture-plugin-dma")
        .expect("dynamic DMA class")
        .clone();
    let static_class = rhetsim_plugin_timer_fixture::static_dma_class().expect("static DMA class");
    for (label, class) in [("dynamic", dynamic), ("static", static_class)] {
        let error = match realize_dma_platform("other.dma", class) {
            Ok(_) => panic!("{label}: missing matching port must fail realize"),
            Err(error) => error,
        };
        assert!(
            error.contains("DMA_INITIATOR requires boundary DMA port 'dev0.dma0.dma'"),
            "{label}: {error}"
        );
    }
}

fn instantiate_dma_unit(
    class: &ComponentClass,
    id: &str,
    world: SecurityWorld,
    bus: Arc<MemBus>,
) -> Box<dyn Unit> {
    let ComponentFactory::Unit(factory) = class.factory_for(FidelityLevel::Functional) else {
        panic!("DMA class must have a unit factory");
    };
    let unit_id = UnitId::new(id);
    let domain = DomainPath::new("root");
    let config = json!({});
    let build_ctx = ComponentBuildCtx {
        id: &unit_id,
        domain: &domain,
        kind: &class.kind,
        config: &config,
        backend: BackendKind::default(),
        timing: TimingKind::default(),
        fidelity: FidelityLevel::Functional,
        manifest_dir: Path::new("."),
        boot: None,
        mem_bus: Some(Arc::clone(&bus)),
        world,
        function_reset: None,
        clock: Some(Clock::manual()),
        timeline: None,
        trace_sink: None,
        services: SharedServices::new(),
    };
    let mut unit = factory(&build_ctx).expect("create DMA unit");
    let mut irq_router = IrqRouter::new();
    let unit_registry = UnitRegistry::new();
    let mut realize_ctx = RealizeCtx {
        mem_bus: Some(bus),
        dma_ports: None,
        translation_domains: None,
        irq_domains: None,
        irq_router: &mut irq_router,
        registry: &unit_registry,
        shared_providers: &[],
        shared_timers: &[],
        hart_id: None,
        initiator_id: 0,
        world,
    };
    unit.realize(&mut realize_ctx).expect("realize DMA unit");
    unit
}

#[test]
fn plugin_dma_identity_security_world_matches_static_class() {
    let library = fixture_library();
    let plugin = load_plugin(&library).expect("load fixture plugin");
    let dynamic = plugin
        .class("fixture-plugin-dma")
        .expect("dynamic DMA class")
        .clone();
    let static_class = rhetsim_plugin_timer_fixture::static_dma_class().expect("static DMA class");

    for (world, expect_ok) in [
        (SecurityWorld::Normal, false),
        (SecurityWorld::Secure, true),
    ] {
        let mut outcomes = Vec::new();
        for (label, class) in [("dynamic", &dynamic), ("static", &static_class)] {
            let dram = Arc::new(rhetsim_mem_dram::Dram::new("ram0", 0x100));
            let mut bus = MemBus::new("sys");
            let mut attrs = MemAttrs::rw();
            attrs.security = MemSecurity::Secure;
            bus.map(
                Arc::clone(&dram) as Arc<dyn MemTarget>,
                0x8000_0000,
                attrs,
                None,
            )
            .expect("map secure RAM");
            let bus = Arc::new(bus);
            dram.write_bytes(0, &[0xaa, 0xbb, 0xcc, 0xdd])
                .expect("seed source");
            dram.write_bytes(0x10, &[0u8; 4])
                .expect("clear destination");
            let unit = instantiate_dma_unit(class, "dma0", world, Arc::clone(&bus));
            unit_mmio_write(&*unit, 0x00, 0x8000_0000, MemAccessSize::U64);
            unit_mmio_write(&*unit, 0x08, 0x8000_0010, MemAccessSize::U64);
            unit_mmio_write(&*unit, 0x10, 4, MemAccessSize::U32);
            unit_mmio_write(&*unit, 0x14, 1, MemAccessSize::U32);
            let status = unit_mmio_read(&*unit, 0x18, MemAccessSize::U32) as u32;
            let mut destination = [0u8; 4];
            dram.read_bytes(0x10, &mut destination)
                .expect("read destination");
            let expected_status = if expect_ok { 1 } else { 3 };
            assert_eq!(
                status, expected_status,
                "{label}: world={world:?} DMA status"
            );
            if expect_ok {
                assert_eq!(
                    destination,
                    [0xaa, 0xbb, 0xcc, 0xdd],
                    "{label}: Secure world copy must land"
                );
            } else {
                assert_eq!(
                    destination, [0u8; 4],
                    "{label}: Normal world DMA into Secure RAM must not land"
                );
            }
            outcomes.push((status, destination));
        }
        assert_eq!(
            outcomes[0], outcomes[1],
            "static/dynamic security world parity ({world:?})"
        );
    }
}
