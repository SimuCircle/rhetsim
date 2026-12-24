//! Manifest boundary report helpers shared by CLI inspect/listing output.

use rhetsim_manifest::ExternalDomainDesc;
use serde_json::{json, Value};

/// Stable endpoint scheme name for external-domain reports.
pub fn external_endpoint_scheme(endpoint: Option<&str>) -> &'static str {
    match endpoint.map(str::trim) {
        None => "inproc",
        Some("stdio") => "stdio",
        Some("inproc") => "inproc",
        Some(raw) if raw.starts_with("unix:") => "unix",
        Some(_) => "invalid",
    }
}

/// One-line external-domain detail summary for `inspect --list-boundaries`.
pub fn external_listing_summary(external: &ExternalDomainDesc) -> String {
    format!(
        "external(adapter={},endpoint={},command_args={},protocol={},windows={},irqs={})",
        external.adapter,
        external_endpoint_scheme(external.endpoint.as_deref()),
        external.command.as_ref().map(Vec::len).unwrap_or(0),
        external.protocol_version,
        external.windows.len(),
        external.irqs.len()
    )
}

/// JSON representation of an external-domain block for `inspect --json`.
pub fn external_report(external: &ExternalDomainDesc) -> Value {
    json!({
        "adapter": external.adapter,
        "endpoint_scheme": external_endpoint_scheme(external.endpoint.as_deref()),
        "endpoint": external.endpoint,
        "command": external.command,
        "protocol_version": external.protocol_version,
        "timeout_ms": external.timeout_ms.unwrap_or(5000),
        "windows": external
            .windows
            .iter()
            .map(|window| {
                json!({
                    "side": window.side.name(),
                    "base": window.base,
                    "size": window.size,
                    "target_base": window.target_base,
                })
            })
            .collect::<Vec<_>>(),
        "irqs": external
            .irqs
            .iter()
            .map(|irq| {
                json!({
                    "id": irq.id,
                    "line": irq.line,
                    "sink": irq.sink,
                    "kind": irq.kind,
                })
            })
            .collect::<Vec<_>>(),
    })
}
