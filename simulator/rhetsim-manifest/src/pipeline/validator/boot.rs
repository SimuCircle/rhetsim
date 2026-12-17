//! Boot description and boot-sequence validation.

use super::*;

impl Validator {
    /// Validate one boot description without touching the filesystem.
    pub(super) fn check_boot_desc(
        &self,
        boot: &BootDesc,
        label: &str,
        report: &mut ValidationReport,
        warn_empty: bool,
    ) {
        for (field, value) in [
            ("firmware", &boot.firmware),
            ("kernel", &boot.kernel),
            ("initrd", &boot.initrd),
            ("dtb", &boot.dtb),
        ] {
            if value.as_deref().is_some_and(str::is_empty) {
                report
                    .errors
                    .push(format!("{label}: {field} path is empty"));
            }
        }
        if let Some(memory) = &boot.memory {
            if memory.size == 0 {
                report
                    .errors
                    .push(format!("{label}: memory.size must be greater than zero"));
            }
            if memory.base.checked_add(memory.size).is_none() {
                report
                    .errors
                    .push(format!("{label}: memory region overflows u64"));
            }
        }
        if boot
            .mode
            .as_deref()
            .is_some_and(|mode| mode.trim().is_empty())
        {
            report.errors.push(format!("{label}: mode is empty"));
        }
        if boot.kernel.is_none() {
            if boot.initrd.is_some() || boot.initrd_addr.is_some() {
                report
                    .warnings
                    .push(format!("{label}: initrd is declared without a kernel"));
            }
            if boot.append.is_some() {
                report
                    .warnings
                    .push(format!("{label}: append is declared without a kernel"));
            }
        }
        if warn_empty && boot.is_empty() {
            report
                .warnings
                .push(format!("{label}: boot description is empty"));
        }
    }

    /// Validate initial domain power, wake declarations and boot steps.
    pub(super) fn check_boot_sequence(
        &self,
        manifest: &ExpandedManifest,
        plans: &[DomainPlan<'_>],
        report: &mut ValidationReport,
    ) {
        for plan in plans {
            if plan.domain.always_on && plan.domain.initial_power == DomainPowerState::Off {
                report.errors.push(format!(
                    "domain '{}': always_on cannot start in state off",
                    plan.path.as_str()
                ));
            }
            if !matches!(
                plan.domain.initial_power,
                DomainPowerState::On | DomainPowerState::Off
            ) {
                report.errors.push(format!(
                    "domain '{}': initial_power must be on or off",
                    plan.path.as_str()
                ));
            }
            for source in &plan.domain.wake {
                match source.channel.as_deref() {
                    None => report.warnings.push(format!(
                        "domain '{}': empty wake source is a declaration only",
                        plan.path.as_str()
                    )),
                    Some(id) => match manifest.boundary(id) {
                        None => report.errors.push(format!(
                            "domain '{}': wake channel '{id}' does not exist",
                            plan.path.as_str()
                        )),
                        Some(boundary) if boundary.kind != BoundaryKind::Channel => {
                            report.errors.push(format!(
                                "domain '{}': wake source '{id}' is not a channel boundary",
                                plan.path.as_str()
                            ));
                        }
                        Some(_) => report.warnings.push(format!(
                            "domain '{}': wake channel '{id}' is a declaration in A5",
                            plan.path.as_str()
                        )),
                    },
                }
            }
        }

        let root_initial = manifest
            .root()
            .map(|root| root.initial_power)
            .unwrap_or(DomainPowerState::On);
        if let Some(boot) = manifest.root_boot() {
            Self::check_sequence_steps(manifest, plans, &boot.sequence, "root", report);
            if root_initial == DomainPowerState::Off
                && !boot
                    .sequence
                    .iter()
                    .any(|step| matches!(step, BootStep::Release { domain } if domain == "root"))
            {
                report.errors.push(
                    "root domain starts Off but the boot sequence never releases it".to_string(),
                );
            }
        } else if root_initial == DomainPowerState::Off {
            report.errors.push(
                "root domain starts Off but declares no boot sequence to release it".to_string(),
            );
        }

        for plan in plans {
            let Some(boot) = &plan.domain.boot else {
                continue;
            };
            if boot.sequence.is_empty() || plan.path.is_root() {
                continue;
            }
            report.warnings.push(format!(
                "domain '{}': boot sequence is validated but only the root sequence is executed",
                plan.path.as_str()
            ));
            Self::check_sequence_steps(manifest, plans, &boot.sequence, plan.path.as_str(), report);
        }
    }

    pub(super) fn check_sequence_steps(
        manifest: &ExpandedManifest,
        plans: &[DomainPlan<'_>],
        steps: &[BootStep],
        label: &str,
        report: &mut ValidationReport,
    ) {
        for (index, step) in steps.iter().enumerate() {
            let step_label = format!("{label} boot step {index}");
            let domain = match step {
                BootStep::PowerOn { domain }
                | BootStep::PowerOff { domain }
                | BootStep::Reset { domain }
                | BootStep::LoadFirmware { domain }
                | BootStep::Release { domain } => domain,
                BootStep::WaitReady { domain, .. } => domain,
                BootStep::Delay { .. } => continue,
            };
            let Some(plan) = plans.iter().find(|plan| plan.domain.id == *domain) else {
                report
                    .errors
                    .push(format!("{step_label}: unknown target domain '{domain}'"));
                continue;
            };
            let BootStep::WaitReady {
                boundary: boundary_id,
                side,
                register,
                timeout_steps,
                ..
            } = step
            else {
                continue;
            };
            if *timeout_steps == 0 {
                report
                    .errors
                    .push(format!("{step_label}: timeout_steps must be non-zero"));
            }
            if *register >= 8 {
                report.errors.push(format!(
                    "{step_label}: register {register} is outside the channel DATA window 0..8"
                ));
            }
            let Some(boundary) = manifest.boundary(boundary_id) else {
                report.errors.push(format!(
                    "{step_label}: wait_ready boundary '{boundary_id}' does not exist"
                ));
                continue;
            };
            if boundary.kind != BoundaryKind::Channel {
                report.errors.push(format!(
                    "{step_label}: wait_ready requires a channel boundary, '{}' is {}",
                    boundary.id,
                    boundary.kind.name()
                ));
                continue;
            }
            if boundary.declarative {
                report.errors.push(format!(
                    "{step_label}: wait_ready cannot poll declarative channel '{}'",
                    boundary.id
                ));
                continue;
            }
            let Some(side_desc) = boundary.sides.get(side.index()) else {
                report.errors.push(format!(
                    "{step_label}: boundary '{}' has no side {}",
                    boundary.id,
                    side.name()
                ));
                continue;
            };
            if side_desc.domain != plan.domain.id {
                report.errors.push(format!(
                    "{step_label}: boundary '{}' side {} belongs to domain '{}', not '{}'",
                    boundary.id,
                    side.name(),
                    side_desc.domain,
                    domain
                ));
            }
        }
    }
}
