//! Unit, slot, address and reference validation.

use super::*;

impl Validator {
    pub(super) fn check_expanded_addresses(
        &self,
        units: &[ExpandedUnit],
        path: &DomainPath,
        buses: &[BusDesc],
        report: &mut ValidationReport,
        catalog: Option<&ComponentCatalog>,
    ) {
        let units: HashMap<&str, &ExpandedUnit> =
            units.iter().map(|unit| (unit.id.as_str(), unit)).collect();
        for bus in buses {
            let BusDesc::Mem {
                id,
                overlap,
                targets,
                ..
            } = bus
            else {
                continue;
            };
            if *overlap {
                continue;
            }
            let mut ranges: Vec<(u64, u64, &str)> = Vec::new();
            for target in targets {
                let size = target.size.or_else(|| {
                    units
                        .get(target.unit.as_str())
                        .and_then(|unit| expanded_unit_size(unit, catalog))
                });
                let Some(size) = size else {
                    report.warnings.push(format!(
                        "domain '{}': bus '{id}': address range for target '{}' is unknown; overlap not checked",
                        path.as_str(),
                        target.unit
                    ));
                    continue;
                };
                let Some(end) = target.base.checked_add(size) else {
                    report.errors.push(format!(
                        "domain '{}': bus '{id}': target '{}' address overflows u64",
                        path.as_str(),
                        target.unit
                    ));
                    continue;
                };
                ranges.push((target.base, end, target.unit.as_str()));
            }
            ranges.sort_by_key(|range| range.0);
            for pair in ranges.windows(2) {
                let (start_a, end_a, unit_a) = pair[0];
                let (start_b, _, unit_b) = pair[1];
                if end_a > start_b {
                    report.errors.push(format!(
                        "domain '{}': bus '{id}': targets '{unit_a}' [0x{start_a:x}..0x{end_a:x}) and '{unit_b}' [0x{start_b:x}..) overlap",
                        path.as_str()
                    ));
                }
            }
        }
    }

    pub(super) fn check_duplicates(
        &self,
        manifest: &Manifest,
        report: &mut ValidationReport,
    ) -> OmniResult<()> {
        let expanded = Expander::new().expand_v1(manifest)?;
        let mut unit_seen = HashSet::new();
        for unit in &expanded.units {
            if !unit_seen.insert(unit.id.clone()) {
                report
                    .errors
                    .push(format!("duplicate unit id '{}'", unit.id));
            }
        }

        let mut sub_seen = HashSet::new();
        for unit in &manifest.units {
            for child in &unit.sub_units {
                check_sub_unit_ids(child, &unit.id, &mut sub_seen, report);
            }
        }

        let mut bus_seen = HashSet::new();
        for bus in &manifest.buses {
            if !bus_seen.insert(bus.id().to_string()) {
                report
                    .errors
                    .push(format!("duplicate bus id '{}'", bus.id()));
            }
        }

        Ok(())
    }

    pub(super) fn check_slots(
        &self,
        slots: &[SlotSpec],
        template_ids: &[String],
        report: &mut ValidationReport,
    ) {
        let mut template_seen = HashSet::new();
        for template_id in template_ids {
            if template_id.trim().is_empty() {
                report
                    .errors
                    .push("slot template id must not be empty".into());
            }
            if !template_seen.insert(template_id.as_str()) {
                report
                    .errors
                    .push(format!("duplicate slot template id '{template_id}'"));
            }
        }
        let mut referenced = HashSet::new();
        let mut slot_ids = HashSet::new();
        let mut bdfs: HashMap<(u8, u8, u8), &str> = HashMap::new();
        let mut intx: HashMap<u32, &str> = HashMap::new();
        let mut windows: Vec<(u64, u64, &str)> = Vec::new();
        for slot in slots {
            if slot.id.trim().is_empty() {
                report.errors.push("slot id must not be empty".into());
            }
            if !slot_ids.insert(slot.id.as_str()) {
                report
                    .errors
                    .push(format!("duplicate slot id '{}'", slot.id));
            }
            if template_seen.contains(slot.template.as_str()) {
                referenced.insert(slot.template.as_str());
            } else {
                report.errors.push(format!(
                    "slot '{}' references unknown template '{}'",
                    slot.id, slot.template
                ));
            }
            if let Some(bdf) = slot.bdf {
                if bdf.device > 31 {
                    report.errors.push(format!(
                        "slot '{}' BDF device {} exceeds 31",
                        slot.id, bdf.device
                    ));
                }
                if bdf.function > 7 {
                    report.errors.push(format!(
                        "slot '{}' BDF function {} exceeds 7",
                        slot.id, bdf.function
                    ));
                }
                let key = (bdf.bus, bdf.device, bdf.function);
                if let Some(previous) = bdfs.insert(key, slot.id.as_str()) {
                    report.errors.push(format!(
                        "slots '{}' and '{}' share BDF {:02x}:{:02x}.{}",
                        previous, slot.id, bdf.bus, bdf.device, bdf.function
                    ));
                }
            }
            if let Some(line) = slot.intx {
                if let Some(previous) = intx.insert(line, slot.id.as_str()) {
                    report.errors.push(format!(
                        "slots '{}' and '{}' share INTx line {line}",
                        previous, slot.id
                    ));
                }
            }
            if let Some(window) = slot.window {
                if window.size == 0 {
                    report
                        .errors
                        .push(format!("slot '{}' MMIO window size is zero", slot.id));
                } else {
                    match window.base.checked_add(window.size) {
                        None => report.errors.push(format!(
                            "slot '{}' MMIO window overflows address space",
                            slot.id
                        )),
                        Some(end) => {
                            for (other_base, other_end, other_id) in &windows {
                                if window.base < *other_end && *other_base < end {
                                    report.errors.push(format!(
                                        "slot '{}' MMIO window overlaps slot '{}'",
                                        slot.id, other_id
                                    ));
                                }
                            }
                            windows.push((window.base, end, slot.id.as_str()));
                        }
                    }
                }
            }
            if !slot.initial_presence && slot.initial_power == SlotPowerState::On {
                report.errors.push(format!(
                    "slot '{}' is initially absent but powered on",
                    slot.id
                ));
            }
        }
        for template_id in template_ids {
            if !referenced.contains(template_id.as_str()) {
                report.errors.push(format!(
                    "slot template '{template_id}' is not referenced by any slot"
                ));
            }
        }
    }

    pub(super) fn check_references(
        &self,
        manifest: &Manifest,
        ids: &HashSet<String>,
        templates: &HashSet<&str>,
        report: &mut ValidationReport,
    ) {
        for unit in &manifest.units {
            check_unit_references(unit, ids, templates, report);
        }

        for bus in &manifest.buses {
            match bus {
                BusDesc::Mem {
                    id,
                    initiators,
                    targets,
                    ..
                } => {
                    for initiator in initiators {
                        if !ids.contains(initiator) {
                            report.errors.push(format!(
                                "bus '{id}' references unknown initiator '{initiator}'"
                            ));
                        }
                    }
                    for target in targets {
                        if !ids.contains(&target.unit) {
                            report.errors.push(format!(
                                "bus '{id}' references unknown target unit '{}'",
                                target.unit
                            ));
                        }
                    }
                }
                BusDesc::Irq { id, connections } => {
                    for connection in connections {
                        check_signal_ref(id, "from", &connection.from, ids, report);
                        check_signal_ref(id, "to", &connection.to, ids, report);
                    }
                }
                BusDesc::Data {
                    id,
                    producers,
                    consumers,
                } => {
                    for producer in producers {
                        if !ids.contains(producer) {
                            report.errors.push(format!(
                                "bus '{id}' references unknown producer '{producer}'"
                            ));
                        }
                    }
                    for consumer in consumers {
                        if !ids.contains(consumer) {
                            report.errors.push(format!(
                                "bus '{id}' references unknown consumer '{consumer}'"
                            ));
                        }
                    }
                }
                BusDesc::Sync {
                    id, participants, ..
                } => {
                    for participant in participants {
                        if !ids.contains(participant) {
                            report.errors.push(format!(
                                "bus '{id}' references unknown participant '{participant}'"
                            ));
                        }
                    }
                }
                BusDesc::Reset { id, connections } => {
                    for connection in connections {
                        check_signal_ref(id, "from", &connection.from, ids, report);
                        check_signal_ref(id, "to", &connection.to, ids, report);
                    }
                }
                BusDesc::Power { id, connections } => {
                    for connection in connections {
                        check_signal_ref(id, "controller", &connection.controller, ids, report);
                        check_signal_ref(id, "target", &connection.target, ids, report);
                    }
                }
                BusDesc::Interconnect { id, nodes, .. } => {
                    for node in nodes {
                        if !ids.contains(node) {
                            report
                                .errors
                                .push(format!("bus '{id}' references unknown node '{node}'"));
                        }
                    }
                }
            }
        }
    }

    pub(super) fn check_addresses(
        &self,
        manifest: &Manifest,
        report: &mut ValidationReport,
        catalog: Option<&ComponentCatalog>,
    ) {
        let units: HashMap<&str, &UnitDesc> = manifest
            .units
            .iter()
            .map(|unit| (unit.id.as_str(), unit))
            .collect();

        for bus in &manifest.buses {
            let BusDesc::Mem {
                id,
                overlap,
                targets,
                ..
            } = bus
            else {
                continue;
            };
            if *overlap {
                continue;
            }

            let mut ranges: Vec<(u64, u64, &str)> = Vec::new();
            for target in targets {
                let size = target.size.or_else(|| {
                    units
                        .get(target.unit.as_str())
                        .and_then(|unit| unit_size(unit, catalog))
                });
                let Some(size) = size else {
                    report.warnings.push(format!(
                        "bus '{id}': address range for target '{}' is unknown; overlap not checked",
                        target.unit
                    ));
                    continue;
                };
                let Some(end) = target.base.checked_add(size) else {
                    report.errors.push(format!(
                        "bus '{id}': target '{}' address overflows u64",
                        target.unit
                    ));
                    continue;
                };
                ranges.push((target.base, end, target.unit.as_str()));
            }

            ranges.sort_by_key(|range| range.0);
            for pair in ranges.windows(2) {
                let (start_a, end_a, unit_a) = pair[0];
                let (start_b, _, unit_b) = pair[1];
                if end_a > start_b {
                    report.errors.push(format!(
                        "bus '{id}': targets '{unit_a}' [0x{start_a:x}..0x{end_a:x}) and \
                         '{unit_b}' [0x{start_b:x}..) overlap"
                    ));
                }
            }
        }
    }

    pub(super) fn check_layer_consistency(
        &self,
        resolved: &ResolvedLayers,
        report: &mut ValidationReport,
    ) {
        let cpu_units: Vec<&UnitDesc> = resolved
            .manifest
            .units
            .iter()
            .filter(|unit| CpuArch::from_unit_kind(&unit.kind).is_some_and(CpuArch::has_profiles))
            .collect();
        for unit in &cpu_units {
            let arch = CpuArch::from_unit_kind(&unit.kind).expect("CPU unit has an architecture");
            match effective_profile(arch, unit, resolved.cpu_profile.as_deref()) {
                Some(name) => match lookup_cpu_profile(arch, name) {
                    Ok(profile) => {
                        if let Err(error) = profile.ensure_implemented() {
                            report.errors.push(format!("unit '{}': {error}", unit.id));
                        }
                    }
                    Err(error) => {
                        report.errors.push(format!("unit '{}': {error}", unit.id));
                    }
                },
                None => {
                    let key = arch.profile_key().unwrap_or("cpu_type");
                    report.warnings.push(format!(
                        "unit '{}' does not declare {key}; cannot verify a CPU profile",
                        unit.id
                    ));
                }
            }
        }
    }
}
