//! Checker option parsing and violation reporting helpers.

use rhetsim_core::checker::{Checker, CheckerMode, MemChecker};
use std::sync::Arc;
use tracing::{info, warn};

pub(crate) fn report_checker(checker: Option<&Arc<MemChecker>>) {
    let Some(checker) = checker else {
        return;
    };
    let violations = checker.violations();
    if violations.is_empty() {
        info!(target: "checker", "no access violations");
        return;
    }
    warn!(
        target: "checker",
        "{} access violation(s)",
        violations.len()
    );
    for violation in violations.iter().take(20) {
        warn!(target: "checker", "{violation}");
    }
    if violations.len() > 20 {
        warn!(
            target: "checker",
            "{} more violation(s) suppressed",
            violations.len() - 20
        );
    }
}

pub fn parse_checker(value: &str) -> Option<CheckerMode> {
    match value {
        "off" => Some(CheckerMode::Off),
        "warn" => Some(CheckerMode::Warn),
        "fail" => Some(CheckerMode::Fail),
        _ => None,
    }
}
