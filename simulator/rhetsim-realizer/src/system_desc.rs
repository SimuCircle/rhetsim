//! Platform-side system description assembly (DTB).
//!
//! The platform builds a generic domain view, invokes every unit class's
//! [`SystemDescriber`](rhetsim_kit::system_desc::SystemDescriber), merges the
//! contributions into the generic [`DtbWriter`], and adds the generic
//! root/chosen/memory nodes. Architecture and device content lives in the
//! component describers.

use crate::boot_plan::{DEFAULT_DRAM_BASE, DEFAULT_DRAM_SIZE};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_dtb::{DtbOverlay, DtbWriter};
use rhetsim_fdt::Fdt;
use rhetsim_kit::behavior::memory_size_from_config;
use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::system_desc::{
    PropValue, SystemDescBoard, SystemDescCtx, SystemDescFormats, SystemDescIrq, SystemDescSink,
    SystemDescUnit, SystemDescWindow,
};
use rhetsim_kit::ComponentRole;
use rhetsim_manifest::expanded::ExpandedManifest;
use rhetsim_manifest::manifest::{BusDesc, Manifest};
use rhetsim_manifest::{DomainView, Expander};

/// Generic options for generated DTBs.
#[derive(Debug, Clone, Default)]
pub struct SystemDtbOptions {
    /// Board model string written to the root `model` property.
    pub model: Option<String>,
    /// Kernel command line written to `/chosen/bootargs`.
    pub bootargs: Option<String>,
    /// Initrd range written to `/chosen/linux,initrd-start/end`.
    pub initrd: Option<(u64, u64)>,
}

fn warn_external_without_describer(unit_id: &str, kind: &str, class: &rhetsim_kit::ComponentClass) {
    if class.source != rhetsim_kit::ComponentSource::External {
        return;
    }
    let needs_description = class
        .caps
        .contains(rhetsim_core::unit::UnitCaps::ADDRESSABLE)
        || class
            .caps
            .contains(rhetsim_core::unit::UnitCaps::IRQ_SOURCE);
    if needs_description {
        tracing::warn!(
            unit = %unit_id,
            kind = %kind,
            "system description: external plugin class has no SystemDescriber; skipped in generated DT/ACPI (ABI v1 external IP limitation, DEC-007)"
        );
    }
}

/// Generate a DTB tree for one expanded domain.
pub fn generate_domain_dtb_tree(
    expanded: &ExpandedManifest,
    path: &DomainPath,
    catalog: &ComponentCatalog,
    options: &SystemDtbOptions,
) -> RhetResult<Fdt> {
    let view = DomainView::at(expanded, path)?;
    let units = build_unit_views(&view, catalog);
    let ctx = SystemDescCtx {
        units: &units,
        board: SystemDescBoard {
            model: options.model.as_deref(),
        },
    };
    let mut writer = DtbWriter::new();

    // Generic root/chosen scaffolding is created before component describer
    // calls so console components can set /chosen/stdout-path.
    writer.add_node("/")?;
    writer.set_property("/", "#address-cells", PropValue::cells(&[2]))?;
    writer.set_property("/", "#size-cells", PropValue::cells(&[2]))?;
    if let Some(model) = options.model.as_deref() {
        writer.set_property("/", "model", PropValue::string(model))?;
    }
    writer.add_node("/chosen")?;
    if let Some(bootargs) = options.bootargs.as_deref() {
        writer.set_property("/chosen", "bootargs", PropValue::string(bootargs))?;
    }
    let (initrd_start, initrd_end) = options.initrd.unwrap_or((0, 0));
    let start_cells = u64_cells(initrd_start);
    let end_cells = u64_cells(initrd_end);
    writer.set_property(
        "/chosen",
        "linux,initrd-start",
        PropValue::cells(&start_cells),
    )?;
    writer.set_property("/chosen", "linux,initrd-end", PropValue::cells(&end_cells))?;

    // MAIN_MEMORY units are described generically by the platform.
    add_memory_nodes(&mut writer, &ctx)?;

    // Invoke every unit's describer that supports DTB.
    let mut dtb_describers = 0usize;
    let mut boot_core_dtb_describers = 0usize;
    for (unit_desc, unit_view) in view.units().iter().zip(units.iter()) {
        let Some(class) = catalog.get(&unit_desc.kind) else {
            continue;
        };
        let Some(factory) = class.system_describer.as_ref() else {
            if class.roles.contains(&ComponentRole::SystemDescriber) {
                return Err(RhetError::InvalidConfig(format!(
                    "unit '{}' (kind '{}'): class declares SystemDescriber but has no describer factory",
                    unit_view.id, unit_desc.kind
                )));
            }
            warn_external_without_describer(&unit_view.id, &unit_desc.kind, class);
            continue;
        };
        let mut describer = factory(unit_view).map_err(|error| {
            RhetError::InvalidConfig(format!(
                "unit '{}' (kind '{}'): system describer: {error}",
                unit_view.id, unit_desc.kind
            ))
        })?;
        if !describer
            .supported_formats()
            .contains(SystemDescFormats::DTB)
        {
            continue;
        }
        dtb_describers += 1;
        if unit_view.hart_index.is_some() {
            boot_core_dtb_describers += 1;
        }
        describer.describe(&ctx, &mut writer).map_err(|error| {
            RhetError::InvalidConfig(format!(
                "unit '{}' (kind '{}'): system description: {error}",
                unit_view.id, unit_desc.kind
            ))
        })?;
    }
    if dtb_describers == 0 || boot_core_dtb_describers == 0 {
        return Err(RhetError::InvalidConfig(
            "system description: no unit provides a DTB describer for an executable boot core"
                .to_string(),
        ));
    }

    writer
        .build_tree()
        .map_err(|error| RhetError::InvalidConfig(format!("DTB: {error}")))
}

/// Generate DTB bytes for one expanded domain.
pub fn generate_domain_dtb(
    expanded: &ExpandedManifest,
    path: &DomainPath,
    catalog: &ComponentCatalog,
    options: &SystemDtbOptions,
) -> RhetResult<Vec<u8>> {
    let tree = generate_domain_dtb_tree(expanded, path, catalog, options)?;
    tree.to_bytes()
        .map_err(|error| RhetError::InvalidConfig(format!("DTB: {error}")))
}

/// Expand a flat author manifest and generate its root-domain DTB tree.
pub fn generate_dtb_tree(
    manifest: &Manifest,
    catalog: &ComponentCatalog,
    options: &SystemDtbOptions,
) -> RhetResult<Fdt> {
    let expanded = Expander::new().expand_with_catalog(manifest, catalog)?;
    generate_domain_dtb_tree(&expanded, &DomainPath::root(), catalog, options)
}

/// Expand a flat author manifest and generate its root-domain DTB bytes.
pub fn generate_dtb(
    manifest: &Manifest,
    catalog: &ComponentCatalog,
    options: &SystemDtbOptions,
) -> RhetResult<Vec<u8>> {
    let tree = generate_dtb_tree(manifest, catalog, options)?;
    tree.to_bytes()
        .map_err(|error| RhetError::InvalidConfig(format!("DTB: {error}")))
}

/// Apply every catalog component's DTB contribution to an existing tree
/// overlay for one domain.
///
/// The overlay sink preserves existing board nodes and properties while
/// adding missing component-described nodes (for example dynamically
/// attached virtio or PCI units). Returns `Ok(())` when no describer applies.
pub fn apply_dtb_overlay(
    expanded: &ExpandedManifest,
    path: &DomainPath,
    catalog: &ComponentCatalog,
    overlay: &mut DtbOverlay,
    model: Option<&str>,
    hart_limit: Option<usize>,
) -> RhetResult<()> {
    let view = DomainView::at(expanded, path)?;
    let units = build_unit_views(&view, catalog);
    // A prebuilt board tree is authoritative for its CPU topology: K230's
    // Linux DTB describes only the little-core CPU, while the other manifest
    // hart runs big-core firmware. Do not describe CPU units beyond the
    // board's CPU nodes.
    let hart_limit = hart_limit.filter(|limit| *limit > 0);
    let visible_units: Vec<SystemDescUnit> = units
        .iter()
        .filter(|unit| {
            hart_limit.is_none_or(|limit| unit.hart_index.is_none_or(|index| index < limit))
        })
        .cloned()
        .collect();
    let ctx = SystemDescCtx {
        units: &visible_units,
        board: SystemDescBoard { model },
    };
    for (unit_desc, unit_view) in view.units().iter().zip(units.iter()) {
        if hart_limit.is_some_and(|limit| unit_view.hart_index.is_some_and(|index| index >= limit))
        {
            continue;
        }
        let Some(class) = catalog.get(&unit_desc.kind) else {
            continue;
        };
        let Some(factory) = class.system_describer.as_ref() else {
            if class.roles.contains(&ComponentRole::SystemDescriber) {
                return Err(RhetError::InvalidConfig(format!(
                    "unit '{}' (kind '{}'): class declares SystemDescriber but has no describer factory",
                    unit_view.id, unit_desc.kind
                )));
            }
            warn_external_without_describer(&unit_view.id, &unit_desc.kind, class);
            continue;
        };
        let mut describer = factory(unit_view).map_err(|error| {
            RhetError::InvalidConfig(format!(
                "unit '{}' (kind '{}'): system describer: {error}",
                unit_view.id, unit_desc.kind
            ))
        })?;
        if !describer
            .supported_formats()
            .contains(SystemDescFormats::DTB)
        {
            continue;
        }
        describer.describe(&ctx, overlay).map_err(|error| {
            RhetError::InvalidConfig(format!(
                "unit '{}' (kind '{}'): system description: {error}",
                unit_view.id, unit_desc.kind
            ))
        })?;
    }
    Ok(())
}

fn build_unit_views(view: &DomainView<'_>, catalog: &ComponentCatalog) -> Vec<SystemDescUnit> {
    let unique_irq_provider = view.units().iter().find_map(|unit| {
        let class = catalog.get(&unit.kind)?;
        let provider = class.roles.contains(&ComponentRole::IrqProvider);
        let has_spec = class
            .behavior
            .system_description
            .as_ref()
            .and_then(|description| description.interrupt_spec)
            .is_some();
        // A TimerSource provider without its own interrupt specifier is a
        // CLINT-style private timer, not the external interrupt controller.
        let external = provider && (!class.roles.contains(&ComponentRole::TimerSource) || has_spec);
        external.then(|| unit.id.clone())
    });
    let mut hart_index = 0usize;
    view.units()
        .iter()
        .map(|unit| {
            let class = catalog.get(&unit.kind);
            let roles = class.map(|class| class.roles.clone()).unwrap_or_default();
            let interrupt_spec = class
                .and_then(|class| class.behavior.system_description.as_ref())
                .and_then(|description| description.interrupt_spec);
            let is_hart = roles.contains(&ComponentRole::Executable)
                && roles.contains(&ComponentRole::BootProtocol);
            let hart = if is_hart {
                let index = Some(hart_index);
                hart_index += 1;
                index
            } else {
                None
            };
            let mut memory_window: Option<SystemDescWindow> = None;
            for bus in view.buses() {
                if let BusDesc::Mem { targets, .. } = bus {
                    if let Some(target) = targets.iter().find(|target| target.unit == unit.id) {
                        memory_window = Some(SystemDescWindow {
                            base: target.base,
                            size: target.size,
                        });
                        break;
                    }
                }
            }
            let mut irqs = Vec::new();
            for bus in view.buses() {
                if let BusDesc::Irq { connections, .. } = bus {
                    for connection in connections.iter().filter(|c| c.from == unit.id) {
                        if let Some(irq) = connection.irq {
                            let line = SystemDescIrq {
                                irq,
                                parent: Some(connection.to.clone()),
                            };
                            if !irqs.contains(&line) {
                                irqs.push(line);
                            }
                        }
                    }
                }
            }
            let first = irqs.first();
            let irq = first.map(|line| line.irq);
            let mut irq_parent = first.and_then(|line| line.parent.clone());
            if irq_parent.is_none()
                && roles.contains(&ComponentRole::IrqSource)
                && !roles.contains(&ComponentRole::IrqProvider)
            {
                irq_parent = unique_irq_provider.clone();
            }
            SystemDescUnit {
                id: unit.id.clone(),
                roles,
                config: unit.config.clone(),
                window: memory_window,
                irq,
                irq_parent,
                irqs,
                interrupt_spec,
                hart_index: hart,
            }
        })
        .collect()
}

fn add_memory_nodes(writer: &mut DtbWriter, ctx: &SystemDescCtx<'_>) -> RhetResult<()> {
    for unit in ctx.units_with_role(ComponentRole::MainMemory) {
        let base = unit
            .window
            .map(|window| window.base)
            .or_else(|| unit.config.get("base").and_then(|value| value.as_u64()))
            .unwrap_or(DEFAULT_DRAM_BASE);
        let size = unit
            .window
            .and_then(|window| window.size)
            .or_else(|| memory_size_from_config(&unit.config))
            .unwrap_or(DEFAULT_DRAM_SIZE);
        if size == 0 {
            return Err(RhetError::InvalidConfig(format!(
                "memory unit '{}' has zero size",
                unit.id
            )));
        }
        let path = format!("/memory@{base:x}");
        writer.add_node(&path)?;
        writer.set_property(&path, "device_type", PropValue::string("memory"))?;
        writer.set_property(
            &path,
            "reg",
            PropValue::cells(&address_size_cells(base, size)),
        )?;
    }
    Ok(())
}

fn u64_cells(value: u64) -> [u32; 2] {
    [(value >> 32) as u32, value as u32]
}

fn address_size_cells(base: u64, size: u64) -> Vec<u32> {
    let base = u64_cells(base);
    let size = u64_cells(size);
    vec![base[0], base[1], size[0], size[1]]
}
