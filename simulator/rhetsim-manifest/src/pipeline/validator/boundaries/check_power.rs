//! Power-grant validation and control-graph cycle detection.

use super::super::*;

/// Validate power grants: known boundary side/target, non-empty actions,
/// capability support, always-on protection and an acyclic control graph.
pub(super) fn check_power_grants(
    manifest: &ExpandedManifest,
    plans: &[DomainPlan<'_>],
    report: &mut ValidationReport,
) {
    if manifest.power_grants.is_empty() {
        return;
    }
    let domains: HashMap<&str, &DomainPlan<'_>> = plans
        .iter()
        .map(|plan| (plan.domain.id.as_str(), plan))
        .collect();
    let boundaries: HashMap<&str, &crate::expanded::BoundaryDesc> = manifest
        .boundaries
        .iter()
        .map(|boundary| (boundary.id.as_str(), boundary))
        .collect();
    let mut edges: HashMap<String, Vec<String>> = HashMap::new();

    for grant in &manifest.power_grants {
        let Some(boundary) = boundaries.get(grant.boundary.as_str()) else {
            report.errors.push(format!(
                "power grant references unknown boundary '{}'",
                grant.boundary
            ));
            continue;
        };
        let Some(plan) = domains.get(grant.target.as_str()) else {
            report.errors.push(format!(
                "power grant for boundary '{}' references unknown target domain '{}'",
                grant.boundary, grant.target
            ));
            continue;
        };
        let Some(side) = boundary.sides.get(grant.side.index()) else {
            report.errors.push(format!(
                "power grant for boundary '{}' references side {} but the boundary declares {} sides",
                grant.boundary,
                grant.side.name(),
                boundary.sides.len()
            ));
            continue;
        };
        let Some(requester_plan) = domains.get(side.domain.as_str()) else {
            report.errors.push(format!(
                "power grant for boundary '{}' side {}: unknown requester domain '{}'",
                grant.boundary,
                grant.side.name(),
                side.domain
            ));
            continue;
        };
        if grant.actions.is_empty() {
            report.errors.push(format!(
                "power grant for boundary '{}' side {} -> '{}' has no actions",
                grant.boundary,
                grant.side.name(),
                grant.target
            ));
        }
        let mut actions = HashSet::new();
        for action in &grant.actions {
            if !actions.insert(*action) {
                report.errors.push(format!(
                    "power grant for boundary '{}' side {} -> '{}' lists action '{}' more than once",
                    grant.boundary,
                    grant.side.name(),
                    grant.target,
                    action.name()
                ));
            }
        }
        if !boundary
            .kind
            .capabilities()
            .contains(BoundaryCapabilities::POWER_CONTROL)
        {
            report.errors.push(format!(
                "power grant for boundary '{}': boundary kind '{}' does not support power control",
                grant.boundary,
                boundary.kind.name()
            ));
        }
        if plan.domain.always_on && actions.contains(&PowerAction::Off) {
            report.errors.push(format!(
                "power grant for boundary '{}' side {} -> '{}': target domain is always_on and cannot be granted 'off'",
                grant.boundary,
                grant.side.name(),
                grant.target
            ));
        }
        edges
            .entry(requester_plan.domain.id.clone())
            .or_default()
            .push(plan.domain.id.clone());
    }

    fn visit(
        node: &str,
        edges: &HashMap<String, Vec<String>>,
        colors: &mut HashMap<String, u8>,
    ) -> Option<String> {
        match colors.get(node).copied().unwrap_or(0) {
            1 => return Some(node.to_string()),
            2 => return None,
            _ => {}
        }
        colors.insert(node.to_string(), 1);
        if let Some(neighbors) = edges.get(node) {
            for neighbor in neighbors {
                if let Some(cycle) = visit(neighbor, edges, colors) {
                    return Some(cycle);
                }
            }
        }
        colors.insert(node.to_string(), 2);
        None
    }

    let mut colors: HashMap<String, u8> = HashMap::new();
    let nodes: Vec<String> = edges.keys().cloned().collect();
    for node in nodes {
        if let Some(cycle) = visit(&node, &edges, &mut colors) {
            report.errors.push(format!(
                "power grant control graph contains a cycle involving domain '{cycle}'"
            ));
            break;
        }
    }
}
