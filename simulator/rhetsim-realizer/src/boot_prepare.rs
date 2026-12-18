//! Domain boot preparation performed by the platform before realization.
//!
//! The platform loads each declared boot asset into a [`BootContext`] and
//! prepares the device tree / generated child DTB here, before the
//! architecture boot protocol (`BootProtocol::prepare_boot`) materializes the
//! assets into the machine core. The CLI no longer rewrites DTBs after
//! realization: what the realizer reads is the final tree the guest sees.

use crate::boot::load_boot_context;
use rhetsim_core::boot::{BootAssetKind, BootContext, LoadedBootAsset};
use rhetsim_core::digest::sha256;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_dtb::{DtbBuilder, DtbOptions, RiscvProfileSource};
use rhetsim_fdt::{ChosenPatch, Fdt, Node, Property};
use rhetsim_kit::DomainPath;
use rhetsim_manifest::boot_plan::DEFAULT_DTB_OFFSET;
use rhetsim_manifest::expanded::ExpandedManifest;
use rhetsim_manifest::DomainView;
use std::path::PathBuf;
use tracing::info;

/// One boundary side window described in the root device tree.
#[derive(Debug, Clone)]
pub struct BoundaryDtNode<'a> {
    /// Window base address in the root domain.
    pub base: u64,
    /// Window size in bytes.
    pub size: u64,
    /// Optional PLIC IRQ line.
    pub irq: Option<u32>,
    /// Boundary id (`rhetsim,boundary-id`).
    pub boundary_id: &'a str,
    /// Side name (`rhetsim,side`).
    pub side: &'a str,
}

/// QEMU-virt PCIe host bridge layout.
#[derive(Clone, Copy)]
struct PciDtSpec {
    ecam_base: u64,
    ecam_size: u64,
    mmio_base: u64,
    mmio_size: u64,
    devices: u32,
}

const PCI_ECAM_BASE: u64 = 0x3000_0000;
const PCI_ECAM_SIZE: u64 = 0x0100_0000;
const PCI_MMIO_BASE: u64 = 0x4000_0000;
const PCI_MMIO_SIZE: u64 = 0x4000_0000;
const PCI_INTX_IRQ_BASE: u32 = 32;
const PCI_INTX_LINES_PER_PORT: u32 = 4;
const PCI_ROOT_PORT_FIRST_DEV: u32 = 4;
const PCI_ROOT_PORT_STRIDE: u32 = 4;
const SIFIVE_TEST_SIZE: u64 = 0x1000;
const VIRTIO_MMIO_SIZE: u64 = 0x1000;

/// Load and prepare the boot context of one domain.
///
/// For RISC-V domains this patches the root DTB (bootargs, initrd, memory
/// size, virtio/boundary/PCIe/finisher nodes) and validates or generates the
/// active-child DTB. Other architectures keep the loaded assets unchanged.
#[allow(clippy::too_many_arguments)]
pub fn prepare_boot_context(
    expanded: &ExpandedManifest,
    path: &DomainPath,
    boot: &rhetsim_manifest::manifest::BootDesc,
    manifest_dir: &std::path::Path,
    dram_base: u64,
    boundary_nodes: &[BoundaryDtNode<'_>],
    catalog: &rhetsim_kit::ComponentCatalog,
    memory_override: Option<u64>,
) -> OmniResult<BootContext> {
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
) -> OmniResult<BootContext> {
    let Some(dtb) = ctx.asset(BootAssetKind::Dtb).cloned() else {
        return Ok(ctx);
    };
    let (dram_base, dram_size) = rhetsim_manifest::boot_plan::domain_dram(view, catalog);
    let initrd = match ctx.asset(BootAssetKind::Initrd) {
        Some(asset) => {
            let end = asset
                .addr
                .checked_add(asset.data.len() as u64)
                .ok_or_else(|| OmniError::InvalidConfig("initrd address overflow".to_string()))?;
            if asset.addr < dram_base || end > dram_base.saturating_add(dram_size) {
                return Err(OmniError::InvalidConfig(format!(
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
    let virtio_nodes: Vec<(u64, u64, u32)> = view
        .units()
        .iter()
        .filter_map(|unit| {
            if unit.kind != "rhetsim-io-virtio-blk" && unit.kind != "rhetsim-io-virtio-net" {
                return None;
            }
            let base = view.target_base(&unit.id)?;
            let size = view.target_window(&unit.id).unwrap_or(VIRTIO_MMIO_SIZE);
            let irq = view.irq_number(&unit.id).unwrap_or(0);
            Some((base, size, irq))
        })
        .collect();
    let test_base = view
        .first_of_kind("rhetsim-misc-sifive-test")
        .and_then(|unit| view.target_base(&unit.id))
        .unwrap_or(0);
    let pci_spec = view.first_of_kind("rhetsim-bus-pci").map(|unit| {
        let config = &unit.config;
        let mut devices = view
            .units()
            .iter()
            .filter(|unit| {
                unit.kind == "rhetsim-io-virtio-blk-pci" || unit.kind == "rhetsim-io-virtio-net-pci"
            })
            .count() as u32;
        for slot in &expanded.slots {
            if let Some(bdf) = slot.bdf {
                devices = devices.max(u32::from(bdf.bus));
            }
        }
        PciDtSpec {
            ecam_base: config
                .get("ecam_base")
                .and_then(|value| value.as_u64())
                .unwrap_or(PCI_ECAM_BASE),
            ecam_size: config
                .get("ecam_size")
                .and_then(|value| value.as_u64())
                .unwrap_or(PCI_ECAM_SIZE),
            mmio_base: config
                .get("mmio_base")
                .and_then(|value| value.as_u64())
                .unwrap_or(PCI_MMIO_BASE),
            mmio_size: config
                .get("mmio_size")
                .and_then(|value| value.as_u64())
                .unwrap_or(PCI_MMIO_SIZE),
            devices,
        }
    });
    let patched = patch_boot_dtb(
        &dtb.data,
        &DtbPatchSpec {
            bootargs: ctx.desc.append.as_deref(),
            initrd,
            memory_size: memory_override,
            dram_base,
            dram_size,
            virtio_nodes: &virtio_nodes,
            boundary_nodes,
            pci: pci_spec.as_ref(),
            reset_mmio: (test_base != 0).then_some(test_base),
        },
    )
    .map_err(|err| OmniError::InvalidConfig(format!("failed to patch DTB: {err}")))?;
    replace_dtb_asset(&mut ctx, &dtb, patched);
    Ok(ctx)
}

fn prepare_child_context(
    view: &DomainView<'_>,
    mut ctx: BootContext,
    cpu_count: usize,
    catalog: &rhetsim_kit::ComponentCatalog,
) -> OmniResult<BootContext> {
    let (dram_base, _dram_size) = rhetsim_manifest::boot_plan::domain_dram(view, catalog);
    let kernel = ctx.asset(BootAssetKind::Kernel).cloned();
    let firmware = ctx.asset(BootAssetKind::Firmware).cloned();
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
    let initrd = ctx.asset(BootAssetKind::Initrd).cloned().map(|asset| {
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
    let explicit = ctx.asset(BootAssetKind::Dtb).cloned();
    let (bytes, generated) = match explicit.clone() {
        Some(dtb) => {
            let nodes = rhetsim_manifest::dtb::count_cpu_nodes_bytes(&dtb.data)
                .map_err(|error| OmniError::InvalidConfig(format!("child DTB: {error}")))?;
            if nodes != cpu_count {
                return Err(OmniError::InvalidConfig(format!(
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
            .map_err(|error| OmniError::InvalidConfig(format!("child DTB: {error}")))?;
            (patched, false)
        }
        None => {
            let bootargs = explicit_append.unwrap_or(default_bootargs);
            let bytes = generate_child_dtb(view, &bootargs, initrd, dtb_addr)?;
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
                kind: BootAssetKind::Dtb,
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
    dtb_addr: u64,
) -> OmniResult<Vec<u8>> {
    let mut manifest = view.to_manifest();
    for unit in &mut manifest.units {
        if unit.kind != "rhetsim-cpu-riscv" {
            continue;
        }
        if !unit.config.is_object() {
            unit.config = serde_json::json!({});
        }
        let config = unit
            .config
            .as_object_mut()
            .expect("config was normalized above");
        if !config.contains_key("cpu_type") && !config.contains_key("isa") {
            config.insert(
                "cpu_type".to_string(),
                serde_json::Value::String("rhetsim-rv64imac".to_string()),
            );
        }
    }
    let uart = view.first_of_kind("rhetsim-io-uart").ok_or_else(|| {
        OmniError::InvalidConfig("child DTB generation requires a UART".to_string())
    })?;
    let options = DtbOptions {
        model: "rhetsim,riscv-virt".to_string(),
        compatible: "riscv-virtio".to_string(),
        bootargs: Some(bootargs.to_string()),
        initrd,
        uart_irq: view.irq_number(&uart.id).unwrap_or(10),
        include_test: false,
        dtb_addr: Some(dtb_addr),
        ..DtbOptions::default()
    };
    let bytes = DtbBuilder::new(&manifest, &RiscvProfileSource)
        .map_err(|error| OmniError::InvalidConfig(format!("child DTB: {error}")))?
        .options(options)
        .build()
        .map_err(|error| OmniError::InvalidConfig(format!("child DTB: {error}")))?;
    Fdt::parse(&bytes).map_err(|error| OmniError::InvalidConfig(format!("child DTB: {error}")))?;
    Ok(bytes)
}

fn replace_dtb_asset(ctx: &mut BootContext, previous: &LoadedBootAsset, data: Vec<u8>) {
    if let Some(asset) = ctx
        .assets
        .iter_mut()
        .find(|asset| asset.kind == BootAssetKind::Dtb)
    {
        asset.path = previous.path.clone();
        asset.addr = previous.addr;
        asset.digest = sha256(&data);
        asset.data = data;
    }
}

/// Context for one boot DTB patch pass.
struct DtbPatchSpec<'a> {
    bootargs: Option<&'a str>,
    initrd: Option<(u64, u64)>,
    memory_size: Option<u64>,
    /// Domain DRAM range for validating a memory override.
    dram_base: u64,
    dram_size: u64,
    virtio_nodes: &'a [(u64, u64, u32)],
    boundary_nodes: &'a [BoundaryDtNode<'a>],
    pci: Option<&'a PciDtSpec>,
    reset_mmio: Option<u64>,
}

fn patch_boot_dtb(data: &[u8], spec: &DtbPatchSpec<'_>) -> Result<Vec<u8>, String> {
    let mut fdt = Fdt::parse(&crate::boot::patch_chosen(
        data,
        spec.bootargs,
        spec.initrd,
    )?)
    .map_err(|error| error.to_string())?;
    if let Some(size) = spec.memory_size {
        if let Some(node) = find_node_with_device_type(&mut fdt.root, "memory") {
            let base = node.cells("reg").and_then(|cells| match cells.as_slice() {
                [high, low, ..] => Some((u64::from(*high) << 32) | u64::from(*low)),
                _ => None,
            });
            if let Some(base) = base {
                let dram_end = spec
                    .dram_base
                    .checked_add(spec.dram_size)
                    .ok_or_else(|| "domain DRAM range overflows".to_string())?;
                let end = base
                    .checked_add(size)
                    .ok_or_else(|| "memory override range overflows".to_string())?;
                if base < spec.dram_base || end > dram_end {
                    return Err(format!(
                        "memory override {size:#x} at DTB base {base:#x} exceeds the domain DRAM range {:#x}..{:#x}",
                        spec.dram_base, dram_end
                    ));
                }
                node.set_property(Property::cells("reg", &address_size_cells(base, size)));
            }
        }
    }
    if let Some(base) = spec.reset_mmio {
        if let Some(node) = find_test_node(&mut fdt.root) {
            node.name = format!("test@{base:x}");
            node.set_property(Property::cells(
                "reg",
                &address_size_cells(base, SIFIVE_TEST_SIZE),
            ));
        }
    }
    if !spec.virtio_nodes.is_empty() {
        let plic = plic_phandle(&fdt.root).ok_or_else(|| "DTB has no PLIC phandle".to_string())?;
        let nodes: Vec<Node> = spec
            .virtio_nodes
            .iter()
            .map(|(base, size, irq)| {
                let mut node = Node::new(format!("virtio_mmio@{base:x}"));
                node.set_property(Property::strings("compatible", &["virtio,mmio"]));
                node.set_property(Property::cells("reg", &address_size_cells(*base, *size)));
                node.set_property(Property::cells("interrupt-parent", &[plic]));
                node.set_property(Property::cells("interrupts", &[*irq]));
                node
            })
            .collect();
        let parent = match fdt
            .root
            .children
            .iter()
            .position(|child| child.name == "soc")
        {
            Some(index) => &mut fdt.root.children[index],
            None => &mut fdt.root,
        };
        for node in nodes {
            if parent.child(&node.name).is_none() {
                parent.add_child(node);
            }
        }
    }
    if !spec.boundary_nodes.is_empty() {
        let plic = if spec.boundary_nodes.iter().any(|node| node.irq.is_some()) {
            Some(plic_phandle(&fdt.root).ok_or_else(|| "DTB has no PLIC phandle".to_string())?)
        } else {
            None
        };
        let nodes: Vec<Node> = spec
            .boundary_nodes
            .iter()
            .map(|spec| {
                let mut node = Node::new(format!("channel@{:x}", spec.base));
                node.set_property(Property::strings(
                    "compatible",
                    &["rhetsim,boundary-channel"],
                ));
                node.set_property(Property::cells(
                    "reg",
                    &address_size_cells(spec.base, spec.size),
                ));
                if let (Some(irq), Some(plic)) = (spec.irq, plic) {
                    node.set_property(Property::cells("interrupt-parent", &[plic]));
                    node.set_property(Property::cells("interrupts", &[irq]));
                }
                node.set_property(Property::string("rhetsim,boundary-id", spec.boundary_id));
                node.set_property(Property::string("rhetsim,side", spec.side));
                node.set_property(Property::string("status", "okay"));
                node
            })
            .collect();
        let parent = match fdt
            .root
            .children
            .iter()
            .position(|child| child.name == "soc")
        {
            Some(index) => &mut fdt.root.children[index],
            None => &mut fdt.root,
        };
        for node in nodes {
            if parent.child(&node.name).is_none() {
                parent.add_child(node);
            }
        }
    }
    if let Some(pci) = spec.pci {
        let plic = plic_phandle(&fdt.root).ok_or_else(|| "DTB has no PLIC phandle".to_string())?;
        let mut node = Node::new(format!("pci@{:x}", pci.ecam_base));
        node.set_property(Property::strings("compatible", &["pci-host-ecam-generic"]));
        node.set_property(Property::string("device_type", "pci"));
        node.set_property(Property::cells("#address-cells", &[3]));
        node.set_property(Property::cells("#size-cells", &[2]));
        node.set_property(Property::cells("#interrupt-cells", &[1]));
        node.set_property(Property::cells(
            "reg",
            &address_size_cells(pci.ecam_base, pci.ecam_size),
        ));
        let last_bus = (pci.ecam_size / 0x10_0000).saturating_sub(1) as u32;
        node.set_property(Property::cells("bus-range", &[0, last_bus]));
        node.set_property(Property::cells(
            "ranges",
            &[
                0x0200_0000,
                (pci.mmio_base >> 32) as u32,
                pci.mmio_base as u32,
                (pci.mmio_base >> 32) as u32,
                pci.mmio_base as u32,
                (pci.mmio_size >> 32) as u32,
                pci.mmio_size as u32,
            ],
        ));
        node.set_property(Property::cells("interrupt-map-mask", &[0xffff, 0, 0, 7]));
        let mut map = Vec::with_capacity(pci.devices as usize * 4 * 6);
        for port in 0..pci.devices {
            let devfn = (PCI_ROOT_PORT_FIRST_DEV + port * PCI_ROOT_PORT_STRIDE) << 11;
            let irq_base = PCI_INTX_IRQ_BASE + port * PCI_INTX_LINES_PER_PORT;
            for pin in 1..=4u32 {
                map.extend_from_slice(&[devfn, 0, 0, pin, plic, irq_base + pin - 1]);
            }
        }
        node.set_property(Property::cells("interrupt-map", &map));
        if fdt.root.child(&node.name).is_none() {
            fdt.root.add_child(node);
        }
    }
    fdt.to_bytes().map_err(|error| error.to_string())
}

fn address_size_cells(base: u64, size: u64) -> Vec<u32> {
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

fn find_test_node(node: &mut Node) -> Option<&mut Node> {
    if node.name.starts_with("test@") {
        return Some(node);
    }
    for child in &mut node.children {
        if let Some(found) = find_test_node(child) {
            return Some(found);
        }
    }
    None
}

fn plic_phandle(node: &Node) -> Option<u32> {
    if let Some(compatible) = node.property("compatible") {
        let is_plic = compatible
            .as_strings()
            .is_some_and(|values| values.contains(&"riscv,plic0"))
            || compatible.as_str() == Some("riscv,plic0");
        if is_plic {
            return node
                .cells("phandle")
                .and_then(|cells| cells.first().copied());
        }
    }
    node.children.iter().find_map(plic_phandle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_dtb() -> Vec<u8> {
        let mut plic = Node::new("plic@c000000");
        plic.set_property(Property::strings("compatible", &["riscv,plic0"]));
        plic.set_property(Property::cells("phandle", &[7]));
        let mut soc = Node::new("soc");
        soc.add_child(plic);
        let mut root = Node::new("");
        root.add_child(soc);
        Fdt { root }.to_bytes().expect("build base DTB")
    }

    fn dtb_with_memory(base: u64, size: u64) -> Vec<u8> {
        let mut memory = Node::new(format!("memory@{base:x}"));
        memory.set_property(Property::strings("device_type", &["memory"]));
        memory.set_property(Property::cells("reg", &address_size_cells(base, size)));
        let mut root = Node::new("");
        root.add_child(memory);
        Fdt { root }.to_bytes().expect("build memory DTB")
    }

    fn dtb_memory_reg(data: &[u8]) -> Option<(u64, u64)> {
        let fdt = Fdt::parse(data).expect("parse");
        let node = fdt
            .root
            .children
            .iter()
            .find(|child| child.name.starts_with("memory@"))?;
        let cells = node.cells("reg")?;
        match cells.as_slice() {
            [high, low, high2, low2] => Some((
                (u64::from(*high) << 32) | u64::from(*low),
                (u64::from(*high2) << 32) | u64::from(*low2),
            )),
            _ => None,
        }
    }

    #[test]
    fn memory_node_is_untouched_without_an_override() {
        // The K230 board DTB deliberately declares less than the board DRAM;
        // without -m the node must stay exactly as authored.
        let data = dtb_with_memory(0x8200_0000, 0x07E0_0000);
        let patched = patch_boot_dtb(
            &data,
            &DtbPatchSpec {
                bootargs: None,
                initrd: None,
                memory_size: None,
                dram_base: 0x0,
                dram_size: 0x2000_0000,
                virtio_nodes: &[],
                boundary_nodes: &[],
                pci: None,
                reset_mmio: None,
            },
        )
        .expect("patch");
        assert_eq!(
            dtb_memory_reg(&patched),
            Some((0x8200_0000, 0x07E0_0000)),
            "memory node must be untouched without an override"
        );
    }

    #[test]
    fn memory_override_within_dram_range_patches_the_node() {
        let data = dtb_with_memory(0x8000_0000, 0x2000_0000);
        let patched = patch_boot_dtb(
            &data,
            &DtbPatchSpec {
                bootargs: None,
                initrd: None,
                memory_size: Some(0x4000_0000),
                dram_base: 0x8000_0000,
                dram_size: 0x4000_0000,
                virtio_nodes: &[],
                boundary_nodes: &[],
                pci: None,
                reset_mmio: None,
            },
        )
        .expect("patch");
        assert_eq!(
            dtb_memory_reg(&patched),
            Some((0x8000_0000, 0x4000_0000)),
            "override must resize the node in place"
        );
    }

    #[test]
    fn memory_override_beyond_dram_range_is_rejected() {
        let data = dtb_with_memory(0x8200_0000, 0x07E0_0000);
        // 0x8200_0000 + 0x2000_0000 = 0xA200_0000 lies beyond the 512MiB
        // DRAM at 0x0..0x2000_0000.
        let error = patch_boot_dtb(
            &data,
            &DtbPatchSpec {
                bootargs: None,
                initrd: None,
                memory_size: Some(0x2000_0000),
                dram_base: 0x0,
                dram_size: 0x2000_0000,
                virtio_nodes: &[],
                boundary_nodes: &[],
                pci: None,
                reset_mmio: None,
            },
        )
        .expect_err("out-of-range override must fail");
        assert!(error.contains("exceeds the domain DRAM range"), "{error}");
    }

    #[test]
    fn boundary_boot_dtb_node_is_generated() {
        let base = Fdt::parse(&base_dtb()).expect("parse base");
        assert!(plic_phandle(&base.root).is_some());
        let specs = [BoundaryDtNode {
            base: 0x3000_0000,
            size: 0x1000,
            irq: Some(5),
            boundary_id: "mbox0",
            side: "a",
        }];
        let patched = patch_boot_dtb(
            &base_dtb(),
            &DtbPatchSpec {
                bootargs: None,
                initrd: None,
                memory_size: None,
                dram_base: 0x8000_0000,
                dram_size: 0x4000_0000,
                virtio_nodes: &[],
                boundary_nodes: &specs,
                pci: None,
                reset_mmio: None,
            },
        )
        .expect("patch DTB");
        let fdt = Fdt::parse(&patched).expect("parse patched DTB");
        let node = fdt.find("/soc/channel@30000000").expect("channel node");
        assert_eq!(
            node.property("compatible")
                .and_then(|property| property.as_strings()),
            Some(vec!["rhetsim,boundary-channel"])
        );
        assert_eq!(node.cells("reg"), Some(vec![0, 0x3000_0000, 0, 0x1000]));
        assert_eq!(node.cells("interrupt-parent"), Some(vec![7]));
        assert_eq!(node.cells("interrupts"), Some(vec![5]));
        assert_eq!(node.string("rhetsim,boundary-id"), Some("mbox0"));
        assert_eq!(node.string("rhetsim,side"), Some("a"));
        assert_eq!(node.string("status"), Some("okay"));
    }

    #[test]
    fn boundary_dtb_without_irq_omits_interrupts() {
        let specs = [BoundaryDtNode {
            base: 0x3000_1000,
            size: 0x1000,
            irq: None,
            boundary_id: "mbox1",
            side: "b",
        }];
        let patched = patch_boot_dtb(
            &base_dtb(),
            &DtbPatchSpec {
                bootargs: None,
                initrd: None,
                memory_size: None,
                dram_base: 0x8000_0000,
                dram_size: 0x4000_0000,
                virtio_nodes: &[],
                boundary_nodes: &specs,
                pci: None,
                reset_mmio: None,
            },
        )
        .expect("patch DTB");
        let fdt = Fdt::parse(&patched).expect("parse patched DTB");
        let node = fdt.find("/soc/channel@30001000").expect("channel node");
        assert_eq!(
            node.property("compatible")
                .and_then(|property| property.as_strings()),
            Some(vec!["rhetsim,boundary-channel"])
        );
        assert!(node.property("interrupt-parent").is_none());
        assert!(node.property("interrupts").is_none());
        assert_eq!(node.string("rhetsim,side"), Some("b"));
    }
}
