//! ABI v1 plugin fixture that declares analytical fidelity without any
//! `ModelDesc`/evidence metadata. ABI v1 has no model-evidence fields and only
//! supports functional fidelity, so the loader must reject this plugin at
//! load time (`load_plugin` fails before `--plugin` or IP install can use it).

use rhetsim_plugin::abi::*;
use rhetsim_plugin::{
    export_plugin_entry, guard_create, guard_destroy, guard_unit_status, guard_unit_value,
    HostUnit, PluginError, PluginResult,
};
use std::ffi::c_void;
use std::mem::size_of;

/// Component kind exported by this fixture.
pub const KIND: &str = "fixture-plugin-high-fidelity";

struct FixtureUnit {
    value: u64,
}

unsafe extern "C" fn plugin_create(
    id: RhStr,
    config_json: RhStr,
    host: *const RhHostUnitV1,
    err: *mut RhErrorV1,
) -> *mut c_void {
    unsafe {
        guard_create(err, || {
            let _host = HostUnit::from_raw(host)?;
            id.to_str()
                .map_err(|error| PluginError::invalid_arg(format!("id is not UTF-8: {error}")))?;
            config_json.to_str().map_err(|error| {
                PluginError::invalid_config(format!("config is not UTF-8: {error}"))
            })?;
            Ok(Box::into_raw(Box::new(FixtureUnit { value: 0 })) as *mut c_void)
        })
    }
}

unsafe extern "C" fn plugin_destroy(unit: *mut c_void) {
    guard_destroy(|| {
        if !unit.is_null() {
            unsafe {
                drop(Box::from_raw(unit as *mut FixtureUnit));
            }
        }
    });
}

unsafe extern "C" fn plugin_mmio_read(
    unit: *mut c_void,
    _offset: u64,
    _size: u32,
    value_out: *mut u64,
    err: *mut RhErrorV1,
) -> i32 {
    unsafe { guard_unit_value::<FixtureUnit>(unit, err, value_out, |state| Ok(state.value)) }
}

unsafe extern "C" fn plugin_mmio_write(
    unit: *mut c_void,
    _offset: u64,
    _size: u32,
    value: u64,
    err: *mut RhErrorV1,
) -> i32 {
    unsafe {
        guard_unit_status::<FixtureUnit>(unit, err, |state| {
            state.value = value;
            Ok(())
        })
    }
}

unsafe extern "C" fn plugin_mmio_size(_unit: *mut c_void) -> u64 {
    0x100
}

static PLUGIN_OPS: RhUnitOpsV1 = RhUnitOpsV1 {
    struct_size: size_of::<RhUnitOpsV1>() as u32,
    create: Some(plugin_create),
    destroy: Some(plugin_destroy),
    validate_config: None,
    realize: None,
    reset: None,
    mmio_read: Some(plugin_mmio_read),
    mmio_write: Some(plugin_mmio_write),
    mmio_size: Some(plugin_mmio_size),
};

static PLUGIN_CLASS: RhClassDescV1 = RhClassDescV1 {
    struct_size: size_of::<RhClassDescV1>() as u32,
    abi_major: RH_PLUGIN_ABI_MAJOR,
    abi_minor: RH_PLUGIN_ABI_MINOR,
    kind: RhStr::from_str(KIND),
    version: RhStr::from_str(env!("CARGO_PKG_VERSION")),
    category: RH_CATEGORY_IO,
    roles: RH_ROLE_MMIO_DEVICE,
    caps: RH_CAP_ADDRESSABLE,
    fidelities: RH_FIDELITY_FUNCTIONAL | RH_FIDELITY_ANALYTICAL,
    singleton: 0,
    concurrency: RH_CONCURRENCY_HOST_LOCKED,
    config_schema: RhStr::empty(),
    irq_ports: RhStr::empty(),
    ops: &PLUGIN_OPS,
    profiles: RhStr::empty(),
};

static PLUGIN_CLASSES: [RhClassDescV1; 1] = [PLUGIN_CLASS];

static PLUGIN: RhPluginV1 = RhPluginV1 {
    struct_size: size_of::<RhPluginV1>() as u32,
    abi_major: RH_PLUGIN_ABI_MAJOR,
    abi_minor: RH_PLUGIN_ABI_MINOR,
    name: RhStr::from_str("fixture-plugin-high-fidelity"),
    version: RhStr::from_str(env!("CARGO_PKG_VERSION")),
    class_count: 1,
    classes: PLUGIN_CLASSES.as_ptr(),
};

fn plugin_entry(_host: &RhHostApiV1) -> PluginResult<*const RhPluginV1> {
    Ok(&PLUGIN)
}

export_plugin_entry!(plugin_entry);
