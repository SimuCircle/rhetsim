//! Execution-scope allocation from an expanded manifest (F1.4).

use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::unit::{UnitCaps, UnitId};
use rhetsim_kit::{
    ComponentCatalog, DomainPath, ExecutionBinding, ExecutionScope, ExecutionScopeKind, ScopeId,
    ScopeOrigin,
};
use rhetsim_manifest::expanded::ExpandedManifest;
use rhetsim_manifest::manifest::BusDesc;
use std::collections::{BTreeMap, BTreeSet};

/// Default mode for a root domain that declares `inherit`.
pub const DEFAULT_ROOT_SCOPE_MODE: ExecutionScopeKind = ExecutionScopeKind::Deterministic;

/// Scope allocation result shared by the Realizer and CLI listings.
#[derive(Debug)]
pub struct ScopePlan {
    scopes: Vec<ExecutionScope>,
    domain_scopes: BTreeMap<DomainPath, Option<ScopeId>>,
    unit_scopes: BTreeMap<UnitId, Option<ScopeId>>,
    warnings: Vec<String>,
}

impl ScopePlan {
    /// Allocated scopes in id order.
    pub fn scopes(&self) -> &[ExecutionScope] {
        &self.scopes
    }

    /// Look up a scope by id.
    pub fn scope(&self, id: ScopeId) -> Option<&ExecutionScope> {
        self.scopes
            .get(id as usize)
            .filter(|scope| scope.id() == id)
    }

    /// Primary scope for a domain; `None` for Passive domains.
    pub fn domain_scope(&self, path: &DomainPath) -> Option<ScopeId> {
        self.domain_scopes.get(path).copied().flatten()
    }

    /// Effective scope for a unit; `None` for Passive units.
    pub fn unit_scope(&self, id: &UnitId) -> Option<ScopeId> {
        self.unit_scopes.get(id).copied().flatten()
    }

    /// Scope allocation warnings.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Consume the plan.
    pub fn into_scopes(self) -> Vec<ExecutionScope> {
        self.scopes
    }
}

fn alloc(
    scopes: &mut Vec<ExecutionScope>,
    mode: ExecutionScopeKind,
    origin: ScopeOrigin,
) -> RhetResult<ScopeId> {
    let id = u32::try_from(scopes.len())
        .map_err(|_| RhetError::InvalidConfig("too many execution scopes".into()))?;
    scopes.push(ExecutionScope::new(id, mode, origin));
    Ok(id)
}

/// Allocate scopes for every domain and component in `expanded`.
pub fn plan_scopes(
    expanded: &ExpandedManifest,
    catalog: &ComponentCatalog,
) -> RhetResult<ScopePlan> {
    let plans = expanded.domain_plan()?;
    let mut scopes = Vec::new();
    let mut domain_scopes: BTreeMap<DomainPath, Option<ScopeId>> = BTreeMap::new();
    let mut warnings = Vec::new();

    // Domain pass: declared binding decides whether a scope is created.
    for plan in &plans {
        let parent_scope = plan
            .parent
            .as_ref()
            .and_then(|parent| domain_scopes.get(parent))
            .copied()
            .flatten();
        let scope = match plan.domain.execution {
            ExecutionBinding::Passive => None,
            ExecutionBinding::Inherit if plan.parent.is_none() => Some(alloc(
                &mut scopes,
                DEFAULT_ROOT_SCOPE_MODE,
                ScopeOrigin::Domain(plan.path.clone()),
            )?),
            ExecutionBinding::Inherit => parent_scope,
            ExecutionBinding::Local(kind) => Some(alloc(
                &mut scopes,
                kind,
                ScopeOrigin::Domain(plan.path.clone()),
            )?),
        };
        if let Some(id) = scope {
            scopes[id as usize].bind_domain(plan.path.clone());
        }
        domain_scopes.insert(plan.path.clone(), scope);
    }

    // Component pass: unit/class Local creates a component scope.
    let mut unit_scopes: BTreeMap<UnitId, Option<ScopeId>> = BTreeMap::new();
    let mut warned_modes: BTreeSet<ScopeId> = BTreeSet::new();
    for plan in &plans {
        let domain_scope = domain_scopes.get(&plan.path).copied().flatten();
        for unit in &plan.domain.units {
            let id = plan.path.qualify(&unit.id);
            let Some(class) = catalog.get(&unit.kind) else {
                return Err(RhetError::InvalidConfig(format!(
                    "unknown unit kind '{}' for '{}'",
                    unit.kind, id
                )));
            };
            let effective =
                ExecutionBinding::resolve(plan.execution, unit.execution, class.default_execution);
            let creates_local = match unit.execution {
                Some(ExecutionBinding::Local(kind)) => Some(kind),
                Some(_) => None,
                None => match class.default_execution {
                    ExecutionBinding::Local(kind) => Some(kind),
                    _ => None,
                },
            };
            let scope = match creates_local {
                Some(kind) => {
                    let sid = alloc(&mut scopes, kind, ScopeOrigin::Component(id.clone()))?;
                    if !class.caps.contains(UnitCaps::EXECUTABLE) {
                        warnings.push(format!(
                            "component '{}' requests a local scope but is not executable",
                            id
                        ));
                    }
                    Some(sid)
                }
                None if effective == ExecutionBinding::Passive => None,
                None => domain_scope,
            };
            if let Some(sid) = scope {
                let mode = scopes[sid as usize].mode();
                if class.caps.contains(UnitCaps::EXECUTABLE)
                    && mode != ExecutionScopeKind::Deterministic
                    && warned_modes.insert(sid)
                {
                    warnings.push(format!(
                        "scope {sid} mode={} is executed as deterministic virtual time in F1.4 (best effort)",
                        mode.name()
                    ));
                }
            }
            unit_scopes.insert(id, scope);
        }
    }

    // Sync buses must stay inside one execution scope.
    let mut bus_participants: BTreeSet<(ScopeId, UnitId)> = BTreeSet::new();
    for plan in &plans {
        let domain_scope = domain_scopes.get(&plan.path).copied().flatten();
        for bus in &plan.domain.buses {
            let BusDesc::Sync {
                id, participants, ..
            } = bus
            else {
                continue;
            };
            let Some(domain_scope) = domain_scope else {
                warnings.push(format!(
                    "domain '{}' is Passive: sync bus '{}' has no ExecutionScope and is not advanced",
                    plan.path.as_str(),
                    id
                ));
                continue;
            };
            for participant in participants {
                let unit_id = plan.path.qualify(participant);
                let Some(scope) = unit_scopes.get(&unit_id).copied() else {
                    continue;
                };
                match scope {
                    Some(sid) if sid != domain_scope => {
                        return Err(RhetError::InvalidConfig(format!(
                            "sync bus '{}' in domain '{}' mixes execution scopes; \
                             cross-scope synchronization requires a Boundary",
                            id,
                            plan.path.as_str()
                        )));
                    }
                    None => {
                        return Err(RhetError::InvalidConfig(format!(
                            "sync bus '{}' in domain '{}' has a Passive participant '{}'",
                            id,
                            plan.path.as_str(),
                            participant
                        )));
                    }
                    Some(sid) => {
                        if !bus_participants.insert((sid, unit_id.clone())) {
                            return Err(RhetError::InvalidConfig(format!(
                                "unit '{}' participates in multiple sync buses in the same execution scope",
                                unit_id
                            )));
                        }
                    }
                }
            }
        }
    }

    for plan in &plans {
        domain_scopes.entry(plan.path.clone()).or_insert(None);
    }

    Ok(ScopePlan {
        scopes,
        domain_scopes,
        unit_scopes,
        warnings,
    })
}

/// Allocate the execution scope of one dynamic H2 child domain.
pub(crate) fn plan_hotplug_domain(
    template: &rhetsim_manifest::expanded::DomainTemplateDesc,
    path: &DomainPath,
    catalog: &ComponentCatalog,
    scope_id: ScopeId,
) -> RhetResult<(ScopePlan, Option<ExecutionScope>)> {
    let execution = match template.execution {
        ExecutionBinding::Inherit => ExecutionBinding::Local(ExecutionScopeKind::Deterministic),
        other => other,
    };
    let scope = match execution {
        ExecutionBinding::Local(kind) => Some(ExecutionScope::new(
            scope_id,
            kind,
            ScopeOrigin::Domain(path.clone()),
        )),
        ExecutionBinding::Passive => None,
        ExecutionBinding::Inherit => unreachable!("resolved above"),
    };
    let scopes: Vec<ExecutionScope> = scope.iter().cloned().collect();
    let mut domain_scopes = BTreeMap::new();
    domain_scopes.insert(path.clone(), scope.as_ref().map(|_| scope_id));
    let mut unit_scopes = BTreeMap::new();
    for unit in &template.units {
        let id = path.qualify(&unit.id);
        let Some(class) = catalog.get(&unit.kind) else {
            return Err(RhetError::InvalidConfig(format!(
                "domain template '{}' unit '{}': unknown component kind '{}'",
                template.id, unit.id, unit.kind
            )));
        };
        let creates_local = matches!(unit.execution, Some(ExecutionBinding::Local(_)))
            || (unit.execution.is_none()
                && matches!(class.default_execution, ExecutionBinding::Local(_)));
        if creates_local {
            return Err(RhetError::InvalidConfig(format!(
                "domain template '{}' unit '{}': component-local scopes are not supported in H2 child domains",
                template.id, unit.id
            )));
        }
        let effective =
            ExecutionBinding::resolve(execution, unit.execution, class.default_execution);
        let unit_scope = if effective == ExecutionBinding::Passive {
            None
        } else {
            scope.as_ref().map(|_| scope_id)
        };
        unit_scopes.insert(id, unit_scope);
    }
    Ok((
        ScopePlan {
            scopes,
            domain_scopes,
            unit_scopes,
            warnings: Vec::new(),
        },
        scope,
    ))
}
