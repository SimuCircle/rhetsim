//! Validator — static manifest validation.
//!
//! Flat manifests are checked for duplicate ids, dangling bus/IRQ references
//! and overlapping memory maps. CPU profile validation and board device-tree
//! ISA properties are owned by the CPU component classes, not this platform
//! validator.

use crate::expanded::{
    BoundaryDesc, BoundarySync, DomainPlan, DomainTemplateDesc, ExpandedManifest, ExpandedUnit,
    EXPANDED_SCHEMA_VERSION, MIN_BOUNDARY_WINDOW_SIZE,
};
use crate::expander::Expander;
use crate::layers::ResolvedLayers;
use crate::manifest::{BootDesc, BusDesc, Manifest, UnitDesc};
use rhetsim_core::error::RhetResult;
use rhetsim_core::slot::{SlotPowerState, SlotSpec};
use rhetsim_core::unit::{BootStep, UnitCaps};
use rhetsim_kit::behavior::{memory_behavior_of, memory_size_from_config, validate_memory_size};
use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_kit::class::ComponentFactory;
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::{
    BoundaryCapabilities, BoundaryKind, BoundarySideId, DomainPowerState, ExecutionBinding,
    PowerAction,
};
use std::collections::{BTreeSet, HashMap, HashSet};

mod boot;
mod boundaries;
mod check_domains;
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

    pub fn validate(&self, manifest: &Manifest) -> RhetResult<ValidationReport> {
        self.validate_impl(manifest, None)
    }

    /// Structural validation with catalog-derived behavior metadata (memory
    /// sizes, overlap checks) available; the catalog is authoritative.
    pub fn validate_with_catalog(
        &self,
        manifest: &Manifest,
        catalog: &ComponentCatalog,
    ) -> RhetResult<ValidationReport> {
        let mut report = self.validate_impl(manifest, Some(catalog))?;
        for unit in &manifest.units {
            if catalog.get(&unit.kind).is_none() {
                report.errors.push(format!(
                    "unknown unit kind '{}' for '{}'",
                    unit.kind, unit.id
                ));
            }
        }
        for template in &manifest.templates {
            match catalog.get(&template.kind) {
                None => report.errors.push(format!(
                    "unknown unit kind '{}' for template '{}'",
                    template.kind, template.id
                )),
                Some(class) if !class.caps.contains(UnitCaps::SLOT_ENDPOINT) => {
                    report.errors.push(format!(
                        "slot template '{}' kind '{}' does not declare SlotEndpoint capability",
                        template.id, template.kind
                    ));
                }
                Some(_) => {}
            }
        }
        Ok(report)
    }

    fn validate_impl(
        &self,
        manifest: &Manifest,
        catalog: Option<&ComponentCatalog>,
    ) -> RhetResult<ValidationReport> {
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
        self.check_memory_limits(manifest, catalog, &mut report);
        let template_ids: Vec<String> = manifest
            .templates
            .iter()
            .map(|template| template.id.clone())
            .chain(
                manifest
                    .domain_templates
                    .iter()
                    .map(|template| template.id.clone()),
            )
            .collect();
        self.check_domain_templates(&manifest.domain_templates, &mut report);
        self.check_slots(&manifest.slots, &template_ids, &mut report);

        Ok(report)
    }

    /// Validate a layered composition structurally; CPU profile validation is
    /// performed by the CPU component classes through `validate_config`.
    pub fn validate_layered(&self, resolved: &ResolvedLayers) -> RhetResult<ValidationReport> {
        self.validate(&resolved.manifest)
    }

    /// Validate an expanded v2 manifest: domain tree, per-domain namespaces,
    /// local references and cross-domain isolation.
    pub fn validate_expanded(&self, manifest: &ExpandedManifest) -> RhetResult<ValidationReport> {
        self.validate_expanded_impl(manifest, None)
    }

    /// Expanded validation with catalog-derived behavior metadata available
    /// for capacity resolution (memory classes declare their `size` key
    /// contract via class metadata).
    fn validate_expanded_impl(
        &self,
        manifest: &ExpandedManifest,
        catalog: Option<&ComponentCatalog>,
    ) -> RhetResult<ValidationReport> {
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
        self.check_expanded_memory_limits(manifest, &plans, catalog, &mut report);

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
                if let BusDesc::Irq { connections, .. } = bus {
                    for connection in connections {
                        if connection.irq.is_none() {
                            report.errors.push(format!(
                                "domain '{}': irq bus '{bus_id}': connection {}->{} has no `irq` line",
                                path.as_str(),
                                connection.from,
                                connection.to
                            ));
                        }
                    }
                }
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
            .chain(
                manifest
                    .domain_templates
                    .iter()
                    .map(|template| template.id.clone()),
            )
            .collect();
        self.check_domain_templates(&manifest.domain_templates, &mut report);
        self.check_slots(&manifest.slots, &template_ids, &mut report);
        for slot in &manifest.slots {
            let domain = slot.effective_domain();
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

    fn check_memory_limits(
        &self,
        manifest: &Manifest,
        catalog: Option<&ComponentCatalog>,
        report: &mut ValidationReport,
    ) {
        fn check_unit(
            unit: &UnitDesc,
            catalog: Option<&ComponentCatalog>,
            report: &mut ValidationReport,
        ) {
            if let Some(size) = unit_size(unit, catalog) {
                check_memory_capacity(
                    size,
                    &format!("unit '{}' (kind '{}')", unit.id, unit.kind),
                    report,
                );
            }
            for child in &unit.sub_units {
                check_unit(child, catalog, report);
            }
        }
        for unit in manifest.units.iter().chain(manifest.templates.iter()) {
            check_unit(unit, catalog, report);
        }
        for bus in &manifest.buses {
            if let BusDesc::Mem { id, targets, .. } = bus {
                for target in targets {
                    if let Some(size) = target.size {
                        check_memory_capacity(
                            size,
                            &format!("bus '{id}': target '{}'", target.unit),
                            report,
                        );
                    }
                }
            }
        }
    }

    fn check_expanded_memory_limits(
        &self,
        manifest: &ExpandedManifest,
        plans: &[DomainPlan<'_>],
        catalog: Option<&ComponentCatalog>,
        report: &mut ValidationReport,
    ) {
        for plan in plans {
            for unit in &plan.domain.units {
                if let Some(size) = expanded_unit_size(unit, catalog) {
                    check_memory_capacity(
                        size,
                        &format!(
                            "domain '{}': unit '{}' (kind '{}')",
                            plan.path.as_str(),
                            unit.id,
                            unit.kind
                        ),
                        report,
                    );
                }
            }
            for bus in &plan.domain.buses {
                if let BusDesc::Mem { id, targets, .. } = bus {
                    for target in targets {
                        if let Some(size) = target.size {
                            check_memory_capacity(
                                size,
                                &format!(
                                    "domain '{}': bus '{id}': target '{}'",
                                    plan.path.as_str(),
                                    target.unit
                                ),
                                report,
                            );
                        }
                    }
                }
            }
        }
        for template in &manifest.domain_templates {
            for unit in &template.units {
                if let Some(size) = expanded_unit_size(unit, catalog) {
                    check_memory_capacity(
                        size,
                        &format!(
                            "domain template '{}': unit '{}' (kind '{}')",
                            template.id, unit.id, unit.kind
                        ),
                        report,
                    );
                }
            }
        }
    }

    /// Catalog-dependent expanded checks: known kinds, typed config,
    /// execution binding, Passive domains and singleton policy.
    pub fn validate_expanded_with_catalog(
        &self,
        manifest: &ExpandedManifest,
        catalog: &ComponentCatalog,
    ) -> RhetResult<ValidationReport> {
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
            if !class.caps.contains(UnitCaps::SLOT_ENDPOINT) {
                report.errors.push(format!(
                    "slot template '{}' kind '{}' does not declare SlotEndpoint capability",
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
        for template in &manifest.domain_templates {
            for unit in &template.units {
                let Some(class) = catalog.get(&unit.kind) else {
                    report.errors.push(format!(
                        "domain template '{}' unit '{}': unknown component kind '{}'",
                        template.id, unit.id, unit.kind
                    ));
                    continue;
                };
                if unit.id == template.pcie_function
                    && !class.caps.contains(UnitCaps::SLOT_ENDPOINT)
                {
                    report.errors.push(format!(
                        "domain template '{}' pcie_function '{}' (kind '{}') does not declare SlotEndpoint capability",
                        template.id, unit.id, unit.kind
                    ));
                }
                if let Err(message) = class.validate_config_value(&unit.config) {
                    report.errors.push(format!(
                        "domain template '{}' unit '{}' (kind '{}'): invalid config: {message}",
                        template.id, unit.id, unit.kind
                    ));
                }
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
            let path = &plan.path;
            let mut singletons: HashMap<&str, &str> = HashMap::new();
            for unit in &plan.domain.units {
                let qualified = path.qualify(&unit.id);
                let Some(class) = catalog.get(&unit.kind) else {
                    report.errors.push(format!(
                        "domain '{}': unknown unit kind '{}' for '{}'",
                        path.as_str(),
                        unit.kind,
                        qualified
                    ));
                    continue;
                };
                let resolved = ExecutionBinding::resolve(
                    plan.execution,
                    unit.execution,
                    class.default_execution,
                );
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

fn check_memory_capacity(size: u64, label: &str, report: &mut ValidationReport) {
    if let Err(message) = validate_memory_size(size) {
        report.errors.push(format!("{label}: {message}"));
    }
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
