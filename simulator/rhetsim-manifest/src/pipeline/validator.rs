//! Validator — static manifest validation.
//!
//! Flat manifests are checked for duplicate ids, dangling bus/IRQ references
//! and overlapping memory maps. Layered manifests additionally check that
//! every CPU unit resolves to an implemented CPU profile and that the board
//! DTB (or DTS) describes each hart consistently: the SoC `isa` is a common
//! baseline and every hart's `riscv,isa` must be a subset of its profile's
//! `dts_isa`.

use crate::dtb;
use crate::expanded::{
    BoundaryDesc, BoundarySync, DomainPlan, ExpandedManifest, ExpandedUnit,
    EXPANDED_SCHEMA_VERSION, MIN_BOUNDARY_WINDOW_SIZE,
};
use crate::expander::Expander;
use crate::layers::ResolvedLayers;
use crate::manifest::{BootDesc, BusDesc, Manifest, UnitDesc};
use rhetsim_core::error::OmniResult;
use rhetsim_core::slot::{SlotPowerState, SlotSpec};
use rhetsim_core::unit::{BootStep, UnitCaps};
use rhetsim_cpu_profile::{lookup as lookup_cpu_profile, CpuArch, CpuProfileDesc};
use rhetsim_kit::behavior::{memory_behavior_of, memory_size_from_config};
use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_kit::class::ComponentFactory;
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::{
    BoundaryCapabilities, BoundaryKind, BoundarySideId, DomainPowerState, ExecutionBinding,
    PowerAction,
};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

mod boot;
mod boundaries;
mod units;

#[derive(Debug, Default, Clone)]
pub struct ValidationReport {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl ValidationReport {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Address ranges keyed by `(domain path, bus id)`; the label names the
/// target or boundary side.
type AddressRanges = HashMap<(String, String), Vec<(u64, u64, String)>>;

/// Fields that used to live in an x86 CPU unit config and now belong to the
/// owning domain's `[boot]` description.
const LEGACY_X86_BOOT_KEYS: &[&str] = &[
    "payload",
    "kernel",
    "firmware",
    "ovmf",
    "ovmf_fd",
    "initrd",
    "cmdline",
    "append",
    "mode",
    "load_addr",
    "entry",
    "stack",
    "acpi",
    "console",
    "memory_size",
    "vcpus",
    "cpu_count",
    "smp",
    "max_exits",
];

/// Device attachment fields that used to live in an x86 CPU unit config and
/// now must be declared as separate component units.
const LEGACY_X86_DEVICE_KEYS: &[&str] = &[
    "virtio_blk",
    "disk",
    "virtio_console",
    "virtio_rng",
    "virtio_net",
    "net",
    "net_backend",
    "virtio_iommu",
    "riscv_soc",
    "riscv_soc_inner_os",
    "riscv_soc_inner_uart_log",
    "riscv_soc_inner_uart_input",
    "riscv_soc_firmware",
    "riscv_soc_virtio_blk",
    "riscv_soc_virtio_inner",
    "riscv_soc_iommu",
    "riscv_soc_vdpa",
    "riscv_soc_vf_net",
    "riscv_soc_flr_boundary",
];

fn check_x86_unit_config(
    unit_id: &str,
    kind: &str,
    config: &serde_json::Value,
    report: &mut ValidationReport,
) {
    if CpuArch::from_unit_kind(kind) != Some(CpuArch::X86) {
        return;
    }
    let Some(object) = config.as_object() else {
        return;
    };
    for key in LEGACY_X86_BOOT_KEYS {
        if object.contains_key(*key) {
            report.errors.push(format!(
                "unit '{unit_id}' (kind '{kind}'): config.{key} is not allowed; declare x86 boot assets, memory and boot options in the domain [boot] description (config only carries harts/cpu)"
            ));
        }
    }
    for key in LEGACY_X86_DEVICE_KEYS {
        if object.contains_key(*key) {
            if key.starts_with("riscv_soc") {
                report.errors.push(format!(
                    "unit '{unit_id}' (kind '{kind}'): config.{key} is not allowed; declare the RISC-V endpoint as a separate rhetsim-accel-dpu unit"
                ));
            } else {
                report.errors.push(format!(
                    "unit '{unit_id}' (kind '{kind}'): config.{key} is not allowed; declare x86 peripherals as separate virtio-pci component units (rhetsim-io-virtio-*-pci) with explicit IRQ routes"
                ));
            }
        }
    }
}

pub struct Validator;

impl Default for Validator {
    fn default() -> Self {
        Self::new()
    }
}

impl Validator {
    pub fn new() -> Self {
        Self
    }

    pub fn validate(&self, manifest: &Manifest) -> OmniResult<ValidationReport> {
        self.validate_impl(manifest, None)
    }

    /// Structural validation with catalog-derived behavior metadata (memory
    /// sizes, overlap checks) available; the catalog is authoritative.
    pub fn validate_with_catalog(
        &self,
        manifest: &Manifest,
        catalog: &ComponentCatalog,
    ) -> OmniResult<ValidationReport> {
        self.validate_impl(manifest, Some(catalog))
    }

    fn validate_impl(
        &self,
        manifest: &Manifest,
        catalog: Option<&ComponentCatalog>,
    ) -> OmniResult<ValidationReport> {
        let mut report = ValidationReport::default();

        if manifest.name.is_empty() {
            report.errors.push("manifest.name is empty".into());
        }
        if manifest.units.is_empty() {
            report.warnings.push("manifest.units is empty".into());
        }

        self.check_duplicates(manifest, &mut report)?;
        let ids = unit_ids(manifest);
        let templates: HashSet<&str> = manifest
            .templates
            .iter()
            .map(|unit| unit.id.as_str())
            .collect();
        self.check_references(manifest, &ids, &templates, &mut report);
        self.check_addresses(manifest, &mut report, catalog);
        for unit in manifest.units.iter().chain(manifest.templates.iter()) {
            check_x86_unit_config(&unit.id, &unit.kind, &unit.config, &mut report);
        }
        let template_ids: Vec<String> = manifest
            .templates
            .iter()
            .map(|template| template.id.clone())
            .collect();
        self.check_slots(&manifest.slots, &template_ids, &mut report);

        Ok(report)
    }

    /// Validate a layered composition: the structural checks plus SoC profile
    /// and DTB ISA consistency.
    pub fn validate_layered(&self, resolved: &ResolvedLayers) -> OmniResult<ValidationReport> {
        let mut report = self.validate(&resolved.manifest)?;
        self.check_layer_consistency(resolved, &mut report);
        Ok(report)
    }

    /// Validate an expanded v2 manifest: domain tree, per-domain namespaces,
    /// local references and cross-domain isolation.
    pub fn validate_expanded(&self, manifest: &ExpandedManifest) -> OmniResult<ValidationReport> {
        self.validate_expanded_impl(manifest, None)
    }

    /// Expanded validation with catalog-derived behavior metadata available
    /// for capacity resolution (memory classes declare their `size` key
    /// contract via class metadata).
    fn validate_expanded_impl(
        &self,
        manifest: &ExpandedManifest,
        catalog: Option<&ComponentCatalog>,
    ) -> OmniResult<ValidationReport> {
        let mut report = ValidationReport::default();
        if manifest.schema_version != EXPANDED_SCHEMA_VERSION {
            report.errors.push(format!(
                "expanded manifest schema_version must be {EXPANDED_SCHEMA_VERSION}, found {}",
                manifest.schema_version
            ));
        }
        if manifest.name.is_empty() {
            report.errors.push("expanded manifest name is empty".into());
        }

        let plans = match manifest.domain_plan() {
            Ok(plans) => plans,
            Err(error) => {
                report.errors.push(error.to_string());
                return Ok(report);
            }
        };

        if let Err(error) = manifest.check_boot_selection() {
            report.errors.push(error.to_string());
        }
        self.check_boot_desc(&manifest.boot, "boot", &mut report, false);
        for plan in &plans {
            if let Some(boot) = &plan.domain.boot {
                self.check_boot_desc(
                    boot,
                    &format!("domain '{}' boot", plan.path.as_str()),
                    &mut report,
                    true,
                );
            }
        }

        for plan in &plans {
            self.check_domain_clock(plan, &mut report);
            Self::check_shared_devices(plan, &plans, &mut report);
        }

        let domain_ids: Vec<(DomainPath, HashSet<String>)> = plans
            .iter()
            .map(|plan| {
                (
                    plan.path.clone(),
                    plan.domain
                        .units
                        .iter()
                        .map(|unit| unit.id.clone())
                        .collect(),
                )
            })
            .collect();

        for plan in &plans {
            let path = &plan.path;
            let mut local_units = HashSet::new();
            for unit in &plan.domain.units {
                if !local_units.insert(unit.id.clone()) {
                    report.errors.push(format!(
                        "domain '{}' has duplicate unit id '{}'",
                        path.as_str(),
                        unit.id
                    ));
                }
            }
            let mut local_buses = HashSet::new();
            for bus in &plan.domain.buses {
                if !local_buses.insert(bus.id().to_string()) {
                    report.errors.push(format!(
                        "domain '{}' has duplicate bus id '{}'",
                        path.as_str(),
                        bus.id()
                    ));
                }
            }

            for unit in &plan.domain.units {
                check_x86_unit_config(&unit.id, &unit.kind, &unit.config, &mut report);
                for dependency in &unit.depends_on {
                    if local_units.contains(dependency) {
                        continue;
                    }
                    let other = cross_domain_match(dependency, path, &domain_ids);
                    match other {
                        Some(other) => report.errors.push(format!(
                            "domain '{}': unit '{}' depends on '{dependency}' (matches a unit in domain '{}'); cross-domain references must go through a Boundary (not supported yet)",
                            path.as_str(),
                            unit.id,
                            other.as_str()
                        )),
                        None => report.errors.push(format!(
                            "domain '{}': unit '{}' depends on unknown unit '{dependency}'",
                            path.as_str(),
                            unit.id
                        )),
                    }
                }
            }

            for bus in &plan.domain.buses {
                let bus_id = bus.id().to_string();
                visit_bus_refs(bus, |field, reference, signal| {
                    let exists = if signal {
                        reference_exists(reference, &local_units)
                    } else {
                        local_units.contains(reference)
                    };
                    if exists {
                        return;
                    }
                    let other = cross_domain_match(reference, path, &domain_ids);
                    match other {
                        Some(other)
                            if shared_device_initiator_reference(
                                &plans,
                                plan,
                                other,
                                field,
                            ) => {}
                        Some(other) => report.errors.push(format!(
                            "domain '{}': bus '{bus_id}' references '{reference}' in {field} (matches a unit in domain '{}'); cross-domain references must go through a Boundary (not supported yet)",
                            path.as_str(),
                            other.as_str()
                        )),
                        None => report.errors.push(format!(
                            "domain '{}': bus '{bus_id}' references unknown unit '{reference}' in {field}",
                            path.as_str()
                        )),
                    }
                });
            }

            self.check_expanded_addresses(
                plan.domain.units.as_slice(),
                path,
                &plan.domain.buses,
                &mut report,
                catalog,
            );
        }

        self.check_boundaries(manifest, &plans, &mut report, catalog);
        Self::check_iommu_bindings(manifest, &plans, &mut report);
        self.check_power_grants(manifest, &plans, &mut report);
        self.check_boot_sequence(manifest, &plans, &mut report);
        let template_ids: Vec<String> = manifest
            .slot_templates
            .iter()
            .map(|template| template.id.clone())
            .collect();
        self.check_slots(&manifest.slots, &template_ids, &mut report);
        for slot in &manifest.slots {
            let Some(domain) = slot.domain.as_deref() else {
                continue;
            };
            let plan = plans
                .iter()
                .find(|plan| plan.path.as_str() == domain || plan.domain.id.as_str() == domain);
            let Some(plan) = plan else {
                report.errors.push(format!(
                    "slot '{}' references unknown domain '{domain}'",
                    slot.id
                ));
                continue;
            };
            let mem_buses = plan
                .domain
                .buses
                .iter()
                .filter(|bus| matches!(bus, BusDesc::Mem { .. }))
                .count();
            if mem_buses != 1 {
                report.errors.push(format!(
                    "slot '{}' domain '{}' must declare exactly one memory bus (found {mem_buses})",
                    slot.id, domain
                ));
            }
        }

        Ok(report)
    }

    /// Catalog-dependent expanded checks: execution binding, Passive domains
    /// and singleton policy. Unknown kinds remain warnings at realize time.
    pub fn validate_expanded_with_catalog(
        &self,
        manifest: &ExpandedManifest,
        catalog: &ComponentCatalog,
    ) -> OmniResult<ValidationReport> {
        let mut report = self.validate_expanded_impl(manifest, Some(catalog))?;
        if !report.is_ok() {
            return Ok(report);
        }
        for template in &manifest.slot_templates {
            let Some(class) = catalog.get(&template.kind) else {
                report.errors.push(format!(
                    "slot template '{}' references unknown component kind '{}'",
                    template.id, template.kind
                ));
                continue;
            };
            if class.caps.contains(UnitCaps::EXECUTABLE) {
                report.errors.push(format!(
                    "slot template '{}' kind '{}' must not be executable",
                    template.id, template.kind
                ));
            }
            if !matches!(
                class.factory_for(class.default_fidelity()),
                ComponentFactory::Unit(_)
            ) {
                report.errors.push(format!(
                    "slot template '{}' kind '{}' is not a unit component",
                    template.id, template.kind
                ));
            }
            if let Err(message) = class.validate_config_value(&template.config) {
                report.errors.push(format!(
                    "slot template '{}' (kind '{}'): invalid config: {message}",
                    template.id, template.kind
                ));
            }
        }

        let plans = match manifest.domain_plan() {
            Ok(plans) => plans,
            Err(error) => {
                report.errors.push(error.to_string());
                return Ok(report);
            }
        };

        for plan in &plans {
            let has_x86 = plan
                .domain
                .units
                .iter()
                .any(|unit| CpuArch::from_unit_kind(&unit.kind) == Some(CpuArch::X86));
            if !has_x86 {
                continue;
            }
            let boot = if plan.path.is_root() {
                manifest.root_boot()
            } else {
                plan.domain.boot.as_ref()
            };
            let label = plan.path.as_str();
            let Some(boot) = boot else {
                report.errors.push(format!(
                    "domain '{label}': x86 CPU requires a domain [boot] description"
                ));
                continue;
            };
            if boot.firmware.as_deref().is_none_or(str::is_empty)
                && boot.kernel.as_deref().is_none_or(str::is_empty)
            {
                report.errors.push(format!(
                    "domain '{label}': x86 CPU requires boot.firmware or boot.kernel"
                ));
            }
            if boot.memory.is_none() {
                report.errors.push(format!(
                    "domain '{label}': x86 CPU requires boot.memory = {{ size = ... }}"
                ));
            }
        }

        for plan in &plans {
            let path = &plan.path;
            let mut singletons: HashMap<&str, &str> = HashMap::new();
            for unit in &plan.domain.units {
                let Some(class) = catalog.get(&unit.kind) else {
                    continue;
                };
                let resolved = ExecutionBinding::resolve(
                    plan.execution,
                    unit.execution,
                    class.default_execution,
                );
                let qualified = path.qualify(&unit.id);
                if let Err(message) = class.validate_config_value(&unit.config) {
                    report.errors.push(format!(
                        "unit '{}' (kind '{}'): invalid config: {message}",
                        qualified, unit.kind
                    ));
                }
                if plan.execution == ExecutionBinding::Passive
                    && class.caps.contains(UnitCaps::EXECUTABLE)
                {
                    report.errors.push(format!(
                        "domain '{}' is Passive but contains executable unit '{}'",
                        path.as_str(),
                        qualified
                    ));
                } else if resolved == ExecutionBinding::Passive
                    && class.caps.contains(UnitCaps::EXECUTABLE)
                {
                    report.errors.push(format!(
                        "unit '{}' is executable but its execution binding is Passive",
                        qualified
                    ));
                }
                if class.singleton {
                    if let Some(previous) = singletons.insert(class.kind.as_str(), unit.id.as_str())
                    {
                        report.errors.push(format!(
                            "singleton component '{}' is instantiated more than once in domain '{}' ('{}' and '{}')",
                            class.kind,
                            path.as_str(),
                            previous,
                            unit.id
                        ));
                    }
                }
            }
        }

        for boundary in &manifest.boundaries {
            for (index, side) in boundary.sides.iter().enumerate() {
                let Some(sink_id) = side.irq_sink.as_deref() else {
                    continue;
                };
                let side_name = if index == 0 { "a" } else { "b" };
                let Some(plan) = plans.iter().find(|plan| plan.domain.id == side.domain) else {
                    continue;
                };
                let Some(unit) = plan.domain.units.iter().find(|unit| unit.id == sink_id) else {
                    continue;
                };
                let Some(class) = catalog.get(&unit.kind) else {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: irq_sink '{}' has unknown kind '{}'",
                        boundary.id, sink_id, unit.kind
                    ));
                    continue;
                };
                if !class.caps.contains(UnitCaps::IRQ_SINK) {
                    report.errors.push(format!(
                        "boundary '{}' side {side_name}: irq_sink '{}' (kind '{}') does not declare IRQ_SINK",
                        boundary.id, sink_id, unit.kind
                    ));
                }
            }
        }

        Ok(report)
    }
}

fn check_sub_unit_ids(
    unit: &UnitDesc,
    prefix: &str,
    seen: &mut HashSet<String>,
    report: &mut ValidationReport,
) {
    let path = format!("{prefix}.{}", unit.id);
    if !seen.insert(path.clone()) {
        report
            .errors
            .push(format!("duplicate sub-unit id '{path}'"));
    }
    for child in &unit.sub_units {
        check_sub_unit_ids(child, &path, seen, report);
    }
}

fn check_unit_references(
    unit: &UnitDesc,
    ids: &HashSet<String>,
    templates: &HashSet<&str>,
    report: &mut ValidationReport,
) {
    for dependency in &unit.depends_on {
        if !ids.contains(dependency) {
            report.errors.push(format!(
                "unit '{}' depends on unknown unit '{dependency}'",
                unit.id
            ));
        }
    }
    if let Some(template) = &unit.template {
        if !templates.contains(template.as_str()) {
            report.errors.push(format!(
                "unit '{}' references unknown template '{template}'",
                unit.id
            ));
        }
    }
    for child in &unit.sub_units {
        check_unit_references(child, ids, templates, report);
    }
}

/// Visit every unit reference in a bus descriptor.
///
/// `signal` is true for fields that name a unit port/signal (IRQ, reset,
/// power), where dotted suffixes such as `uart.tx` are allowed.
fn visit_bus_refs(bus: &BusDesc, mut visit: impl FnMut(&str, &str, bool)) {
    match bus {
        BusDesc::Mem {
            initiators,
            targets,
            ..
        } => {
            for initiator in initiators {
                visit("initiator", initiator, false);
            }
            for target in targets {
                visit("target unit", &target.unit, false);
                for visible in target.visible_to.as_deref().unwrap_or_default() {
                    visit("visible-to unit", visible, false);
                }
            }
        }
        BusDesc::Irq { connections, .. } => {
            for connection in connections {
                visit("from", &connection.from, true);
                visit("to", &connection.to, true);
            }
        }
        BusDesc::Data {
            producers,
            consumers,
            ..
        } => {
            for producer in producers {
                visit("producer", producer, false);
            }
            for consumer in consumers {
                visit("consumer", consumer, false);
            }
        }
        BusDesc::Sync { participants, .. } => {
            for participant in participants {
                visit("participant", participant, false);
            }
        }
        BusDesc::Reset { connections, .. } => {
            for connection in connections {
                visit("from", &connection.from, true);
                visit("to", &connection.to, true);
            }
        }
        BusDesc::Power { connections, .. } => {
            for connection in connections {
                visit("controller", &connection.controller, true);
                visit("target", &connection.target, true);
            }
        }
        BusDesc::Interconnect { nodes, .. } => {
            for node in nodes {
                visit("node", node, false);
            }
        }
    }
}

fn resolve_shared_provider_path(
    plan: &DomainPlan<'_>,
    plans: &[DomainPlan<'_>],
    target: &str,
) -> Option<DomainPath> {
    let mut current = plan.parent.clone();
    while let Some(parent) = current {
        let candidate = plans.iter().find(|candidate| candidate.path == parent)?;
        if candidate.domain.id == target || candidate.path.as_str() == target {
            return Some(candidate.path.clone());
        }
        current = candidate.parent.clone();
    }
    None
}

fn shared_device_initiator_reference(
    plans: &[DomainPlan<'_>],
    provider: &DomainPlan<'_>,
    reference_domain: &DomainPath,
    field: &str,
) -> bool {
    if field != "initiator" && field != "visible-to unit" {
        return false;
    }
    let Some(reference_plan) = plans.iter().find(|plan| &plan.path == reference_domain) else {
        return false;
    };
    let Some(shared) = &reference_plan.domain.shared_devices else {
        return false;
    };
    resolve_shared_provider_path(reference_plan, plans, &shared.domain).as_ref()
        == Some(&provider.path)
}

fn cross_domain_match<'a>(
    reference: &str,
    local: &DomainPath,
    domains: &'a [(DomainPath, HashSet<String>)],
) -> Option<&'a DomainPath> {
    domains
        .iter()
        .find(|(path, ids)| path != local && reference_exists(reference, ids))
        .map(|(path, _)| path)
}

/// Capacity in bytes for a unit whose class declares memory behavior.
///
/// Resolution order: class metadata from the catalog (authoritative), then the
/// built-in reference-component defaults (catalog-less validation paths).
fn memory_unit_size(
    kind: &str,
    config: &serde_json::Value,
    catalog: Option<&ComponentCatalog>,
) -> Option<u64> {
    if !memory_behavior_of(catalog, kind) {
        return None;
    }
    memory_size_from_config(config)
}

fn expanded_unit_size(unit: &ExpandedUnit, catalog: Option<&ComponentCatalog>) -> Option<u64> {
    memory_unit_size(&unit.kind, &unit.config, catalog)
}

fn check_signal_ref(
    bus: &str,
    field: &str,
    reference: &str,
    ids: &HashSet<String>,
    report: &mut ValidationReport,
) {
    if !reference_exists(reference, ids) {
        report.errors.push(format!(
            "bus '{bus}' references unknown unit '{reference}' in {field}"
        ));
    }
}

/// Accept plain unit ids, dotted paths and signal suffixes such as
/// `soc.uart.tx` or `host.pcie-rc.perst#`.
fn reference_exists(reference: &str, ids: &HashSet<String>) -> bool {
    if ids.contains(reference) {
        return true;
    }
    let trimmed = reference.trim_end_matches('#');
    if ids.contains(trimmed) {
        return true;
    }

    let mut prefix = String::new();
    for part in reference.split(['.', '#']) {
        if !prefix.is_empty() {
            prefix.push('.');
        }
        prefix.push_str(part);
        if ids.contains(&prefix) {
            return true;
        }
    }

    reference
        .split(['.', '#'])
        .next_back()
        .map(|leaf| ids.contains(leaf))
        .unwrap_or(false)
}

fn unit_ids(manifest: &Manifest) -> HashSet<String> {
    let mut ids = HashSet::new();
    collect_unit_ids(&manifest.units, "", &mut ids);
    if let Ok(expanded) = Expander::new().expand_v1(manifest) {
        for unit in &expanded.units {
            ids.insert(unit.id.clone());
        }
    }
    ids
}

fn collect_unit_ids(units: &[UnitDesc], prefix: &str, ids: &mut HashSet<String>) {
    for unit in units {
        let path = if prefix.is_empty() {
            unit.id.clone()
        } else {
            format!("{prefix}.{}", unit.id)
        };
        ids.insert(path.clone());
        ids.insert(unit.id.clone());
        collect_unit_ids(&unit.sub_units, &path, ids);
    }
}

fn unit_size(unit: &UnitDesc, catalog: Option<&ComponentCatalog>) -> Option<u64> {
    memory_unit_size(&unit.kind, &unit.config, catalog)
}

/// The profile a CPU unit resolves to: explicit architecture selector,
/// the legacy per-unit `isa`, then the layer default.
fn effective_profile<'a>(
    arch: CpuArch,
    unit: &'a UnitDesc,
    layer_default: Option<&'a str>,
) -> Option<&'a str> {
    let key = arch.profile_key()?;
    unit.config
        .get(key)
        .and_then(|value| value.as_str())
        .or_else(|| unit.config.get("isa").and_then(|value| value.as_str()))
        .or(layer_default)
}

/// Read the board CPU nodes with their hart ids, from the DTB or the DTS.
fn board_cpu_entries(resolved: &ResolvedLayers) -> Result<Option<Vec<dtb::CpuIsaEntry>>, String> {
    if let Some(dtb) = &resolved.machine.boot.dtb {
        let path = resolved.base_dir.join(dtb);
        let data =
            std::fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
        return dtb::read_cpu_isa_entries(&data)
            .map(Some)
            .map_err(|error| format!("{}: {error}", path.display()));
    }
    if let Some(dts) = &resolved.board.dts {
        let path = resolved.board_dir.join(dts);
        let values = read_dts_isa(&path)?;
        return Ok(Some(
            values
                .into_iter()
                .map(|isa| dtb::CpuIsaEntry {
                    reg: None,
                    isa: Some(isa),
                })
                .collect(),
        ));
    }
    Ok(None)
}

/// Map DTB CPU nodes to manifest CPU units. Hart ids (`reg`) are preferred;
/// trees without them fall back to positional matching with a warning.
fn map_cpu_entries<'a>(
    entries: &'a [dtb::CpuIsaEntry],
    unit_count: usize,
    report: &mut ValidationReport,
) -> Vec<Option<&'a dtb::CpuIsaEntry>> {
    let mut mapped: Vec<Option<&dtb::CpuIsaEntry>> = vec![None; unit_count];
    if entries.iter().all(|entry| entry.reg.is_some()) {
        let mut seen = HashSet::new();
        for entry in entries {
            let reg = entry.reg.expect("all entries carry a reg");
            if !seen.insert(reg) {
                report
                    .errors
                    .push(format!("board DTB lists hart {reg} more than once"));
                continue;
            }
            match usize::try_from(reg) {
                Ok(index) if index < unit_count => mapped[index] = Some(entry),
                _ => report.warnings.push(format!(
                    "board DTB hart {reg} has no manifest CPU unit; ISA not checked"
                )),
            }
        }
        for (index, slot) in mapped.iter().enumerate() {
            if slot.is_none() {
                report.warnings.push(format!(
                    "manifest CPU unit {index} has no board DTB node; ISA not checked"
                ));
            }
        }
    } else {
        report
            .warnings
            .push("board DTB CPU nodes lack reg cells; matching them to units by position".into());
        for (index, entry) in entries.iter().enumerate() {
            if index < unit_count {
                mapped[index] = Some(entry);
            } else {
                report.warnings.push(format!(
                    "board DTB CPU node {index} has no manifest CPU unit; ISA not checked"
                ));
            }
        }
        for index in entries.len()..unit_count {
            report.warnings.push(format!(
                "manifest CPU unit {index} has no board DTB node; ISA not checked"
            ));
        }
    }
    mapped
}

fn hart_label(entry: &dtb::CpuIsaEntry, index: usize) -> String {
    entry
        .reg
        .map(|reg| reg.to_string())
        .unwrap_or_else(|| index.to_string())
}

fn read_dts_isa(path: &Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    let mut values = Vec::new();
    for line in text.lines() {
        let Some(index) = line.find("riscv,isa") else {
            continue;
        };
        let rest = line[index + "riscv,isa".len()..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('"') else {
            continue;
        };
        if let Some(end) = rest.find('"') {
            values.push(rest[..end].to_string());
        }
    }
    if values.is_empty() {
        Err(format!("{}: no riscv,isa property", path.display()))
    } else {
        Ok(values)
    }
}

fn normalize_isa(isa: &str) -> BTreeSet<String> {
    let mut extensions = BTreeSet::new();
    for (index, token) in isa
        .trim()
        .to_ascii_lowercase()
        .split('_')
        .filter(|token| !token.is_empty())
        .enumerate()
    {
        if index == 0 {
            let token = token
                .strip_prefix("rv32")
                .or_else(|| token.strip_prefix("rv64"))
                .unwrap_or(token);
            for (position, letter) in token.char_indices() {
                match letter {
                    'g' => {
                        for extension in ["i", "m", "a", "f", "d", "zicsr", "zifencei"] {
                            extensions.insert(extension.to_string());
                        }
                    }
                    'b' => {
                        for extension in ["zba", "zbb", "zbs"] {
                            extensions.insert(extension.to_string());
                        }
                    }
                    'x' | 'z' => {
                        // Multi-letter extensions may follow the single-letter
                        // tail without an underscore (`rv64imafdcvxthead`).
                        extensions.insert(strip_version(&token[position..]).to_string());
                        break;
                    }
                    other => {
                        extensions.insert(other.to_string());
                    }
                }
            }
        } else {
            extensions.insert(strip_version(token).to_string());
        }
    }
    extensions
}

/// Drop a trailing `NpM` version suffix (`zicsr2p0` -> `zicsr`).
fn strip_version(token: &str) -> &str {
    match token.find(|c: char| c.is_ascii_digit()) {
        Some(position) if token[position..].contains('p') => &token[..position],
        _ => token,
    }
}

fn join(values: &BTreeSet<String>) -> String {
    values.iter().cloned().collect::<Vec<_>>().join(",")
}

fn check_declared_windows(
    boundary_id: &str,
    label: &str,
    windows: &[(BoundarySideId, u64, u64, u64)],
    report: &mut ValidationReport,
) {
    let mut ranges: HashMap<usize, Vec<(u64, u64)>> = HashMap::new();
    for &(side, base, size, target_base) in windows {
        if size == 0 {
            report
                .errors
                .push(format!("boundary '{boundary_id}': {label} has zero size"));
            continue;
        }
        let Some(end) = base.checked_add(size) else {
            report
                .errors
                .push(format!("boundary '{boundary_id}': {label} overflows u64"));
            continue;
        };
        if target_base.checked_add(size).is_none() {
            report.errors.push(format!(
                "boundary '{boundary_id}': {label} target overflows u64"
            ));
        }
        let side_ranges = ranges.entry(side.index()).or_default();
        for (other_base, other_end) in side_ranges.iter() {
            if base < *other_end && *other_base < end {
                report.errors.push(format!(
                    "boundary '{boundary_id}': {label} overlaps another window on side {}",
                    side.name()
                ));
            }
        }
        side_ranges.push((base, end));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::from_toml;

    fn validate(toml: &str) -> ValidationReport {
        Validator::new()
            .validate(&from_toml(toml).expect("parse manifest"))
            .expect("validate")
    }

    fn catalog_with_dram() -> ComponentCatalog {
        use rhetsim_kit::behavior::{ComponentBehavior, MemoryBehavior};
        use rhetsim_kit::class::{ComponentCategory, ComponentClass};
        let mut catalog = ComponentCatalog::default();
        let dram = ComponentClass::builder("rhetsim-mem-dram", ComponentCategory::Memory)
            .behavior(ComponentBehavior::new().with_memory(MemoryBehavior {}))
            .memory_factory(|_| {
                Err(rhetsim_core::error::OmniError::InvalidConfig(
                    "probe".into(),
                ))
            })
            .build()
            .expect("dram class");
        catalog.insert(dram).expect("insert dram");
        catalog
    }

    fn validate_with_catalog(toml: &str) -> ValidationReport {
        let catalog = catalog_with_dram();
        Validator::new()
            .validate_with_catalog(&from_toml(toml).expect("parse manifest"), &catalog)
            .expect("validate")
    }

    #[test]
    fn rejects_duplicate_units_and_buses() {
        let report = validate(
            r#"
            name = "dupes"
            [[units]]
            id = "cpu0"
            kind = "mock-cpu"
            [[units]]
            id = "cpu0"
            kind = "mock-cpu"
            [[buses]]
            kind = "data"
            id = "data0"
            producers = []
            consumers = []
            [[buses]]
            kind = "data"
            id = "data0"
            producers = []
            consumers = []
            "#,
        );
        assert!(report
            .errors
            .iter()
            .any(|e| e.contains("duplicate unit id")));
        assert!(report.errors.iter().any(|e| e.contains("duplicate bus id")));
    }

    #[test]
    fn rejects_dangling_bus_references() {
        let report = validate(
            r#"
            name = "dangling"
            [[units]]
            id = "cpu0"
            kind = "mock-cpu"
            [[buses]]
            kind = "mem"
            id = "sys-bus"
            initiators = ["cpu0", "cpu9"]
            [[buses.targets]]
            unit = "dram9"
            base = 0x80000000
            "#,
        );
        assert!(report
            .errors
            .iter()
            .any(|e| e.contains("unknown initiator 'cpu9'")));
        assert!(report
            .errors
            .iter()
            .any(|e| e.contains("unknown target unit 'dram9'")));
    }

    #[test]
    fn accepts_signal_suffix_references() {
        let report = validate(
            r#"
            name = "signals"
            [[units]]
            id = "soc"
            kind = "mock-cpu"
            [[units]]
            id = "gpgpu0"
            kind = "rhetsim-accel-gpgpu"
            [[buses]]
            kind = "reset"
            id = "reset0"
            [[buses.connections]]
            from = "soc.reset_ctrl.perst#"
            to = "gpgpu0.reset_in"
            "#,
        );
        assert!(report.is_ok(), "{:?}", report.errors);
    }

    #[test]
    fn rejects_overlapping_memory_targets() {
        let report = validate_with_catalog(
            r#"
            name = "overlap"
            [[units]]
            id = "cpu0"
            kind = "mock-cpu"
            [[units]]
            id = "dram0"
            kind = "rhetsim-mem-dram"
            [units.config]
            size_mb = 64
            [[units]]
            id = "dram1"
            kind = "rhetsim-mem-dram"
            [units.config]
            size_mb = 64
            [[buses]]
            kind = "mem"
            id = "sys-bus"
            initiators = ["cpu0"]
            [[buses.targets]]
            unit = "dram0"
            base = 0x80000000
            [[buses.targets]]
            unit = "dram1"
            base = 0x80001000
            "#,
        );
        assert!(report.errors.iter().any(|e| e.contains("overlap")));
    }

    #[test]
    fn allows_adjacent_memory_targets() {
        let report = validate_with_catalog(
            r#"
            name = "adjacent"
            [[units]]
            id = "cpu0"
            kind = "mock-cpu"
            [[units]]
            id = "dram0"
            kind = "rhetsim-mem-dram"
            [units.config]
            size_mb = 64
            [[units]]
            id = "dram1"
            kind = "rhetsim-mem-dram"
            [units.config]
            size_mb = 64
            [[buses]]
            kind = "mem"
            id = "sys-bus"
            initiators = ["cpu0"]
            [[buses.targets]]
            unit = "dram0"
            base = 0x80000000
            [[buses.targets]]
            unit = "dram1"
            base = 0x84000000
            "#,
        );
        assert!(report.is_ok(), "{:?}", report.errors);
    }

    #[test]
    fn overlap_bus_allows_aliases() {
        let report = validate(
            r#"
            name = "aliases"
            [[units]]
            id = "cpu0"
            kind = "mock-cpu"
            [[units]]
            id = "dram0"
            kind = "rhetsim-mem-dram"
            [units.config]
            size_mb = 64
            [[units]]
            id = "dram1"
            kind = "rhetsim-mem-dram"
            [units.config]
            size_mb = 64
            [[buses]]
            kind = "mem"
            id = "sys-bus"
            overlap = true
            initiators = ["cpu0"]
            [[buses.targets]]
            unit = "dram0"
            base = 0x80000000
            [[buses.targets]]
            unit = "dram1"
            base = 0x80000000
            "#,
        );
        assert!(report.is_ok(), "{:?}", report.errors);
    }

    #[test]
    fn rejects_legacy_x86_boot_fields_in_unit_config() {
        let report = validate(
            r#"
            name = "legacy-x86"
            [[units]]
            id = "cpu0"
            kind = "rhetsim-cpu-x86"
            [units.config]
            harts = 1
            memory_size = 16777216
            payload = "hello.bin"
            console = true
            "#,
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.contains("config.memory_size")),
            "{:?}",
            report.errors
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.contains("config.payload")),
            "{:?}",
            report.errors
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.contains("config.console")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn rejects_legacy_x86_device_fields_in_unit_config() {
        let report = validate(
            r#"
            name = "legacy-x86-devices"
            [[units]]
            id = "cpu0"
            kind = "rhetsim-cpu-x86"
            [units.config]
            harts = 1
            virtio_blk = ["disk.img"]
            virtio_console = true
            virtio_net = true
            net_backend = "user"
            virtio_iommu = true
            riscv_soc = true
            "#,
        );
        for key in [
            "virtio_blk",
            "virtio_console",
            "virtio_net",
            "net_backend",
            "virtio_iommu",
            "riscv_soc",
        ] {
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| error.contains(&format!("config.{key}"))),
                "missing config.{key}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn rejects_zero_boot_memory() {
        let loaded = crate::loader::load_document_from_str(
            r#"
schema_version = 2
name = "zero-memory"
[[domains]]
id = "root"

[domains.boot]
firmware = "OVMF.fd"
memory = { size = 0 }
"#,
        );
        let error = loaded.expect_err("zero memory");
        assert!(error.to_string().contains("memory.size"), "{error}");
    }

    #[test]
    fn normalizes_g_and_b_aliases() {
        let g = normalize_isa("rv64gc");
        for extension in ["i", "m", "a", "f", "d", "c", "zicsr", "zifencei"] {
            assert!(g.contains(extension), "{extension}");
        }
        let b = normalize_isa("rv64imacb");
        for extension in ["zba", "zbb", "zbs"] {
            assert!(b.contains(extension), "{extension}");
        }
    }

    #[test]
    fn normalizes_vector_and_versioned_tokens() {
        let v = normalize_isa("rv64gcv");
        assert!(v.contains("v"), "{v:?}");
        assert!(v.contains("i"), "{v:?}");

        // A multi-letter tail without an underscore stays one token.
        let vendor = normalize_isa("rv64imafdcvxthead");
        assert!(vendor.contains("v"), "{vendor:?}");
        assert!(vendor.contains("xthead"), "{vendor:?}");

        // Trailing NpM version suffixes are stripped.
        let versioned = normalize_isa("RV64IMAFDC_ZICSR2P0_ZIFENCEI");
        assert!(versioned.contains("zicsr"), "{versioned:?}");
        assert!(!versioned.contains("zicsr2p0"), "{versioned:?}");
        assert!(versioned.contains("zifencei"), "{versioned:?}");
    }

    #[test]
    fn dts_isa_reader_skips_extensions_property() {
        let dir = std::env::temp_dir().join(format!("rhetsim-dts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("board.dts");
        std::fs::write(
            &path,
            r#"
            cpu@0 {
                riscv,isa = "rv64imac";
                riscv,isa-extensions = "i", "m", "a", "c";
            };
            "#,
        )
        .expect("write dts");
        let values = read_dts_isa(&path).expect("parse dts");
        assert_eq!(values, vec!["rv64imac".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
