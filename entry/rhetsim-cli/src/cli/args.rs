//! Table-driven CLI argument parsing.
//!
//! `options_generated::OPTIONS` (from options.toml) defines the names,
//! aliases and whether an option takes a value. `ParsedArgs` turns argv into
//! canonical-name occurrences; accessors keep the first-occurrence semantics
//! of the previous `parse_*` helpers while also accepting `--flag=value`.

use crate::options_generated::{self, OptDef};

#[derive(Debug, Clone)]
pub struct ParsedArgs {
    /// (canonical name, value); flags store `None`.
    entries: Vec<(&'static str, Option<String>)>,
    positionals: Vec<String>,
    /// Frontend binary name used in usage/error messages.
    program: String,
    /// Options accepted by this parse (the frontend option table).
    options: Vec<OptDef>,
    /// Whether any parsed option selects quick mode.
    quick: bool,
}

impl Default for ParsedArgs {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            positionals: Vec::new(),
            program: "rhetsim".to_string(),
            options: options_generated::OPTIONS.to_vec(),
            quick: false,
        }
    }
}

impl ParsedArgs {
    fn def(&self, name: &str) -> Option<&OptDef> {
        crate::cli::help::find_option(&self.options, name)
    }

    /// Frontend binary name used in usage and error messages.
    pub fn program(&self) -> &str {
        &self.program
    }

    /// Whether the command line selects quick mode.
    pub fn is_quick_mode(&self) -> bool {
        self.quick
    }

    /// Parse argv for the default user CLI, rejecting unknown options and
    /// missing values.
    pub fn parse(args: &[String]) -> Result<Self, String> {
        Self::parse_with(args, "rhetsim", options_generated::OPTIONS)
    }

    /// Parse argv against an explicit option table for a named frontend.
    pub fn parse_with(args: &[String], program: &str, options: &[OptDef]) -> Result<Self, String> {
        crate::cli::help::validate_args(options, args)?;
        let leading_quick = args
            .get(1)
            .is_some_and(|arg| crate::cli::help::is_quick_flag(options, arg));
        let mut saw_quick = false;
        let mut parsed = Self {
            entries: Vec::new(),
            positionals: Vec::new(),
            program: program.to_string(),
            options: options.to_vec(),
            quick: leading_quick,
        };
        let mut index = 1;
        while index < args.len() {
            let arg = &args[index];
            if arg == "--" {
                parsed.positionals.extend(args[index + 1..].iter().cloned());
                break;
            }
            if !arg.starts_with('-') || arg == "-" {
                parsed.positionals.push(arg.clone());
                index += 1;
                continue;
            }
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (arg.as_str(), None),
            };
            let option = crate::cli::help::find_option(options, name)
                .ok_or_else(|| format!("unknown option '{name}'"))?;
            let value = if option.takes_value {
                match inline {
                    Some(value) => Some(value),
                    None => {
                        index += 1;
                        Some(
                            args.get(index)
                                .cloned()
                                .ok_or_else(|| format!("{} requires a value", option.name))?,
                        )
                    }
                }
            } else {
                if inline.is_some() {
                    return Err(format!("{} does not take a value", option.name));
                }
                None
            };
            if option.selects_quick {
                saw_quick = true;
            }
            parsed.entries.push((option.name, value));
            index += 1;
        }
        if saw_quick && parsed.positionals.is_empty() {
            parsed.quick = true;
        }
        Ok(parsed)
    }

    pub fn positionals(&self) -> &[String] {
        &self.positionals
    }

    /// Whether the option appeared at least once.
    pub fn flag(&self, name: &str) -> bool {
        let Some(option) = self.def(name) else {
            return false;
        };
        self.entries.iter().any(|(key, _)| *key == option.name)
    }

    /// First value of `name` (first-occurrence semantics).
    pub fn str(&self, name: &str) -> Option<String> {
        let option = self.def(name)?;
        self.entries
            .iter()
            .find(|(key, _)| *key == option.name)
            .and_then(|(_, value)| value.clone())
    }

    /// Last value of `name` (last-occurrence semantics).
    pub fn str_last(&self, name: &str) -> Option<String> {
        let option = self.def(name)?;
        self.entries
            .iter()
            .rev()
            .find(|(key, _)| *key == option.name)
            .and_then(|(_, value)| value.clone())
    }

    /// Every canonical option that took a value, in occurrence order.
    pub fn valued(&self) -> Vec<(&'static str, String)> {
        self.entries
            .iter()
            .filter_map(|(name, value)| value.clone().map(|value| (*name, value)))
            .collect()
    }

    /// Every value of a repeatable option, in order.
    pub fn str_all(&self, name: &str) -> Vec<String> {
        let Some(option) = self.def(name) else {
            return Vec::new();
        };
        self.entries
            .iter()
            .filter(|(key, _)| *key == option.name)
            .filter_map(|(_, value)| value.clone())
            .collect()
    }

    /// First value parsed as an unsigned integer, or `default`.
    pub fn num(&self, name: &str, default: u64) -> u64 {
        self.str(name)
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    }

    /// First value parsed as an unsigned integer, or `default`; malformed
    /// values return a usage error instead of silently falling back.
    pub fn num_checked(&self, name: &str, default: u64) -> Result<u64, crate::cli::CliError> {
        match self.str(name) {
            None => Ok(default),
            Some(value) => self.parse_u64(name, &value),
        }
    }

    /// Optional unsigned integer value; malformed values return a usage error.
    pub fn opt_num_checked(&self, name: &str) -> Result<Option<u64>, crate::cli::CliError> {
        match self.str(name) {
            None => Ok(None),
            Some(value) => self.parse_u64(name, &value).map(Some),
        }
    }

    fn parse_u64(&self, name: &str, value: &str) -> Result<u64, crate::cli::CliError> {
        value.trim().parse::<u64>().map_err(|_| {
            crate::cli::CliError::usage(format!("invalid number '{value}' for {name}"))
        })
    }

    /// First value parsed as an address, returning a usage error for bad input.
    pub fn addr_checked(&self, name: &str, default: u64) -> Result<u64, crate::cli::CliError> {
        let Some(value) = self.str(name) else {
            return Ok(default);
        };
        parse_addr_value(&value).ok_or_else(|| {
            crate::cli::CliError::usage(format!("invalid address '{value}' for {name}"))
        })
    }
}

fn parse_addr_value(value: &str) -> Option<u64> {
    let value = value.trim();
    value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        .or_else(|| value.parse().ok())
}
