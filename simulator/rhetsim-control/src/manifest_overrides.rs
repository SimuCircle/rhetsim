//! CLI-independent manifest overrides applied before realization.
//!
//! CLI mode parses flags into [`BootOverrides`]; this module owns the
//! component-kind-aware manifest normalization and unit/bus injection so entry
//! stays a flag parser and providers/manifest remain the single execution
//! source.

use rhetsim_core::digest::{canonical_json, sha256_prefixed, JsonValue};
use rhetsim_kit::behavior::{class_has_attach, class_has_role, AttachRole};
use rhetsim_kit::{ComponentCatalog, ComponentRole};
use rhetsim_manifest::manifest::{BusDesc, IrqConnectionDesc, MemTargetDesc};
use rhetsim_virtio_api::{NetBackendKind, VIRTIO_MMIO_SIZE};
use std::collections::BTreeMap;

/// Cli flags that override a loaded manifest before expansion.
#[derive(Clone, Debug, Default)]
pub struct BootOverrides {
    /// Guest memory size in bytes (`-m`).
    pub memory: Option<u64>,
    /// SD card image attached to the root SDHCI unit.
    pub sd_image: Option<String>,
    /// Virtio-mmio block disks.
    pub virtio_blk: Vec<String>,
    /// Request a virtio-mmio NIC.
    pub virtio_net: bool,
    /// Virtio-net backend specification.
    pub net_backend: Option<String>,
    /// PCI virtio block disks.
    pub pci_virtio_blk: Vec<String>,
    /// Request a PCI virtio NIC.
    pub pci_virtio_net: bool,
    /// PCI virtio-net backend specification.
    pub pci_net_backend: Option<String>,
    /// Boot firmware path override.
    pub firmware: Option<String>,
    /// Boot kernel path override.
    pub kernel: Option<String>,
    /// Boot initrd path override.
    pub initrd: Option<String>,
    /// Boot DTB path override.
    pub dtb: Option<String>,
    /// Boot kernel load address override.
    pub kernel_addr: Option<u64>,
    /// Boot DTB load address override.
    pub dtb_addr: Option<u64>,
    /// Boot initrd load address override.
    pub initrd_addr: Option<u64>,
    /// Kernel command line override.
    pub append: Option<String>,
}

impl BootOverrides {
    fn has_boot_assets(&self) -> bool {
        self.firmware.is_some()
            || self.kernel.is_some()
            || self.initrd.is_some()
            || self.dtb.is_some()
            || self.kernel_addr.is_some()
            || self.dtb_addr.is_some()
            || self.initrd_addr.is_some()
            || self.append.is_some()
    }

    /// Canonical digest of the non-default override values, if any override
    /// was supplied. Used to record the applied CLI overrides in evidence.
    pub fn digest(&self) -> Option<String> {
        let mut fields = BTreeMap::new();
        if let Some(memory) = self.memory {
            fields.insert("memory".to_string(), JsonValue::Number(memory.to_string()));
        }
        if let Some(sd_image) = &self.sd_image {
            fields.insert("sd_image".to_string(), JsonValue::String(sd_image.clone()));
        }
        if !self.virtio_blk.is_empty() {
            fields.insert(
                "virtio_blk".to_string(),
                JsonValue::Array(
                    self.virtio_blk
                        .iter()
                        .map(|disk| JsonValue::String(disk.clone()))
                        .collect(),
                ),
            );
        }
        if self.virtio_net {
            fields.insert("virtio_net".to_string(), JsonValue::Bool(true));
        }
        if let Some(backend) = &self.net_backend {
            fields.insert(
                "net_backend".to_string(),
                JsonValue::String(backend.clone()),
            );
        }
        if !self.pci_virtio_blk.is_empty() {
            fields.insert(
                "pci_virtio_blk".to_string(),
                JsonValue::Array(
                    self.pci_virtio_blk
                        .iter()
                        .map(|disk| JsonValue::String(disk.clone()))
                        .collect(),
                ),
            );
        }
        if self.pci_virtio_net {
            fields.insert("pci_virtio_net".to_string(), JsonValue::Bool(true));
        }
        if let Some(backend) = &self.pci_net_backend {
            fields.insert(
                "pci_net_backend".to_string(),
                JsonValue::String(backend.clone()),
            );
        }
        if let Some(firmware) = &self.firmware {
            fields.insert("firmware".to_string(), JsonValue::String(firmware.clone()));
        }
        if let Some(kernel) = &self.kernel {
            fields.insert("kernel".to_string(), JsonValue::String(kernel.clone()));
        }
        if let Some(initrd) = &self.initrd {
            fields.insert("initrd".to_string(), JsonValue::String(initrd.clone()));
        }
        if let Some(dtb) = &self.dtb {
            fields.insert("dtb".to_string(), JsonValue::String(dtb.clone()));
        }
        if let Some(addr) = self.kernel_addr {
            fields.insert(
                "kernel_addr".to_string(),
                JsonValue::Number(addr.to_string()),
            );
        }
        if let Some(addr) = self.dtb_addr {
            fields.insert("dtb_addr".to_string(), JsonValue::Number(addr.to_string()));
        }
        if let Some(addr) = self.initrd_addr {
            fields.insert(
                "initrd_addr".to_string(),
                JsonValue::Number(addr.to_string()),
            );
        }
        if let Some(append) = &self.append {
            fields.insert("append".to_string(), JsonValue::String(append.clone()));
        }
        if fields.is_empty() {
            None
        } else {
            Some(sha256_prefixed(
                canonical_json(&JsonValue::Object(fields)).as_bytes(),
            ))
        }
    }
}

/// SHA-256 digest of an already expanded (and override-applied) manifest.
pub fn expanded_manifest_digest(expanded: &rhetsim_manifest::ExpandedManifest) -> Option<String> {
    let canonical = expanded.canonicalized().ok()?;
    let toml = canonical.to_toml().ok()?;
    Some(sha256_prefixed(toml.as_bytes()))
}

const VIRTIO_MMIO_FIRST_BASE: u64 = 0x1000_1000;
const VIRTIO_MMIO_FIRST_IRQ: u32 = 1;
const PCI_ECAM_BASE: u64 = 0x3000_0000;
const PCI_MMIO_BASE: u64 = 0x4000_0000;
const PCI_MMIO_SIZE: u64 = 0x4000_0000;
const PCI_INTX_IRQ_BASE: u32 = 32;
const PCI_INTX_LINES_PER_PORT: u32 = 4;

/// Return the first virtio-mmio slot at or after `preferred` that does not
/// overlap any existing memory target in `root`.
fn free_virtio_mmio_base(root: &rhetsim_manifest::DomainDesc, preferred: u64) -> u64 {
    let mut base = preferred.max(VIRTIO_MMIO_FIRST_BASE);
    loop {
        let end = base.saturating_add(VIRTIO_MMIO_SIZE);
        let mut conflict = false;
        for bus in &root.buses {
            let BusDesc::Mem { targets, .. } = bus else {
                continue;
            };
            for target in targets {
                let start = target.base;
                let target_end = target
                    .size
                    .map(|size| start.saturating_add(size))
                    .unwrap_or_else(|| start.saturating_add(VIRTIO_MMIO_SIZE));
                if base < target_end && start < end {
                    conflict = true;
                    break;
                }
            }
            if conflict {
                break;
            }
        }
        if !conflict {
            return base;
        }
        base = base.saturating_add(VIRTIO_MMIO_SIZE);
    }
}

fn attach_kind(catalog: &ComponentCatalog, role: AttachRole) -> Result<String, String> {
    catalog
        .find_by_attach(role)
        .map(|class| class.kind.clone())
        .ok_or_else(|| {
            format!(
                "component catalog has no class declaring attach role '{}'",
                role.name()
            )
        })
}

pub fn apply_boot_overrides(
    expanded: &mut rhetsim_manifest::ExpandedManifest,
    overrides: &BootOverrides,
    catalog: &rhetsim_kit::ComponentCatalog,
) -> Result<(), String> {
    let Some(root) = expanded
        .domains
        .iter_mut()
        .find(|domain| domain.parent.is_none())
    else {
        return Ok(());
    };

    // -m override: resize the first root DRAM and its bus mapping.
    if let Some(size) = overrides.memory {
        if let Some(dram) = root
            .units
            .iter_mut()
            .find(|unit| class_has_role(Some(catalog), &unit.kind, ComponentRole::MainMemory))
        {
            if !dram.config.is_object() {
                dram.config = serde_json::json!({});
            }
            dram.config["size"] = serde_json::json!(size);
            if let Some(config) = dram.config.as_object_mut() {
                config.remove("size_mb");
            }
            let dram_id = dram.id.clone();
            for bus in &mut root.buses {
                if let BusDesc::Mem { targets, .. } = bus {
                    for target in targets {
                        if target.unit == dram_id {
                            target.size = Some(size);
                        }
                    }
                }
            }
        }
    }

    // --sd-image: attach the card image to the root SDHCI unit.
    if let Some(image) = &overrides.sd_image {
        if let Some(sdhci) = root
            .units
            .iter_mut()
            .find(|unit| class_has_attach(Some(catalog), &unit.kind, AttachRole::ImageSlot))
        {
            if !sdhci.config.is_object() {
                sdhci.config = serde_json::json!({});
            }
            sdhci.config["image"] = serde_json::json!(image);
        }
    }

    // Helper closures over the root manifest.
    let find_plic = |root: &rhetsim_manifest::DomainDesc| -> Option<String> {
        root.units
            .iter()
            .find(|unit| {
                class_has_role(Some(catalog), &unit.kind, ComponentRole::IrqProvider)
                    && !class_has_role(Some(catalog), &unit.kind, ComponentRole::TimerSource)
            })
            .map(|unit| unit.id.clone())
    };
    let plic_id = find_plic(root);

    fn ensure_irq_bus(root: &mut rhetsim_manifest::DomainDesc) -> &mut Vec<IrqConnectionDesc> {
        if !root
            .buses
            .iter()
            .any(|bus| matches!(bus, BusDesc::Irq { .. }))
        {
            root.buses.push(BusDesc::Irq {
                id: "plic-irq".to_string(),
                connections: Vec::new(),
            });
        }
        let index = root
            .buses
            .iter()
            .position(|bus| matches!(bus, BusDesc::Irq { .. }))
            .expect("irq bus inserted above");
        match &mut root.buses[index] {
            BusDesc::Irq { connections, .. } => connections,
            _ => unreachable!(),
        }
    }
    let mem_bus_index = root
        .buses
        .iter()
        .position(|bus| matches!(bus, BusDesc::Mem { .. }));
    let add_target = |root: &mut rhetsim_manifest::DomainDesc, unit: &str, base: u64, size: u64| {
        let index = root
            .buses
            .iter()
            .position(|bus| matches!(bus, BusDesc::Mem { .. }));
        if let Some(index) = index {
            if let BusDesc::Mem { targets, .. } = &mut root.buses[index] {
                targets.push(MemTargetDesc {
                    unit: unit.to_string(),
                    base,
                    size: Some(size),
                    visible_to: None,
                });
            }
        }
    };
    let _ = mem_bus_index;

    // Normalize manifest-declared virtio-blk units authored against the old
    // in-tree layout: accept `disk`, strip legacy placement keys and fill in
    // missing bus target / PLIC IRQ connection defaults.
    let mut legacy_blk_targets = Vec::new();
    let mut legacy_blk_irqs = Vec::new();
    let mut blk_index = 0usize;
    for unit in root.units.iter_mut() {
        if !class_has_attach(Some(catalog), &unit.kind, AttachRole::BlockMmio) {
            continue;
        }
        let index = blk_index;
        blk_index += 1;
        let mut base = VIRTIO_MMIO_FIRST_BASE + index as u64 * VIRTIO_MMIO_SIZE;
        let mut irq = VIRTIO_MMIO_FIRST_IRQ + index as u32;
        let mut window_size = VIRTIO_MMIO_SIZE;
        if !unit.config.is_object() {
            unit.config = serde_json::json!({});
        }
        if let Some(object) = unit.config.as_object_mut() {
            if !object.contains_key("path") {
                if let Some(disk) = object.remove("disk") {
                    object.insert("path".to_string(), disk);
                }
            }
            if let Some(value) = object.remove("base").and_then(|v| v.as_u64()) {
                base = value;
            }
            if let Some(value) = object.remove("irq").and_then(|v| v.as_u64()) {
                irq = value as u32;
            }
            if let Some(value) = object.remove("size").and_then(|v| v.as_u64()) {
                if object.get("backend").and_then(|v| v.as_str()) == Some("memory") {
                    object.insert("size".to_string(), serde_json::json!(value));
                } else if value != 0 {
                    window_size = value;
                }
            }
        }
        let has_target = root.buses.iter().any(|bus| match bus {
            BusDesc::Mem { targets, .. } => targets.iter().any(|target| target.unit == unit.id),
            _ => false,
        });
        if !has_target {
            legacy_blk_targets.push((unit.id.clone(), base, window_size));
        }
        let has_irq = root.buses.iter().any(|bus| match bus {
            BusDesc::Irq { connections, .. } => connections
                .iter()
                .any(|connection| connection.from == unit.id),
            _ => false,
        });
        if !has_irq && plic_id.is_some() {
            legacy_blk_irqs.push((unit.id.clone(), irq));
        }
    }
    for (id, base, size) in legacy_blk_targets {
        add_target(root, &id, base, size);
    }
    if let Some(plic) = plic_id.clone() {
        let connections = ensure_irq_bus(root);
        for (id, irq) in legacy_blk_irqs {
            connections.push(IrqConnectionDesc {
                from: id,
                to: plic.clone(),
                port: Some("irq".to_string()),
                irq: Some(irq),
            });
        }
    }

    // Legacy --virtio-blk fallback: only materialize units when the manifest
    // does not already declare virtio-blk devices.
    let cli_disks = &overrides.virtio_blk;
    let has_virtio_blk = root
        .units
        .iter()
        .any(|unit| class_has_attach(Some(catalog), &unit.kind, AttachRole::BlockMmio));
    if !cli_disks.is_empty() && !has_virtio_blk {
        let block_mmio_kind = attach_kind(catalog, AttachRole::BlockMmio)?;
        let mut base = VIRTIO_MMIO_FIRST_BASE;
        let mut irq = VIRTIO_MMIO_FIRST_IRQ;
        let existing: Vec<(String, u32)> = root
            .units
            .iter()
            .filter(|unit| {
                class_has_attach(Some(catalog), &unit.kind, AttachRole::BlockMmio)
                    || class_has_attach(Some(catalog), &unit.kind, AttachRole::NetMmio)
            })
            .map(|unit| (unit.id.clone(), 0))
            .collect();
        for (unit_id, _) in &existing {
            if let Some(b) = root.buses.iter().find_map(|bus| match bus {
                BusDesc::Mem { targets, .. } => targets
                    .iter()
                    .find(|target| &target.unit == unit_id)
                    .map(|target| target.base + target.size.unwrap_or(0x1000)),
                _ => None,
            }) {
                base = base.max(b);
            }
        }
        if let Some(plic) = plic_id.clone() {
            let connections = ensure_irq_bus(root);
            for connection in connections.iter() {
                if let Some(line) = connection.irq {
                    irq = irq.max(line + 1);
                }
            }
            for (index, disk) in cli_disks.iter().enumerate() {
                let id = format!("virtio-blk{index}");
                let slot = free_virtio_mmio_base(root, base);
                root.units.push(rhetsim_manifest::ExpandedUnit {
                    id: id.clone(),
                    kind: block_mmio_kind.clone(),
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    config: serde_json::json!({
                        "backend": "file",
                        "path": disk,
                    }),
                    execution: None,
                    depends_on: Vec::new(),
                });
                add_target(root, &id, slot, VIRTIO_MMIO_SIZE);
                base = slot + VIRTIO_MMIO_SIZE;
                ensure_irq_bus(root).push(IrqConnectionDesc {
                    from: id,
                    to: plic.clone(),
                    port: Some("irq".to_string()),
                    irq: Some(irq + index as u32),
                });
            }
            let _ = base;
        }
    }

    // --virtio-net: materialize a virtio-mmio NIC unit when requested.
    let net_backend = overrides.net_backend.as_deref();
    if overrides.virtio_net {
        let spec = net_backend.unwrap_or("user");
        if NetBackendKind::parse(spec).is_none() {
            return Err(format!(
                "unknown --net-backend '{spec}' (expected null, loopback, user/slirp, \
                 socket-connect:HOST:PORT, socket-listen:HOST:PORT or tap[:NAME])"
            ));
        }
        if !root
            .units
            .iter()
            .any(|unit| class_has_attach(Some(catalog), &unit.kind, AttachRole::NetMmio))
        {
            let net_mmio_kind = attach_kind(catalog, AttachRole::NetMmio)?;
            let mut base = VIRTIO_MMIO_FIRST_BASE;
            let mut irq = VIRTIO_MMIO_FIRST_IRQ;
            for bus in &root.buses {
                if let BusDesc::Mem { targets, .. } = bus {
                    for target in targets {
                        if let Some(unit) = root.units.iter().find(|unit| {
                            unit.id == target.unit
                                && (class_has_attach(
                                    Some(catalog),
                                    &unit.kind,
                                    AttachRole::BlockMmio,
                                ) || class_has_attach(
                                    Some(catalog),
                                    &unit.kind,
                                    AttachRole::NetMmio,
                                ))
                        }) {
                            let _ = unit;
                            base = base.max(target.base + target.size.unwrap_or(VIRTIO_MMIO_SIZE));
                        }
                    }
                }
                if let BusDesc::Irq { connections, .. } = bus {
                    for connection in connections {
                        if let Some(line) = connection.irq {
                            irq = irq.max(line + 1);
                        }
                    }
                }
            }
            if let Some(plic) = plic_id.clone() {
                let id = "virtio-net0".to_string();
                let slot = free_virtio_mmio_base(root, base);
                root.units.push(rhetsim_manifest::ExpandedUnit {
                    id: id.clone(),
                    kind: net_mmio_kind.clone(),
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    config: serde_json::json!({ "backend": spec }),
                    execution: None,
                    depends_on: Vec::new(),
                });
                add_target(root, &id, slot, VIRTIO_MMIO_SIZE);
                ensure_irq_bus(root).push(IrqConnectionDesc {
                    from: id,
                    to: plic,
                    port: Some("irq".to_string()),
                    irq: Some(irq),
                });
            }
        }
    } else if net_backend.is_some() {
        return Err("--net-backend requires --virtio-net".to_string());
    }

    // PCI functions and hotplug slots share one PCI host bridge unit.
    let pci_blk_disks = &overrides.pci_virtio_blk;
    let pci_net = overrides.pci_virtio_net;
    let pci_net_backend = overrides.pci_net_backend.as_deref().or(net_backend);
    if !pci_net && overrides.pci_net_backend.is_some() {
        return Err("--pci-net-backend requires --pci-virtio-net".to_string());
    }
    let pci_net_spec = if pci_net {
        let spec = pci_net_backend.unwrap_or("user");
        if NetBackendKind::parse(spec).is_none() {
            return Err(format!(
                "unknown --pci-net-backend '{spec}' (expected null, loopback, user/slirp, \
                 socket-connect:HOST:PORT, socket-listen:HOST:PORT or tap[:NAME])"
            ));
        }
        Some(spec.to_string())
    } else {
        None
    };
    if !pci_blk_disks.is_empty() || pci_net_spec.is_some() || !expanded.slots.is_empty() {
        let host_id = root
            .units
            .iter()
            .find(|unit| class_has_attach(Some(catalog), &unit.kind, AttachRole::PciHost))
            .map(|unit| unit.id.clone());
        let host_id = match host_id {
            Some(id) => id,
            None => {
                let pci_host_kind = attach_kind(catalog, AttachRole::PciHost)?;
                let id = "pci0".to_string();
                root.units.push(rhetsim_manifest::ExpandedUnit {
                    id: id.clone(),
                    kind: pci_host_kind,
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    config: serde_json::json!({}),
                    execution: None,
                    depends_on: Vec::new(),
                });
                // One host target covers ECAM + MMIO windows (defaults:
                // 0x3000_0000..0x8000_0000).
                add_target(
                    root,
                    &id,
                    PCI_ECAM_BASE,
                    PCI_MMIO_BASE + PCI_MMIO_SIZE - PCI_ECAM_BASE,
                );
                id
            }
        };
        if let Some(plic) = plic_id.clone() {
            let block_pci_kind = if pci_blk_disks.is_empty() {
                None
            } else {
                Some(attach_kind(catalog, AttachRole::BlockPci)?)
            };
            let net_pci_kind = if pci_net_spec.is_some() {
                Some(attach_kind(catalog, AttachRole::NetPci)?)
            } else {
                None
            };
            let mut port_index = 0usize;
            for (index, disk) in pci_blk_disks.iter().enumerate() {
                let id = format!("pci-virtio-blk{index}");
                root.units.push(rhetsim_manifest::ExpandedUnit {
                    id: id.clone(),
                    kind: block_pci_kind.clone().expect("checked above"),
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    config: serde_json::json!({
                        "host": host_id,
                        "backend": "file",
                        "path": disk,
                    }),
                    execution: None,
                    depends_on: Vec::new(),
                });
                ensure_irq_bus(root).push(IrqConnectionDesc {
                    from: id,
                    to: plic.clone(),
                    port: Some("irq".to_string()),
                    irq: Some(PCI_INTX_IRQ_BASE + port_index as u32 * PCI_INTX_LINES_PER_PORT),
                });
                port_index += 1;
            }
            if let Some(spec) = pci_net_spec {
                let id = "pci-virtio-net0".to_string();
                root.units.push(rhetsim_manifest::ExpandedUnit {
                    id: id.clone(),
                    kind: net_pci_kind.clone().expect("checked above"),
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    config: serde_json::json!({
                        "host": host_id,
                        "backend": spec,
                    }),
                    execution: None,
                    depends_on: Vec::new(),
                });
                ensure_irq_bus(root).push(IrqConnectionDesc {
                    from: id,
                    to: plic,
                    port: Some("irq".to_string()),
                    irq: Some(PCI_INTX_IRQ_BASE + port_index as u32 * PCI_INTX_LINES_PER_PORT),
                });
            }
        }
    }

    apply_boot_asset_overrides(expanded, overrides)?;
    Ok(())
}

fn apply_boot_asset_overrides(
    expanded: &mut rhetsim_manifest::ExpandedManifest,
    overrides: &BootOverrides,
) -> Result<(), String> {
    let root_idx = expanded
        .domains
        .iter()
        .position(|domain| domain.parent.is_none());
    let root_has_boot = root_idx
        .map(|index| expanded.domains[index].boot.is_some())
        .unwrap_or(false);
    if !overrides.has_boot_assets() {
        return Ok(());
    }
    if !root_has_boot && expanded.boot.is_empty() {
        expanded.boot = rhetsim_manifest::manifest::BootDesc::default();
    }
    match root_idx {
        Some(index) if root_has_boot => {
            let boot = expanded.domains[index]
                .boot
                .as_mut()
                .expect("checked above");
            apply_overrides_to_boot(boot, overrides)
        }
        _ => apply_overrides_to_boot(&mut expanded.boot, overrides),
    }
}

fn apply_overrides_to_boot(
    boot: &mut rhetsim_manifest::manifest::BootDesc,
    overrides: &BootOverrides,
) -> Result<(), String> {
    if let Some(value) = &overrides.firmware {
        boot.firmware = Some(value.clone());
    }
    if let Some(value) = &overrides.kernel {
        boot.kernel = Some(value.clone());
    }
    if let Some(value) = &overrides.initrd {
        if value.is_empty() {
            boot.initrd = None;
            boot.initrd_addr = None;
        } else {
            boot.initrd = Some(value.clone());
        }
    }
    if let Some(value) = &overrides.dtb {
        boot.dtb = Some(value.clone());
    }
    if let Some(append) = &overrides.append {
        boot.append = Some(append.clone());
    }
    if let Some(addr) = overrides.kernel_addr {
        boot.kernel_addr = Some(addr);
    }
    if let Some(addr) = overrides.dtb_addr {
        boot.dtb_addr = Some(addr);
    }
    if let Some(addr) = overrides.initrd_addr {
        boot.initrd_addr = Some(addr);
    }
    Ok(())
}
