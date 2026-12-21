//! Domain boot preparation performed by the platform before realization.
//!
//! The platform loads each declared boot asset into a [`BootContext`] and
//! prepares the device tree / generated child DTB here, before the
//! architecture boot protocol (`BootProtocol::prepare_boot`) materializes the
//! assets into the machine core. The CLI no longer rewrites DTBs after
//! realization: what the realizer reads is the final tree the guest sees.

use crate::boot::load_boot_context;
use crate::system_desc::apply_dtb_overlay;
use rhetsim_core::boot::{AssetKind, BootContext, LoadedBootAsset};
use rhetsim_core::digest::sha256;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_dtb::DtbOverlay;
use rhetsim_fdt::{ChosenPatch, Fdt, Node, Property};
use rhetsim_kit::system_desc::{
    set_interrupt_properties_with, InterruptSpecEncoding, PropValue, SystemDescIrq, SystemDescSink,
};
use rhetsim_kit::DomainPath;
use rhetsim_manifest::boot_plan::DEFAULT_DTB_OFFSET;
use rhetsim_manifest::expanded::ExpandedManifest;
use rhetsim_manifest::DomainView;
use std::path::{Path, PathBuf};
use tracing::info;

/// One boundary side window described in the root device tree.
#[derive(Debug, Clone)]
pub struct BoundaryDtNode<'a> {
    /// Window base address in the root domain.
    pub base: u64,
    /// Window size in bytes.
    pub size: u64,
    /// Optional IRQ line.
    pub irq: Option<u32>,
    /// Interrupt-controller unit id routing `irq`, when connected.
    pub irq_parent: Option<&'a str>,
    /// Boundary id (`rhetsim,boundary-id`).
    pub boundary_id: &'a str,
    /// Side name (`rhetsim,side`).
    pub side: &'a str,
}

/// Inputs for preparing one domain boot context.
pub struct BootContextRequest<'a, 'nodes> {
    pub expanded: &'a ExpandedManifest,
    pub path: &'a DomainPath,
    pub boot: &'a rhetsim_manifest::manifest::BootDesc,
    pub manifest_dir: &'a Path,
    pub dram_base: u64,
    pub boundary_nodes: &'a [BoundaryDtNode<'nodes>],
    pub catalog: &'a rhetsim_kit::ComponentCatalog,
    pub memory_override: Option<u64>,
}

/// Load and prepare the boot context of one domain.
///
/// The platform keeps prebuilt device trees authoritative: `/chosen` and an
/// explicit memory override are patched generically, and component
/// [`SystemDescriber`](rhetsim_kit::system_desc::SystemDescriber)
/// contributions are applied as an overlay that adds missing nodes while
/// preserving existing board nodes and properties.
pub fn prepare_boot_context(request: BootContextRequest<'_, '_>) -> RhetResult<BootContext> {
    let BootContextRequest {
        expanded,
        path,
        boot,
        manifest_dir,
        dram_base,
        boundary_nodes,
        catalog,
        memory_override,
    } = request;
    let view = DomainView::at(expanded, path)?;
    let local_cpu_count = view
        .units()
        .iter()
        .filter(|unit| {
            rhetsim_kit::behavior::class_has_role(
                Some(catalog),
                &unit.kind,
                rhetsim_kit::ComponentRole::Executable,
            )
        })
        .count();
    let cpu_count = match view.shared_device_provider_path() {
        Some(provider) => rhetsim_manifest::shared_device_group_cpus(expanded, &provider, catalog)
            .max(local_cpu_count),
        None => local_cpu_count,
    };
    let ctx = load_boot_context(boot, manifest_dir, dram_base)?;
    if cpu_count == 0 {
        return Ok(ctx);
    }
    if path.is_root() {
        prepare_root_context(
            &view,
            expanded,
            ctx,
            boundary_nodes,
            catalog,
            memory_override,
        )
    } else {
        prepare_child_context(&view, ctx, cpu_count, catalog)
    }
}

fn prepare_root_context(
    view: &DomainView<'_>,
    expanded: &ExpandedManifest,
    mut ctx: BootContext,
    boundary_nodes: &[BoundaryDtNode<'_>],
    catalog: &rhetsim_kit::ComponentCatalog,
    memory_override: Option<u64>,
) -> RhetResult<BootContext> {
    let (dram_base, dram_size) = rhetsim_manifest::boot_plan::domain_dram(view, catalog);
    let initrd = match ctx.asset(AssetKind::INITRD) {
        Some(asset) => {
            let end = asset
                .addr
                .checked_add(asset.data.len() as u64)
                .ok_or_else(|| RhetError::InvalidConfig("initrd address overflow".to_string()))?;
            if asset.addr < dram_base || end > dram_base.saturating_add(dram_size) {
                return Err(RhetError::InvalidConfig(format!(
                    "initrd 0x{:08X}..0x{:08X} does not fit DRAM 0x{:08X}..0x{:08X}",
                    asset.addr,
                    end,
                    dram_base,
                    dram_base.saturating_add(dram_size)
                )));
            }
            info!(
                target: "boot",
                "  Initrd  @ 0x{:08X}  ({} bytes)",
                asset.addr,
                asset.data.len()
            );
            Some((asset.addr, end))
        }
        None => None,
    };
    if let Some(dtb) = ctx.asset(AssetKind::DTB).cloned() {
        let patched = patch_root_dtb(RootDtbPatch {
            data: &dtb.data,
            expanded,
            path: view.path(),
            catalog,
            bootargs: ctx.desc.append.as_deref(),
            initrd,
            boundary_nodes,
            memory_size: memory_override,
            dram_base,
            dram_size,
        })
        .map_err(|err| RhetError::InvalidConfig(format!("failed to patch DTB: {err}")))?;
        replace_dtb_asset(&mut ctx, &dtb, patched);
        return Ok(ctx);
    }
    if ctx.asset(AssetKind::KERNEL).is_none() || !root_requires_generated_dtb(view, catalog) {
        return Ok(ctx);
    }
    let dtb_addr = root_dtb_address(ctx.desc.dtb_addr, dram_base, dram_size);
    let options = crate::system_desc::SystemDtbOptions {
        model: Some(format!("rhetsim,{}", expanded.name)),
        bootargs: ctx.desc.append.clone(),
        initrd,
    };
    let generated =
        crate::system_desc::generate_domain_dtb(expanded, view.path(), catalog, &options)
            .map_err(|error| RhetError::InvalidConfig(format!("root DTB: {error}")))?;
    let patched = patch_root_dtb(RootDtbPatch {
        data: &generated,
        expanded,
        path: view.path(),
        catalog,
        bootargs: ctx.desc.append.as_deref(),
        initrd,
        boundary_nodes,
        memory_size: memory_override,
        dram_base,
        dram_size,
    })
    .map_err(|err| RhetError::InvalidConfig(format!("failed to patch DTB: {err}")))?;
    info!(
        target: "boot",
        "  DTB     @ 0x{:08X}  ({} bytes, generated)",
        dtb_addr,
        patched.len()
    );
    let digest = sha256(&patched);
    ctx.assets.push(LoadedBootAsset {
        kind: AssetKind::new(AssetKind::DTB),
        path: PathBuf::from("<generated>"),
        addr: dtb_addr,
        data: patched,
        digest,
    });
    Ok(ctx)
}

/// Whether a root executable boot core declares a generated DTB description.
fn root_requires_generated_dtb(
    view: &DomainView<'_>,
    catalog: &rhetsim_kit::ComponentCatalog,
) -> bool {
    view.units().iter().any(|unit| {
        let Some(class) = catalog.get(&unit.kind) else {
            return false;
        };
        let is_boot_core = class.behavior.boot.is_some()
            && rhetsim_kit::behavior::class_has_role(
                Some(catalog),
                &unit.kind,
                rhetsim_kit::ComponentRole::Executable,
            )
            && rhetsim_kit::behavior::class_has_role(
                Some(catalog),
                &unit.kind,
                rhetsim_kit::ComponentRole::BootProtocol,
            );
        is_boot_core
            && class
                .behavior
                .boot
                .as_ref()
                .and_then(|boot| boot.description.as_ref())
                .is_some_and(|description| {
                    description.format == rhetsim_kit::system_desc::SystemDescFormat::Dtb
                })
    })
}

/// Pick a generated root DTB load address inside DRAM.
fn root_dtb_address(requested: Option<u64>, dram_base: u64, dram_size: u64) -> u64 {
    let end = dram_base.saturating_add(dram_size);
    let candidate = requested.unwrap_or_else(|| dram_base.saturating_add(DEFAULT_DTB_OFFSET));
    if dram_size >= 0x10000 && candidate >= dram_base && candidate.saturating_add(0x10000) <= end {
        return candidate;
    }
    // Small DRAM regions: place the DTB in the top page of DRAM.
    let page = 0x1000u64;
    if end >= dram_base.saturating_add(page) {
        (end - page) & !(page - 1)
    } else {
        dram_base
    }
}

/// Inputs for generic root DTB preparation.
pub struct RootDtbPatch<'a, 'nodes> {
    pub data: &'a [u8],
    pub expanded: &'a ExpandedManifest,
    pub path: &'a DomainPath,
    pub catalog: &'a rhetsim_kit::ComponentCatalog,
    pub bootargs: Option<&'a str>,
    pub initrd: Option<(u64, u64)>,
    pub boundary_nodes: &'a [BoundaryDtNode<'nodes>],
    pub memory_size: Option<u64>,
    pub dram_base: u64,
    pub dram_size: u64,
}

/// Apply generic root DTB preparation: `/chosen`, explicit memory override,
/// component describer overlay and boundary channel nodes.
pub fn patch_root_dtb(patch: RootDtbPatch<'_, '_>) -> RhetResult<Vec<u8>> {
    let RootDtbPatch {
        data,
        expanded,
        path,
        catalog,
        bootargs,
        initrd,
        boundary_nodes,
        memory_size,
        dram_base,
        dram_size,
    } = patch;
    let mut fdt = Fdt::parse(data)
        .map_err(|error| RhetError::InvalidConfig(format!("patch DTB: {error}")))?;
    let board_cpus = rhetsim_manifest::dtb::count_cpu_nodes(&fdt);
    fdt.patch_chosen(&ChosenPatch {
        bootargs: bootargs.map(str::to_string),
        initrd,
    })
    .map_err(|error| RhetError::InvalidConfig(format!("patch DTB: {error}")))?;
    apply_memory_override(&mut fdt, memory_size, dram_base, dram_size)
        .map_err(RhetError::InvalidConfig)?;
    let mut overlay = DtbOverlay::from_fdt(&fdt);
    apply_dtb_overlay(
        expanded,
        path,
        catalog,
        &mut overlay,
        None,
        Some(board_cpus),
    )?;
    let view = DomainView::at(expanded, path)?;
    let interrupt_spec_for = |parent: &str| -> InterruptSpecEncoding {
        view.units()
            .iter()
            .find(|unit| unit.id == parent)
            .and_then(|unit| catalog.get(&unit.kind))
            .and_then(|class| class.behavior.system_description.as_ref())
            .and_then(|description| description.interrupt_spec)
            .unwrap_or_default()
    };
    for node in boundary_nodes {
        let spec = node.irq_parent.map(interrupt_spec_for).unwrap_or_default();
        add_boundary_node(&mut overlay, node, spec)?;
    }
    let tree = overlay
        .finish()
        .map_err(|error| RhetError::InvalidConfig(format!("patch DTB: {error}")))?;
    tree.to_bytes()
        .map_err(|error| RhetError::InvalidConfig(format!("patch DTB: {error}")))
}

fn add_boundary_node(
    overlay: &mut DtbOverlay,
    spec: &BoundaryDtNode<'_>,
    interrupt_spec: InterruptSpecEncoding,
) -> RhetResult<()> {
    let path = format!("/soc/channel@{:x}", spec.base);
    overlay.add_node(&path)?;
    overlay.set_property(
        &path,
        "compatible",
        PropValue::strings(&["rhetsim,boundary-channel"]),
    )?;
    overlay.set_property(
        &path,
        "reg",
        PropValue::cells(&address_size_cells(spec.base, spec.size)),
    )?;
    if let (Some(irq), Some(parent)) = (spec.irq, spec.irq_parent) {
        let line = [SystemDescIrq {
            irq,
            parent: Some(parent.to_string()),
        }];
        set_interrupt_properties_with(overlay, &path, &line, &|_| interrupt_spec)?;
    }
    overlay.set_property(
        &path,
        "rhetsim,boundary-id",
        PropValue::string(spec.boundary_id),
    )?;
    overlay.set_property(&path, "rhetsim,side", PropValue::string(spec.side))?;
    overlay.set_property(&path, "status", PropValue::string("okay"))?;
    Ok(())
}

fn apply_memory_override(
    fdt: &mut Fdt,
    memory_size: Option<u64>,
    dram_base: u64,
    dram_size: u64,
) -> Result<(), String> {
    let Some(size) = memory_size else {
        return Ok(());
    };
    let Some(node) = find_node_with_device_type(&mut fdt.root, "memory") else {
        return Ok(());
    };
    let base = node.cells("reg").and_then(|cells| match cells.as_slice() {
        [high, low, ..] => Some((u64::from(*high) << 32) | u64::from(*low)),
        _ => None,
    });
    let Some(base) = base else {
        return Ok(());
    };
    let dram_end = dram_base
        .checked_add(dram_size)
        .ok_or_else(|| "domain DRAM range overflows".to_string())?;
    let end = base
        .checked_add(size)
        .ok_or_else(|| "memory override range overflows".to_string())?;
    if base < dram_base || end > dram_end {
        return Err(format!(
            "memory override {size:#x} at DTB base {base:#x} exceeds the domain DRAM range {:#x}..{:#x}",
            dram_base, dram_end
        ));
    }
    node.set_property(Property::cells("reg", &address_size_cells(base, size)));
    Ok(())
}

fn prepare_child_context(
    view: &DomainView<'_>,
    mut ctx: BootContext,
    cpu_count: usize,
    catalog: &rhetsim_kit::ComponentCatalog,
) -> RhetResult<BootContext> {
    let (dram_base, _dram_size) = rhetsim_manifest::boot_plan::domain_dram(view, catalog);
    let kernel = ctx.asset(AssetKind::KERNEL).cloned();
    let firmware = ctx.asset(AssetKind::FIRMWARE).cloned();
    if let Some(firmware) = &firmware {
        info!(
            target: "loader",
            "  child '{}' firmware {} bytes -> 0x{:08X}",
            view.path().as_str(),
            firmware.data.len(),
            firmware.addr
        );
    }
    if let Some(kernel) = &kernel {
        info!(
            target: "loader",
            "  child '{}' kernel {} bytes -> 0x{:08X}",
            view.path().as_str(),
            kernel.data.len(),
            kernel.addr
        );
    }
    if kernel.is_none() {
        return Ok(ctx);
    }
    let initrd = ctx.asset(AssetKind::INITRD).cloned().map(|asset| {
        let end = asset.addr.saturating_add(asset.data.len() as u64);
        info!(
            target: "loader",
            "  child '{}' initrd {} bytes -> 0x{:08X}..0x{:08X}",
            view.path().as_str(),
            asset.data.len(),
            asset.addr,
            end
        );
        (asset.addr, end)
    });
    let explicit_append = ctx.desc.append.clone().filter(|append| !append.is_empty());
    let default_bootargs = format!(
        "earlycon=sbi console=ttyS0 printk.time=1 rhetsim.domain={}",
        view.path().as_str()
    );
    let dtb_addr = ctx
        .desc
        .dtb_addr
        .unwrap_or(dram_base.saturating_add(DEFAULT_DTB_OFFSET));
    let explicit = ctx.asset(AssetKind::DTB).cloned();
    let (bytes, generated) = match explicit.clone() {
        Some(dtb) => {
            let nodes = rhetsim_manifest::dtb::count_cpu_nodes_bytes(&dtb.data)
                .map_err(|error| RhetError::InvalidConfig(format!("child DTB: {error}")))?;
            if nodes != cpu_count {
                return Err(RhetError::InvalidConfig(format!(
                    "child DTB has {nodes} CPU node(s) but the domain has {cpu_count}"
                )));
            }
            // An explicit child DTB keeps its own /chosen/bootargs unless the
            // manifest supplies an explicit `append`.
            let patched = rhetsim_fdt::patch_chosen_bytes(
                &dtb.data,
                &ChosenPatch {
                    bootargs: explicit_append.clone(),
                    initrd: Some(initrd.unwrap_or((0, 0))),
                },
            )
            .map_err(|error| RhetError::InvalidConfig(format!("child DTB: {error}")))?;
            (patched, false)
        }
        None => {
            let bootargs = explicit_append.unwrap_or(default_bootargs);
            let bytes = generate_child_dtb(view, &bootargs, initrd, catalog, dtb_addr)?;
            (bytes, true)
        }
    };
    info!(
        target: "loader",
        "  child '{}' DTB {} bytes -> 0x{:08X} ({})",
        view.path().as_str(),
        bytes.len(),
        dtb_addr,
        if generated { "generated" } else { "manifest" }
    );
    match explicit {
        Some(dtb) => replace_dtb_asset(&mut ctx, &dtb, bytes),
        None => {
            let data = bytes;
            let digest = sha256(&data);
            ctx.assets.push(LoadedBootAsset {
                kind: AssetKind::new(AssetKind::DTB),
                path: PathBuf::from("<generated>"),
                addr: dtb_addr,
                data,
                digest,
            });
        }
    }
    Ok(ctx)
}

fn generate_child_dtb(
    view: &DomainView<'_>,
    bootargs: &str,
    initrd: Option<(u64, u64)>,
    catalog: &rhetsim_kit::ComponentCatalog,
    _dtb_addr: u64,
) -> RhetResult<Vec<u8>> {
    let options = crate::system_desc::SystemDtbOptions {
        model: Some(format!("rhetsim,{}", view.expanded().name)),
        bootargs: Some(bootargs.to_string()),
        initrd,
    };
    let bytes =
        crate::system_desc::generate_domain_dtb(view.expanded(), view.path(), catalog, &options)
            .map_err(|error| RhetError::InvalidConfig(format!("child DTB: {error}")))?;
    Fdt::parse(&bytes).map_err(|error| RhetError::InvalidConfig(format!("child DTB: {error}")))?;
    Ok(bytes)
}

fn replace_dtb_asset(ctx: &mut BootContext, previous: &LoadedBootAsset, data: Vec<u8>) {
    if let Some(asset) = ctx
        .assets
        .iter_mut()
        .find(|asset| asset.kind.name() == AssetKind::DTB)
    {
        asset.path = previous.path.clone();
        asset.addr = previous.addr;
        asset.digest = sha256(&data);
        asset.data = data;
    }
}

pub fn address_size_cells(base: u64, size: u64) -> Vec<u32> {
    vec![
        (base >> 32) as u32,
        base as u32,
        (size >> 32) as u32,
        size as u32,
    ]
}

fn find_node_with_device_type<'a>(node: &'a mut Node, kind: &str) -> Option<&'a mut Node> {
    if node.string("device_type") == Some(kind) {
        return Some(node);
    }
    for child in &mut node.children {
        if let Some(found) = find_node_with_device_type(child, kind) {
            return Some(found);
        }
    }
    None
}
