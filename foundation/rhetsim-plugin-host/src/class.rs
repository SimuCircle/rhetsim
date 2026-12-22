//! ABI class descriptor validation and conversion to ComponentClass.

use super::error::{
    catch_panic, invalid, take_error, validate_headers, validate_str_view, PluginError,
    PluginResult,
};
use super::host::enter_error_context;
use super::library::PluginLibrary;
use super::unit::{create_plugin_unit, UnitOps};
use rhetsim_core::unit::UnitCaps;
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ComponentSource,
    ProfileDescriptor,
};
use rhetsim_plugin_abi::*;
use std::collections::BTreeSet;
use std::mem::{offset_of, size_of};
use std::path::Path;
use std::sync::Arc;

fn parse_category(value: u32) -> Result<ComponentCategory, String> {
    let category = match value {
        RH_CATEGORY_ACCELERATOR => ComponentCategory::Accelerator,
        RH_CATEGORY_MEMORY => ComponentCategory::Memory,
        RH_CATEGORY_INTERRUPT_CONTROLLER => ComponentCategory::InterruptController,
        RH_CATEGORY_IO => ComponentCategory::Io,
        RH_CATEGORY_CACHE => ComponentCategory::Cache,
        RH_CATEGORY_STORAGE => ComponentCategory::Storage,
        RH_CATEGORY_NET => ComponentCategory::Net,
        RH_CATEGORY_CHAR => ComponentCategory::Char,
        RH_CATEGORY_MISC => ComponentCategory::Misc,
        RH_CATEGORY_CPU => return Err("CPU classes are not supported by ABI v1".to_string()),
        RH_CATEGORY_BUS => return Err("bus classes are not supported by ABI v1".to_string()),
        other => return Err(format!("unknown category value {other}")),
    };
    Ok(category)
}

fn parse_roles(mask: u32) -> Result<Vec<ComponentRole>, String> {
    let unsupported = mask & !RH_ROLES_SUPPORTED_V1;
    if unsupported != 0 {
        return Err(format!(
            "unsupported role bits {unsupported:#x} in ABI v1 (supported: {RH_ROLES_SUPPORTED_V1:#x})"
        ));
    }
    if mask == 0 {
        return Err("class must declare at least one role".to_string());
    }
    let mut roles = Vec::new();
    if mask & RH_ROLE_MMIO_DEVICE != 0 {
        roles.push(ComponentRole::MmioDevice);
    }
    if mask & RH_ROLE_IRQ_SOURCE != 0 {
        roles.push(ComponentRole::IrqSource);
    }
    if mask & RH_ROLE_DMA_INITIATOR != 0 {
        roles.push(ComponentRole::DmaInitiator);
    }
    if mask & RH_ROLE_MEMORY != 0 {
        roles.push(ComponentRole::Memory);
    }
    Ok(roles)
}

fn parse_caps(mask: u32) -> Result<UnitCaps, String> {
    let unsupported = mask & !RH_CAPS_SUPPORTED_V1;
    if unsupported != 0 {
        return Err(format!(
            "unsupported capability bits {unsupported:#x} in ABI v1 (supported: {RH_CAPS_SUPPORTED_V1:#x})"
        ));
    }
    let mut caps = UnitCaps::empty();
    if mask & RH_CAP_ADDRESSABLE != 0 {
        caps |= UnitCaps::ADDRESSABLE;
    }
    if mask & RH_CAP_IRQ_SOURCE != 0 {
        caps |= UnitCaps::IRQ_SOURCE;
    }
    Ok(caps)
}

fn parse_fidelities(mask: u32) -> Result<Vec<FidelityLevel>, String> {
    if mask == 0 {
        return Err("class must declare at least one fidelity".to_string());
    }
    let known = RH_FIDELITY_FUNCTIONAL
        | RH_FIDELITY_ANALYTICAL
        | RH_FIDELITY_LOOSE
        | RH_FIDELITY_APPROXIMATE
        | RH_FIDELITY_CYCLE_ACCURATE;
    let unknown = mask & !known;
    if unknown != 0 {
        return Err(format!("unknown fidelity bits {unknown:#x}"));
    }
    let mut levels = Vec::new();
    for (bit, level) in [
        (RH_FIDELITY_FUNCTIONAL, FidelityLevel::Functional),
        (RH_FIDELITY_ANALYTICAL, FidelityLevel::Analytical),
        (RH_FIDELITY_LOOSE, FidelityLevel::Loose),
        (RH_FIDELITY_APPROXIMATE, FidelityLevel::Approximate),
        (RH_FIDELITY_CYCLE_ACCURATE, FidelityLevel::CycleAccurate),
    ] {
        if mask & bit != 0 {
            levels.push(level);
        }
    }
    Ok(levels)
}

fn parse_irq_ports(caps: UnitCaps, raw: RhStr, display: &str) -> Result<Vec<String>, PluginError> {
    if !caps.contains(UnitCaps::IRQ_SOURCE) {
        return Ok(Vec::new());
    }
    validate_str_view(raw, "irq_ports", display)?;
    // SAFETY: `raw` came from the converted class table and is valid for
    // the duration of the conversion call; `to_str` copies immediately.
    let text = unsafe { raw.to_str() }
        .map_err(|error| invalid(display, format!("irq_ports is not UTF-8: {error}")))?;
    let ports: Vec<String> = if text.trim().is_empty() {
        vec!["irq".to_string()]
    } else {
        text.split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect()
    };
    if ports.is_empty() {
        return Err(invalid(
            display,
            "IRQ_SOURCE class must declare a non-empty irq_ports list",
        ));
    }
    Ok(ports)
}

/// Read one class descriptor from plugin memory, honoring its declared
/// `struct_size` so appended fields are optional for older plugins.
///
/// # Safety
///
/// `entry` must point to `struct_size` readable bytes owned by the plugin for
/// the host-process lifetime, and `struct_size` must be at least
/// [`RH_CLASS_DESC_V1_BASE_SIZE`].
pub(super) unsafe fn read_class_desc(entry: *const u8, struct_size: usize) -> RhClassDescV1 {
    unsafe fn field<T>(entry: *const u8, offset: usize) -> T {
        // SAFETY: caller guarantees the field lies within the readable prefix.
        unsafe { entry.add(offset).cast::<T>().read_unaligned() }
    }
    let profiles = if struct_size >= RH_CLASS_DESC_V1_PROFILES_END {
        // SAFETY: the optional trailing profiles field is within struct_size.
        unsafe { field::<RhStr>(entry, offset_of!(RhClassDescV1, profiles)) }
    } else {
        RhStr::empty()
    };
    // SAFETY: all prefix offsets are below RH_CLASS_DESC_V1_BASE_SIZE, which
    // the caller guarantees is readable.
    unsafe {
        RhClassDescV1 {
            struct_size: field(entry, offset_of!(RhClassDescV1, struct_size)),
            abi_major: field(entry, offset_of!(RhClassDescV1, abi_major)),
            abi_minor: field(entry, offset_of!(RhClassDescV1, abi_minor)),
            kind: field(entry, offset_of!(RhClassDescV1, kind)),
            version: field(entry, offset_of!(RhClassDescV1, version)),
            category: field(entry, offset_of!(RhClassDescV1, category)),
            roles: field(entry, offset_of!(RhClassDescV1, roles)),
            caps: field(entry, offset_of!(RhClassDescV1, caps)),
            fidelities: field(entry, offset_of!(RhClassDescV1, fidelities)),
            singleton: field(entry, offset_of!(RhClassDescV1, singleton)),
            concurrency: field(entry, offset_of!(RhClassDescV1, concurrency)),
            config_schema: field(entry, offset_of!(RhClassDescV1, config_schema)),
            irq_ports: field(entry, offset_of!(RhClassDescV1, irq_ports)),
            ops: field(entry, offset_of!(RhClassDescV1, ops)),
            profiles,
        }
    }
}

pub(super) fn convert_class(
    library: &Arc<PluginLibrary>,
    display: &str,
    desc: &RhClassDescV1,
) -> PluginResult<ComponentClass> {
    validate_str_view(desc.kind, "class kind", display)?;
    validate_str_view(desc.version, "class version", display)?;
    validate_str_view(desc.config_schema, "class config_schema", display)?;
    // SAFETY: `desc.kind` points into the plugin-owned class entry, valid
    // for the host-process lifetime (CK-PL1).
    let kind = unsafe { desc.kind.to_str() }
        .map_err(|error| invalid(display, format!("kind is not UTF-8: {error}")))?
        .to_string();
    // SAFETY: same lifetime contract as `desc.kind`.
    let version = unsafe { desc.version.to_str() }
        .map_err(|error| invalid(display, format!("version is not UTF-8: {error}")))?
        .to_string();
    if kind.is_empty() || version.is_empty() {
        return Err(invalid(display, "class kind/version must not be empty"));
    }
    parse_semver(&version).map_err(|reason| {
        invalid(
            display,
            format!("class '{kind}': version '{version}' is not valid SemVer: {reason}"),
        )
    })?;
    let category = parse_category(desc.category).map_err(|error| invalid(display, error))?;
    let roles = parse_roles(desc.roles).map_err(|error| invalid(display, error))?;
    let dma_initiator = roles.contains(&ComponentRole::DmaInitiator);
    let caps = parse_caps(desc.caps).map_err(|error| invalid(display, error))?;
    let fidelities = parse_fidelities(desc.fidelities).map_err(|error| invalid(display, error))?;
    if let Some(level) = fidelities
        .iter()
        .find(|level| **level != FidelityLevel::Functional)
    {
        return Err(invalid(
            display,
            format!(
                "class '{kind}': ABI v1 supports only functional fidelity (declared '{}'); non-functional models require ABI v2",
                level.name()
            ),
        ));
    }
    if desc.singleton > 1 {
        return Err(invalid(display, "singleton must be 0 or 1"));
    }
    if !matches!(
        desc.concurrency,
        RH_CONCURRENCY_THREAD_SAFE | RH_CONCURRENCY_HOST_LOCKED
    ) {
        return Err(invalid(
            display,
            format!(
                "unsupported concurrency declaration {} (ABI v1 accepts THREAD_SAFE or HOST_LOCKED)",
                desc.concurrency
            ),
        ));
    }
    if desc.ops.is_null() {
        return Err(invalid(display, "class ops vtable is null"));
    }
    // SAFETY: `desc.ops` is non-null and points to the plugin-owned v1 ops
    // table, valid for the host-process lifetime (CK-PL1); only the leading
    // `u32 struct_size` is read before its size has been validated.
    let ops_size = unsafe { std::ptr::read_unaligned(desc.ops.cast::<u32>()) } as usize;
    validate_headers(
        Path::new(&kind),
        display,
        ops_size,
        size_of::<RhUnitOpsV1>(),
    )?;
    // SAFETY: `validate_headers` established that the plugin-owned ops table
    // exposes at least `size_of::<RhUnitOpsV1>()` readable bytes; unaligned
    // copy supports a table whose alignment is not guaranteed by the ABI.
    let abi_ops = unsafe { std::ptr::read_unaligned(desc.ops) };
    let ops = UnitOps::from_abi(&abi_ops).ok_or_else(|| {
        invalid(
            display,
            format!("class '{kind}': ops create/destroy must not be null"),
        )
    })?;
    if caps.contains(UnitCaps::ADDRESSABLE)
        && (ops.mmio_read.is_none() || ops.mmio_write.is_none() || ops.mmio_size.is_none())
    {
        return Err(invalid(
            display,
            format!("class '{kind}': ADDRESSABLE requires mmio_read, mmio_write and mmio_size ops"),
        ));
    }
    let irq_ports = parse_irq_ports(caps, desc.irq_ports, display)?;
    let profiles = parse_profiles(desc.profiles, display)?;
    let schema = if desc.config_schema.is_empty() {
        None
    } else {
        // SAFETY: `desc.config_schema` points into the plugin-owned class
        // entry, valid for the host-process lifetime (CK-PL1).
        let text = unsafe { desc.config_schema.to_str() }
            .map_err(|error| invalid(display, format!("config_schema is not UTF-8: {error}")))?
            .to_string();
        Some(text)
    };
    let leaked_kind: &'static str = Box::leak(kind.clone().into_boxed_str());
    let library_for_validator = Arc::clone(library);
    let validate_op = ops.validate_config;
    let library_for_factory = Arc::clone(library);
    let irq_for_factory = irq_ports;
    let mut builder = ComponentClass::builder(kind.clone(), category)
        .version(version)
        .roles(&roles)
        .explicit_caps(caps)
        .fidelities(&fidelities)
        .singleton(desc.singleton == 1)
        .source(ComponentSource::External)
        .profiles(&profiles)
        .config_validator(move |value| {
            validate_external_config(validate_op, &library_for_validator, value, leaked_kind)
        })
        .unit_factory(move |ctx| {
            create_plugin_unit(
                ctx,
                leaked_kind,
                ops,
                irq_for_factory.clone(),
                caps,
                dma_initiator,
                Arc::clone(&library_for_factory),
            )
        });
    if let Some(schema) = schema {
        builder = builder.schema(schema);
    }
    builder
        .build()
        .map_err(|error: ComponentError| PluginError::Invalid {
            path: display.to_string(),
            message: format!("class '{kind}': {error}"),
        })
}

fn parse_profiles(raw: RhStr, display: &str) -> PluginResult<Vec<ProfileDescriptor>> {
    validate_str_view(raw, "class profiles", display)?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    // SAFETY: `raw` was validated above to be a readable plugin-owned view;
    // `to_str` copies immediately.
    let text = unsafe { raw.to_str() }
        .map_err(|error| invalid(display, format!("profiles is not UTF-8: {error}")))?
        .to_string();
    let profiles: Vec<ProfileDescriptor> = serde_json::from_str(&text)
        .map_err(|error| invalid(display, format!("profiles is not valid JSON: {error}")))?;
    let mut names = BTreeSet::new();
    for profile in &profiles {
        if profile.name.is_empty() {
            return Err(invalid(display, "profile name must not be empty"));
        }
        if !names.insert(profile.name.as_str()) {
            return Err(invalid(
                display,
                format!("duplicate profile name '{}'", profile.name),
            ));
        }
    }
    Ok(profiles)
}

fn validate_external_config(
    validate: Option<unsafe extern "C" fn(RhStr, *mut RhErrorV1) -> i32>,
    _library: &Arc<PluginLibrary>,
    value: &serde_json::Value,
    kind: &'static str,
) -> Result<(), String> {
    if !value.is_null() && !value.is_object() {
        return Err("config must be a JSON object".to_string());
    }
    let Some(validate) = validate else {
        return Ok(());
    };
    let empty = serde_json::Value::Object(serde_json::Map::new());
    let json = serde_json::to_string(if value.is_null() { &empty } else { value })
        .map_err(|error| format!("serialize config for validation: {error}"))?;
    let mut bytes = [0u8; 512];
    let mut error = RhErrorV1::with_buffer(&mut bytes);
    // SAFETY: `validate` is the plugin's declared class validator and both
    // arguments are valid for the call (`json` is host-owned, `error` is an
    // owned out-buffer).
    let error_ptr = &mut error as *mut RhErrorV1;
    let status = match catch_panic(|| {
        let _guard = enter_error_context(error_ptr);
        // SAFETY: `validate` is the plugin's declared class validator and both
        // arguments are valid for the call (`json` is host-owned, `error_ptr`
        // is an owned host buffer).
        unsafe { validate(RhStr::from_str(&json), error_ptr) }
    }) {
        Ok(status) => status,
        Err(payload) => {
            error.set(RH_ERR_PANIC, &payload);
            RH_ERR_PANIC
        }
    };
    let code = if error.code != 0 { error.code } else { status };
    if code == RH_OK {
        Ok(())
    } else {
        Err(format!(
            "plugin class '{kind}' rejected config: {}",
            take_error(&error, &bytes, &format!("error code {code}"))
        ))
    }
}
