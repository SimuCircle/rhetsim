//! Domain clock and shared-device validation.

use super::*;

impl Validator {
    pub(super) fn check_domain_clock(&self, plan: &DomainPlan<'_>, report: &mut ValidationReport) {
        let Some(clock) = &plan.domain.clock else {
            return;
        };
        if plan.execution == ExecutionBinding::Passive {
            report.errors.push(format!(
                "domain '{}' is Passive and cannot declare a clock",
                plan.path.as_str()
            ));
        }
        if clock.ratio_num == 0 || clock.ratio_den == 0 {
            report.errors.push(format!(
                "domain '{}': clock ratio {} / {} must be non-zero",
                plan.path.as_str(),
                clock.ratio_num,
                clock.ratio_den
            ));
        }
        if clock.frequency_hz == Some(0) {
            report.errors.push(format!(
                "domain '{}': clock frequency_hz must be non-zero",
                plan.path.as_str()
            ));
        }
    }

    pub(super) fn check_shared_devices(
        plan: &DomainPlan<'_>,
        plans: &[DomainPlan<'_>],
        report: &mut ValidationReport,
    ) {
        let Some(shared) = &plan.domain.shared_devices else {
            return;
        };
        let label = plan.path.as_str();
        if plan.path.is_root() {
            report.errors.push(format!(
                "root domain '{label}' cannot declare shared_devices"
            ));
            return;
        }
        if shared.domain.is_empty() {
            report
                .errors
                .push(format!("domain '{label}': shared_devices.domain is empty"));
            return;
        }
        if matches!(plan.domain.execution, ExecutionBinding::Passive) {
            report.errors.push(format!(
                "domain '{label}' is Passive and cannot share devices"
            ));
        } else if !matches!(plan.domain.execution, ExecutionBinding::Local(_)) {
            report.errors.push(format!(
                "shared-device domain '{label}' requires execution = {{ local = \"...\" }}"
            ));
        }
        let Some(provider_path) = resolve_shared_provider_path(plan, plans, &shared.domain) else {
            report.errors.push(format!(
                "domain '{label}': shared_devices domain '{}' must be an ancestor domain",
                shared.domain
            ));
            return;
        };
        let Some(provider) = plans
            .iter()
            .find(|candidate| candidate.path == provider_path)
        else {
            return;
        };
        if provider.execution == ExecutionBinding::Passive {
            report.errors.push(format!(
                "domain '{label}': shared-device provider '{}' must not be Passive",
                provider_path.as_str()
            ));
        }
        let mem_buses = provider
            .domain
            .buses
            .iter()
            .filter(|bus| matches!(bus, BusDesc::Mem { .. }))
            .count();
        if mem_buses == 0 {
            report.errors.push(format!(
                "domain '{label}': shared-device provider '{}' must declare at least one memory bus",
                provider_path.as_str()
            ));
        }
    }
}
