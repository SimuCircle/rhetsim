//! Developer `ip` subcommands for the local IP library.

use crate::cli::args::ParsedArgs;
use crate::cli::{runtime_error, usage_error, Binary, CliError};
use crate::subcommands::{reject_inspection_flags, reject_run_only_flags};
use rhetsim_ip::IpLibrary;
use serde_json::json;
use std::path::Path;

fn print_json(value: &serde_json::Value) -> Result<(), CliError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| runtime_error(format!("serialize JSON: {error}")))?;
    println!("{text}");
    Ok(())
}

fn action_arg<'a>(
    parsed: &'a ParsedArgs,
    action: &str,
    binary: Binary,
) -> Result<&'a str, CliError> {
    let positionals = parsed.positionals();
    debug_assert_eq!(positionals.first().map(String::as_str), Some("ip"));
    let Some(arg) = positionals.get(2) else {
        return Err(usage_error(format!(
            "missing argument for ip {action} (usage: {} ip {action} <argument>)",
            binary.key()
        )));
    };
    if let Some(extra) = positionals.get(3) {
        return Err(usage_error(format!(
            "unexpected argument '{extra}' for ip {action}"
        )));
    }
    Ok(arg)
}

/// `rhetsim ip install <dir> | ip list | ip remove <name[@version]>`.
pub(crate) fn ip_command(parsed: &ParsedArgs, binary: Binary) -> Result<(), CliError> {
    let positionals = parsed.positionals();
    debug_assert_eq!(positionals.first().map(String::as_str), Some("ip"));
    let Some(action) = positionals.get(1) else {
        return Err(usage_error(format!(
            "missing ip command (expected install, remove or list; usage: {} ip <install|remove|list>)",
            binary.key()
        )));
    };
    if matches!(action.as_str(), "load" | "unload") {
        return Err(usage_error(format!(
            "ip {action} runs in the developer monitor; use --ip <name[@version]> to preload a package at startup"
        )));
    }
    if !matches!(action.as_str(), "install" | "remove" | "list") {
        return Err(usage_error(format!(
            "unknown ip command '{action}' (expected install, remove or list)"
        )));
    }
    reject_run_only_flags(parsed, &format!("ip {action}"))?;
    reject_inspection_flags(parsed, &format!("ip {action}"))?;
    let json = parsed.flag("--json");
    let library = IpLibrary::open_default().map_err(|error| runtime_error(error.to_string()))?;
    match action.as_str() {
        "install" => {
            let source = action_arg(parsed, "install", binary)?;
            let outcome = library
                .install(Path::new(source))
                .map_err(|error| runtime_error(error.to_string()))?;
            if json {
                let value = json!({
                    "library": library.root().display().to_string(),
                    "package": outcome.package,
                    "already_installed": outcome.already_installed,
                });
                print_json(&value)?;
            } else if outcome.already_installed {
                println!(
                    "already installed {}@{} ({})",
                    outcome.package.name, outcome.package.version, outcome.package.digest
                );
            } else {
                println!(
                    "installed {}@{} ({})",
                    outcome.package.name, outcome.package.version, outcome.package.digest
                );
            }
        }
        "remove" => {
            let spec = action_arg(parsed, "remove", binary)?;
            let record = library
                .remove(spec)
                .map_err(|error| runtime_error(error.to_string()))?;
            if json {
                let value = json!({
                    "library": library.root().display().to_string(),
                    "removed": record,
                });
                print_json(&value)?;
            } else {
                println!(
                    "removed {}@{} ({})",
                    record.name, record.version, record.digest
                );
            }
        }
        "list" => {
            if let Some(extra) = positionals.get(2) {
                return Err(usage_error(format!(
                    "unexpected argument '{extra}' for ip list"
                )));
            }
            let records = library
                .list()
                .map_err(|error| runtime_error(error.to_string()))?;
            if json {
                let value = library
                    .list_output()
                    .map_err(|error| runtime_error(error.to_string()))?;
                print_json(&value)?;
            } else if records.is_empty() {
                println!("no IP packages installed in {}", library.root().display());
            } else {
                for record in records {
                    let classes: Vec<String> = record
                        .classes
                        .iter()
                        .map(|class| class.kind.clone())
                        .collect();
                    println!(
                        "{}@{} digest={} license={} source={} classes={}",
                        record.name,
                        record.version,
                        record.digest,
                        record.license,
                        record.source,
                        classes.join(",")
                    );
                }
            }
        }
        _ => unreachable!("ip action validated above"),
    }
    Ok(())
}
