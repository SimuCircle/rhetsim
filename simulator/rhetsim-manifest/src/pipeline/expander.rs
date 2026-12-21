//! Expander — count expansion, reference rewriting and root-domain wrapping.
//!
//! `expand` produces the v2 runtime-facing manifest. `expand_v1` preserves the
//! old count-only behavior used by `--flatten` and by the author validator.

use crate::expanded::{
    BoundaryDesc, BoundaryOwner, BoundarySideDesc, BoundarySync, DmaPortDesc, DomainDesc,
    ExpandedManifest, ExpandedUnit, SlotTemplateDesc, TranslationDomainDesc,
};
use crate::manifest::{BusDesc, CountSpec, Manifest, UnitDesc};
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_kit::behavior::translation_domain_of;
use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_kit::{BoundaryKind, BoundarySideId, ExecutionBinding};
use std::collections::{BTreeMap, HashSet};

/// Manifest expander.
pub struct Expander;

impl Default for Expander {
    fn default() -> Self {
        Self::new()
    }
}

impl Expander {
    /// Create an expander.
    pub fn new() -> Self {
        Self
    }

    /// Expand an author manifest into the v2 runtime manifest.
    pub fn expand(&self, manifest: &Manifest) -> RhetResult<ExpandedManifest> {
        reject_unsupported(manifest)?;

        let mut aliases: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut units: Vec<ExpandedUnit> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for desc in &manifest.units {
            let expanded = expand_unit(desc)?;
            let ids: Vec<String> = expanded.iter().map(|unit| unit.id.clone()).collect();
            aliases.insert(desc.id.clone(), ids);
            for unit in expanded {
                if !seen.insert(unit.id.clone()) {
                    return Err(RhetError::InvalidConfig(format!(
                        "count expansion generated duplicate unit id '{}'",
                        unit.id
                    )));
                }
                units.push(unit);
            }
        }

        for unit in &mut units {
            unit.depends_on = rewrite_list(&unit.depends_on, &aliases)?;
        }

        let buses = manifest
            .buses
            .iter()
            .map(|bus| rewrite_bus(bus, &aliases))
            .collect::<RhetResult<Vec<_>>>()?;

        let mut expanded = ExpandedManifest {
            schema_version: crate::expanded::EXPANDED_SCHEMA_VERSION,
            name: manifest.name.clone(),
            boot: manifest.boot.clone(),
            domains: vec![DomainDesc {
                id: "root".to_string(),
                parent: None,
                execution: ExecutionBinding::Inherit,
                always_on: false,
                initial_power: rhetsim_kit::DomainPowerState::On,
                wake: Vec::new(),
                boot: None,
                units,
                buses,
                shared_devices: None,
                clock: None,
            }],
            boundaries: Vec::new(),
            power_grants: Vec::new(),
            profile: manifest.profile.clone(),
            slots: manifest.slots.clone(),
            slot_templates: manifest
                .templates
                .iter()
                .map(|template| SlotTemplateDesc {
                    id: template.id.clone(),
                    kind: template.kind.clone(),
                    backend: template.backend,
                    timing: template.timing,
                    fidelity: template.fidelity,
                    config: template.config.clone(),
                })
                .collect(),
            domain_templates: manifest.domain_templates.clone(),
        };
        synthesize_iommu_boundaries(&mut expanded, None)?;
        Ok(expanded)
    }

    /// Expand an author manifest and component-declared composites.
    pub fn expand_with_catalog(
        &self,
        manifest: &Manifest,
        catalog: &rhetsim_kit::ComponentCatalog,
    ) -> RhetResult<ExpandedManifest> {
        let expanded = self.expand(manifest)?;
        let mut expanded = crate::composite::expand_composites(&expanded, catalog)?;
        expand_companions(&mut expanded, catalog)?;
        synthesize_iommu_boundaries(&mut expanded, Some(catalog))?;
        Ok(expanded)
    }

    /// Old v1 count-only expansion, kept for `--flatten` and author validation.
    pub fn expand_v1(&self, manifest: &Manifest) -> RhetResult<Manifest> {
        let mut expanded = manifest.clone();
        expanded.units = manifest.units.iter().flat_map(expand_unit_v1).collect();
        Ok(expanded)
    }
}

fn reject_unsupported(manifest: &Manifest) -> RhetResult<()> {
    for unit in &manifest.units {
        reject_unit(unit)?;
    }
    let mut template_ids: HashSet<&str> = manifest
        .templates
        .iter()
        .map(|template| template.id.as_str())
        .collect();
    for template in &manifest.domain_templates {
        if template.id.trim().is_empty() {
            return Err(RhetError::InvalidConfig(
                "domain template id must not be empty".into(),
            ));
        }
        if !template_ids.insert(template.id.as_str()) {
            return Err(RhetError::InvalidConfig(format!(
                "duplicate slot/domain template id '{}'",
                template.id
            )));
        }
    }
    let referenced: HashSet<&str> = manifest
        .slots
        .iter()
        .map(|slot| slot.template.as_str())
        .collect();
    for template in &manifest.templates {
        if !referenced.contains(template.id.as_str()) {
            return Err(RhetError::InvalidConfig(format!(
                "slot template '{}' is not referenced by any slot",
                template.id
            )));
        }
        reject_unit(template)?;
    }
    for template in &manifest.domain_templates {
        if !referenced.contains(template.id.as_str()) {
            return Err(RhetError::InvalidConfig(format!(
                "domain template '{}' is not referenced by any slot",
                template.id
            )));
        }
    }
    for slot in &manifest.slots {
        if !template_ids.contains(slot.template.as_str()) {
            return Err(RhetError::InvalidConfig(format!(
                "slot '{}' references unknown template '{}'",
                slot.id, slot.template
            )));
        }
    }
    Ok(())
}

fn reject_unit(unit: &UnitDesc) -> RhetResult<()> {
    if unit.template.is_some() {
        return Err(RhetError::NotSupported(
            "unit templates are not expanded in A1",
        ));
    }
    if !unit.sub_units.is_empty() {
        return Err(RhetError::NotSupported(
            "composite sub_units are not expanded in A1",
        ));
    }
    Ok(())
}

fn count_instances(count: &Option<CountSpec>) -> RhetResult<(u32, u32)> {
    match count {
        None => Ok((0, 1)),
        Some(CountSpec::Fixed(n)) => Ok((0, *n)),
        Some(CountSpec::Range { from, to }) => {
            if from > to {
                return Err(RhetError::InvalidConfig(format!(
                    "count range {from}..{to} is empty or reversed"
                )));
            }
            Ok((*from, to.saturating_sub(*from) + 1))
        }
    }
}

fn expand_unit(desc: &UnitDesc) -> RhetResult<Vec<ExpandedUnit>> {
    let (offset, count) = count_instances(&desc.count)?;
    let mut units = Vec::with_capacity(count as usize);
    for index in 0..count {
        let id = if desc.count.is_some() {
            format!("{}[{}]", desc.id, offset + index)
        } else {
            desc.id.clone()
        };
        units.push(ExpandedUnit {
            id,
            kind: desc.kind.clone(),
            backend: desc.backend,
            timing: desc.timing,
            fidelity: desc.fidelity,
            config: desc.config.clone(),
            execution: desc.execution,
            depends_on: desc.depends_on.clone(),
        });
    }
    Ok(units)
}

fn expand_unit_v1(desc: &UnitDesc) -> Vec<UnitDesc> {
    match &desc.count {
        None => vec![desc.clone()],
        Some(CountSpec::Fixed(n)) => (0..*n)
            .map(|index| {
                let mut expanded = desc.clone();
                expanded.id = format!("{}[{}]", desc.id, index);
                expanded.count = None;
                expanded
            })
            .collect(),
        Some(CountSpec::Range { from, to }) => (*from..=*to)
            .map(|index| {
                let mut expanded = desc.clone();
                expanded.id = format!("{}[{}]", desc.id, index);
                expanded.count = None;
                expanded
            })
            .collect(),
    }
}

fn expand_ref(reference: &str, aliases: &BTreeMap<String, Vec<String>>) -> RhetResult<Vec<String>> {
    if let Some(ids) = aliases.get(reference) {
        return Ok(ids.clone());
    }
    for (base, ids) in aliases {
        if let Some(suffix) = reference.strip_prefix(base.as_str()) {
            if suffix.starts_with('.') || suffix.starts_with('#') {
                return Ok(ids.iter().map(|id| format!("{id}{suffix}")).collect());
            }
        }
    }
    Ok(vec![reference.to_string()])
}

fn rewrite_singular(
    reference: &str,
    aliases: &BTreeMap<String, Vec<String>>,
) -> RhetResult<String> {
    let expanded = expand_ref(reference, aliases)?;
    match expanded.as_slice() {
        [id] => Ok(id.clone()),
        _ => Err(RhetError::InvalidConfig(format!(
            "reference '{reference}' is ambiguous after count expansion; use explicit instance ids"
        ))),
    }
}

fn rewrite_list(
    references: &[String],
    aliases: &BTreeMap<String, Vec<String>>,
) -> RhetResult<Vec<String>> {
    let mut expanded = Vec::new();
    for reference in references {
        expanded.extend(expand_ref(reference, aliases)?);
    }
    Ok(expanded)
}

fn rewrite_bus(bus: &BusDesc, aliases: &BTreeMap<String, Vec<String>>) -> RhetResult<BusDesc> {
    let mut bus = bus.clone();
    match &mut bus {
        BusDesc::Mem {
            initiators,
            targets,
            ..
        } => {
            *initiators = rewrite_list(initiators, aliases)?;
            for target in targets {
                target.unit = rewrite_singular(&target.unit, aliases)?;
                if let Some(visible_to) = &mut target.visible_to {
                    *visible_to = rewrite_list(visible_to, aliases)?;
                }
            }
        }
        BusDesc::Irq { connections, .. } => {
            for connection in connections {
                connection.from = rewrite_singular(&connection.from, aliases)?;
                connection.to = rewrite_singular(&connection.to, aliases)?;
            }
        }
        BusDesc::Data {
            producers,
            consumers,
            ..
        } => {
            *producers = rewrite_list(producers, aliases)?;
            *consumers = rewrite_list(consumers, aliases)?;
        }
        BusDesc::Sync { participants, .. } => {
            *participants = rewrite_list(participants, aliases)?;
        }
        BusDesc::Reset { connections, .. } => {
            for connection in connections {
                connection.from = rewrite_singular(&connection.from, aliases)?;
                connection.to = rewrite_singular(&connection.to, aliases)?;
            }
        }
        BusDesc::Power { connections, .. } => {
            for connection in connections {
                connection.controller = rewrite_singular(&connection.controller, aliases)?;
                connection.target = rewrite_singular(&connection.target, aliases)?;
            }
        }
        BusDesc::Interconnect { nodes, .. } => {
            *nodes = rewrite_list(nodes, aliases)?;
        }
    }
    Ok(bus)
}

/// Expand component-class companion units into author manifests.
///
/// Each class may declare default companion units in its behavior metadata;
/// a companion is injected once per domain when no unit of that kind is
/// already present. Exact `"$self"` strings in companion configs are
/// replaced with the owning unit id. Expanded manifests passed directly to
/// the runtime are authoritative and skip this pass.
pub fn expand_companions(
    manifest: &mut ExpandedManifest,
    catalog: &ComponentCatalog,
) -> RhetResult<()> {
    use rhetsim_kit::behavior::SELF_UNIT_PLACEHOLDER;
    fn substitute_self(value: &serde_json::Value, owner: &str) -> serde_json::Value {
        match value {
            serde_json::Value::String(text) if text == SELF_UNIT_PLACEHOLDER => {
                serde_json::Value::String(owner.to_string())
            }
            serde_json::Value::Array(items) => serde_json::Value::Array(
                items
                    .iter()
                    .map(|item| substitute_self(item, owner))
                    .collect(),
            ),
            serde_json::Value::Object(map) => serde_json::Value::Object(
                map.iter()
                    .map(|(key, item)| (key.clone(), substitute_self(item, owner)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    for domain in &mut manifest.domains {
        let owners: Vec<(String, String)> = domain
            .units
            .iter()
            .map(|unit| (unit.id.clone(), unit.kind.clone()))
            .collect();
        let mut additions = Vec::new();
        for (owner_id, kind) in owners {
            let Some(class) = catalog.get(&kind) else {
                continue;
            };
            for companion in &class.behavior.companions {
                if domain.units.iter().any(|unit| unit.kind == companion.kind)
                    || additions
                        .iter()
                        .any(|unit: &ExpandedUnit| unit.kind == companion.kind)
                {
                    continue;
                }
                let mut id = companion.id.clone();
                let mut suffix = 0u32;
                while domain.units.iter().any(|unit| unit.id == id)
                    || additions.iter().any(|unit: &ExpandedUnit| unit.id == id)
                {
                    suffix += 1;
                    id = format!("{}_{}", companion.id, suffix);
                }
                additions.push(ExpandedUnit {
                    id,
                    kind: companion.kind.clone(),
                    config: substitute_self(&companion.config, &owner_id),
                    backend: Default::default(),
                    timing: Default::default(),
                    fidelity: None,
                    execution: None,
                    depends_on: Vec::new(),
                });
            }
        }
        domain.units.extend(additions);
    }
    Ok(())
}

/// Author sugar for `config.iommu`: synthesize the explicit TranslationDomain
/// boundary and one DmaPort per requesting unit in the expanded manifest.
pub(crate) fn synthesize_iommu_boundaries(
    manifest: &mut ExpandedManifest,
    catalog: Option<&ComponentCatalog>,
) -> RhetResult<()> {
    // Locate every unit (and the domain that owns it) so references resolve
    // across domains and the requester/target sides can be derived.
    let mut locations: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for domain in &manifest.domains {
        for (index, unit) in domain.units.iter().enumerate() {
            locations.insert(unit.id.clone(), (domain.id.clone(), index));
        }
    }

    // Group requesters by iommu unit id in declaration order.
    let mut groups: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for domain in &manifest.domains {
        for unit in &domain.units {
            let Some(iommu) = unit.config.get("iommu").and_then(|value| value.as_str()) else {
                continue;
            };
            if iommu.is_empty() {
                continue;
            }
            let index = match groups.iter().position(|(id, _)| id == iommu) {
                Some(index) => index,
                None => {
                    groups.push((iommu.to_string(), Vec::new()));
                    groups.len() - 1
                }
            };
            groups[index].1.push((domain.id.clone(), unit.id.clone()));
        }
    }

    for (iommu_id, requesters) in groups {
        let Some((target_domain, _)) = locations.get(&iommu_id).cloned() else {
            return Err(RhetError::InvalidConfig(format!(
                "unit config `iommu = \"{iommu_id}\"` references an unknown iommu unit"
            )));
        };
        let requester_domain = requesters
            .first()
            .map(|(domain, _)| domain.clone())
            .unwrap_or_else(|| target_domain.clone());
        if requesters
            .iter()
            .any(|(domain, _)| domain != &requester_domain)
        {
            return Err(RhetError::InvalidConfig(format!(
                "iommu '{iommu_id}' has requesters in multiple domains; declare explicit boundaries"
            )));
        }
        if let Some(existing) = manifest
            .boundaries
            .iter()
            .find(|boundary| boundary.id == iommu_id)
        {
            if existing.kind != BoundaryKind::TranslationDomain {
                return Err(RhetError::InvalidConfig(format!(
                    "iommu '{iommu_id}': boundary id is already used by a {} boundary",
                    existing.kind.name()
                )));
            }
            continue;
        }
        let side = |domain: &str| BoundarySideDesc {
            domain: domain.to_string(),
            view: None,
            bus: None,
            window_base: 0,
            window_size: 0,
            irq: None,
            irq_sink: None,
        };
        let dma_ports = requesters
            .iter()
            .enumerate()
            .map(|(index, (_, unit_id))| DmaPortDesc {
                id: format!("{unit_id}.dma"),
                requester_side: BoundarySideId::B,
                target_side: BoundarySideId::A,
                stream_id: (index + 1) as u32,
                target_bus: None,
                translation: Some(iommu_id.clone()),
                identity: false,
                priority: None,
            })
            .collect();
        manifest.boundaries.push(BoundaryDesc {
            id: iommu_id.clone(),
            kind: BoundaryKind::TranslationDomain,
            owner: BoundaryOwner::Platform,
            sync: BoundarySync::default(),
            declarative: false,
            sides: vec![side(&target_domain), side(&requester_domain)],
            dma_ports,
            translation: Some(TranslationDomainDesc::default()),
            ..BoundaryDesc::default()
        });
    }

    // A virtio-iommu unit may be declared without any device referencing it
    // yet; keep its explicit TranslationDomain boundary available so the
    // component always programs boundary-owned state.
    let standalone: Vec<(String, String)> = manifest
        .domains
        .iter()
        .flat_map(|domain| {
            domain
                .units
                .iter()
                .filter(|unit| translation_domain_of(catalog, &unit.kind))
                .map(|unit| (domain.id.clone(), unit.id.clone()))
        })
        .collect();
    for (domain, iommu_id) in standalone {
        if manifest
            .boundaries
            .iter()
            .any(|boundary| boundary.id == iommu_id)
        {
            continue;
        }
        let side = |domain: &str| BoundarySideDesc {
            domain: domain.to_string(),
            view: None,
            bus: None,
            window_base: 0,
            window_size: 0,
            irq: None,
            irq_sink: None,
        };
        manifest.boundaries.push(BoundaryDesc {
            id: iommu_id,
            kind: BoundaryKind::TranslationDomain,
            owner: BoundaryOwner::Platform,
            sync: BoundarySync::default(),
            declarative: false,
            sides: vec![side(&domain), side(&domain)],
            translation: Some(TranslationDomainDesc::default()),
            ..BoundaryDesc::default()
        });
    }
    Ok(())
}
