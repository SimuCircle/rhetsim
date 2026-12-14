//! Generate the rhetsim-cli option table, help text and version metadata
//! from options.toml.
//!
//! options.toml is the single source of truth for option names, aliases,
//! argument kinds, audience, help sections, mode selection and help text.
//! This build script generates the OPTIONS table, audience-aware `--help` /
//! `--help-all` text, `--version` metadata, quick-mode detection,
//! unknown-option checks and the alias map used by ParsedArgs.

use std::collections::HashSet;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn string(value: &toml::Value, key: &str, default: &str) -> String {
    value
        .get(key)
        .and_then(toml::Value::as_str)
        .unwrap_or(default)
        .to_string()
}

fn bool(value: &toml::Value, key: &str) -> bool {
    value
        .get(key)
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
}

fn strings(value: &toml::Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(toml::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Escape a string for a Rust literal.
fn rust_str(value: &str) -> String {
    format!("{value:?}")
}

fn env_nonempty(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn git_output(manifest: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(manifest)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_string())
}

fn git_metadata_rerun(manifest: &Path) {
    let mut paths = Vec::new();
    if let Some(value) = git_output(manifest, &["rev-parse", "--git-path", "HEAD"]) {
        paths.push(value);
    }
    if let Some(branch) = git_output(manifest, &["rev-parse", "--symbolic-full-name", "HEAD"]) {
        if branch.starts_with("refs/") {
            if let Some(value) = git_output(manifest, &["rev-parse", "--git-path", &branch]) {
                paths.push(value);
            }
        }
    }
    for value in paths {
        let path = Path::new(&value);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            manifest.join(path)
        };
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

fn git_commit(manifest: &Path) -> Option<String> {
    let commit = git_output(manifest, &["rev-parse", "HEAD"])?;
    (!commit.is_empty()).then_some(commit)
}

/// Find a dev-platform lock file in an ancestor directory and return its
/// rhetsim pin. Standalone checkouts have no lock file and fall back to
/// `RHETSIM_SIMULATOR_PIN` / `unknown`.
fn platform_pin(manifest: &Path) -> Option<String> {
    for ancestor in manifest.ancestors() {
        let candidate = ancestor.join("env").join("versions.toml");
        if !candidate.is_file() {
            continue;
        }
        let source = fs::read_to_string(&candidate).ok()?;
        let doc: toml::Value = toml::from_str(&source).ok()?;
        let pin = doc
            .get("components")?
            .get("rhetsim")?
            .get("ref")?
            .as_str()?
            .trim();
        if !pin.is_empty() {
            println!("cargo:rerun-if-changed={}", candidate.display());
            return Some(pin.to_string());
        }
    }
    None
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let options_path = manifest.join("options.toml");
    println!("cargo:rerun-if-changed={}", options_path.display());
    for name in [
        "RHETSIM_BUILD_VERSION",
        "RHETSIM_BUILD_COMMIT",
        "RHETSIM_SIMULATOR_PIN",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let source = fs::read_to_string(&options_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", options_path.display()));
    let doc: toml::Value = toml::from_str(&source)
        .unwrap_or_else(|error| panic!("parse {}: {error}", options_path.display()));

    let options = doc
        .get("option")
        .and_then(toml::Value::as_array)
        .expect("options.toml needs [[option]] entries");
    let usage = strings(&doc["usage"], "lines");
    let help_sections = doc
        .get("help_section")
        .and_then(toml::Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        !help_sections.is_empty(),
        "options.toml needs [[help_section]] entries"
    );
    let static_sections = doc
        .get("static_section")
        .and_then(toml::Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut section_ids = HashSet::new();
    for section in &help_sections {
        let id = string(section, "id", "");
        assert!(!id.is_empty(), "help_section without an id");
        assert!(
            section_ids.insert(id.clone()),
            "duplicate help_section id {id}"
        );
        assert!(
            !string(section, "title", "").is_empty(),
            "help_section {id} without a title"
        );
    }

    if env_nonempty("RHETSIM_BUILD_COMMIT").is_none() {
        git_metadata_rerun(&manifest);
    }
    let version = env_nonempty("RHETSIM_BUILD_VERSION")
        .or_else(|| env::var("CARGO_PKG_VERSION").ok())
        .unwrap_or_else(|| "unknown".to_string());
    let commit = env_nonempty("RHETSIM_BUILD_COMMIT")
        .or_else(|| git_commit(&manifest))
        .unwrap_or_else(|| "unknown".to_string());
    let pin = env_nonempty("RHETSIM_SIMULATOR_PIN")
        .or_else(|| platform_pin(&manifest))
        .unwrap_or_else(|| "unknown".to_string());

    let mut seen = HashSet::new();
    let mut out = String::new();
    out.push_str("// @generated from options.toml; do not edit.\n");
    out.push_str("pub struct OptDef {\n");
    out.push_str("    pub name: &'static str,\n");
    out.push_str("    pub aliases: &'static [&'static str],\n");
    out.push_str("    pub arg: &'static str,\n");
    out.push_str("    pub takes_value: bool,\n");
    out.push_str("    pub selects_quick: bool,\n");
    out.push_str("    pub audience: &'static str,\n");
    out.push_str("    pub help: &'static str,\n");
    out.push_str("    pub help_section: &'static str,\n");
    out.push_str("}\n\n");
    out.push_str("pub struct HelpSectionDef {\n");
    out.push_str("    pub id: &'static str,\n");
    out.push_str("    pub title: &'static str,\n");
    out.push_str("}\n\n");
    out.push_str("pub struct StaticSectionDef {\n");
    out.push_str("    pub audience: &'static str,\n");
    out.push_str("    pub title: &'static str,\n");
    out.push_str("    pub lines: &'static [&'static str],\n");
    out.push_str("}\n\n");
    writeln!(out, "pub const VERSION: &str = {};", rust_str(&version)).unwrap();
    writeln!(out, "pub const BUILD_COMMIT: &str = {};", rust_str(&commit)).unwrap();
    writeln!(out, "pub const SIMULATOR_PIN: &str = {};", rust_str(&pin)).unwrap();
    out.push('\n');
    out.push_str("pub const HELP_SECTIONS: &[HelpSectionDef] = &[\n");
    for section in &help_sections {
        writeln!(
            out,
            "    HelpSectionDef {{ id: {}, title: {} }},",
            rust_str(&string(section, "id", "")),
            rust_str(&string(section, "title", "")),
        )
        .unwrap();
    }
    out.push_str("];\n\n");
    out.push_str("pub const OPTIONS: &[OptDef] = &[\n");
    for option in options {
        let name = string(option, "name", "");
        assert!(!name.is_empty(), "option without a name");
        for alias in strings(option, "aliases") {
            assert!(
                seen.insert(alias.clone()),
                "duplicate option name or alias {alias}"
            );
        }
        assert!(seen.insert(name.clone()), "duplicate option name {name}");
        let aliases = strings(option, "aliases");
        let aliases = aliases
            .iter()
            .map(|alias| rust_str(alias))
            .collect::<Vec<_>>()
            .join(", ");
        let arg = string(option, "arg", "");
        let help = string(option, "help", "");
        assert!(!help.is_empty(), "option {name} needs help text");
        let owner = string(option, "help_section", "");
        assert!(
            section_ids.contains(&owner),
            "option {name} references unknown help_section {owner:?}"
        );
        let audience = string(option, "audience", "");
        assert!(
            audience == "user" || audience == "dev",
            "option {name} needs audience = \"user\" or \"dev\""
        );
        writeln!(
            out,
            "    OptDef {{ name: {}, aliases: &[{}], arg: {}, takes_value: {}, \
             selects_quick: {}, audience: {}, help: {}, help_section: {} }},",
            rust_str(&name),
            aliases,
            rust_str(&arg),
            !arg.is_empty(),
            bool(option, "selects_quick"),
            rust_str(&audience),
            rust_str(&help),
            rust_str(&owner),
        )
        .unwrap();
    }
    out.push_str("];\n\n");
    out.push_str("pub const STATIC_SECTIONS: &[StaticSectionDef] = &[\n");
    for section in &static_sections {
        let audience = string(section, "audience", "user");
        assert!(
            audience == "user" || audience == "dev",
            "static_section needs audience = \"user\" or \"dev\""
        );
        let title = string(section, "title", "");
        assert!(!title.is_empty(), "static_section without a title");
        let lines = strings(section, "lines");
        let lines = lines
            .iter()
            .map(|line| rust_str(line))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            out,
            "    StaticSectionDef {{ audience: {}, title: {}, lines: &[{}] }},",
            rust_str(&audience),
            rust_str(&title),
            lines,
        )
        .unwrap();
    }
    out.push_str("];\n\n");

    out.push_str("pub const USAGE_LINES: &[&str] = &[");
    for (index, line) in usage.iter().enumerate() {
        if index == 0 {
            out.push('\n');
        }
        writeln!(out, "    {},", rust_str(line)).unwrap();
    }
    out.push_str("];\n\n");

    out.push_str(
        "pub fn version_text() -> String {\n\
         \x20   format!(\n\
         \x20       \"rhetsim-cli {}\\nbuild commit: {}\\nsimulator pin: {}\\n\",\n\
         \x20       VERSION, BUILD_COMMIT, SIMULATOR_PIN\n\
         \x20   )\n\
         }\n\n\
         pub fn usage_text() -> String {\n\
         \x20   help_text(false, None).expect(\"user help exists\")\n\
         }\n\n\
         pub fn print_usage() {\n\
         \x20   eprint!(\"{}\", usage_text());\n\
         }\n\n",
    );

    out.push_str(
        "fn option_label(option: &OptDef) -> String {\n\
         \x20   if option.arg.is_empty() {\n\
         \x20       option.name.to_string()\n\
         \x20   } else {\n\
         \x20       format!(\"{} {}\", option.name, option.arg)\n\
         \x20   }\n\
         }\n\n\
         fn find_option(name: &str) -> Option<&'static OptDef> {\n\
         \x20   OPTIONS\n\
         \x20       .iter()\n\
         \x20       .find(|option| option.name == name || option.aliases.contains(&name))\n\
         }\n\n\
         pub fn help_text(include_dev: bool, topic: Option<&str>) -> Result<String, String> {\n\
         \x20   let mut out = String::new();\n\
         \x20   for line in USAGE_LINES {\n\
         \x20       out.push_str(line);\n\
         \x20       out.push('\\n');\n\
         \x20   }\n\
         \x20   let topic = topic.map(|value| value.trim().to_ascii_lowercase());\n\
         \x20   let want_topic = topic.as_deref();\n\
         \x20   if let Some(topic) = want_topic {\n\
         \x20       if !HELP_SECTIONS.iter().any(|section| section.id == topic) {\n\
         \x20           let topics = HELP_SECTIONS\n\
         \x20               .iter()\n\
         \x20               .map(|section| section.id)\n\
         \x20               .collect::<Vec<_>>()\n\
         \x20               .join(\", \");\n\
         \x20           return Err(format!(\n\
         \x20               \"unknown help topic '{topic}' (available topics: {topics})\"\n\
         \x20           ));\n\
         \x20       }\n\
         \x20   }\n\
         \x20   let mut shown = 0usize;\n\
         \x20   for section in HELP_SECTIONS {\n\
         \x20       if want_topic.is_some_and(|topic| section.id != topic) {\n\
         \x20           continue;\n\
         \x20       }\n\
         \x20       let indexes: Vec<usize> = OPTIONS\n\
         \x20           .iter()\n\
         \x20           .enumerate()\n\
         \x20           .filter(|(_, option)| {\n\
         \x20               option.help_section == section.id\n\
         \x20                   && (include_dev || option.audience == \"user\")\n\
         \x20           })\n\
         \x20           .map(|(index, _)| index)\n\
         \x20           .collect();\n\
         \x20       if indexes.is_empty() {\n\
         \x20           continue;\n\
         \x20       }\n\
         \x20       let width = indexes\n\
         \x20           .iter()\n\
         \x20           .map(|index| option_label(&OPTIONS[*index]).len())\n\
         \x20           .max()\n\
         \x20           .unwrap_or(0);\n\
         \x20       out.push_str(section.title);\n\
         \x20       out.push_str(\":\\n\");\n\
         \x20       for index in indexes {\n\
         \x20           let option = &OPTIONS[index];\n\
         \x20           out.push_str(&format!(\n\
         \x20               \"  {:<width$}  {}\\n\",\n\
         \x20               option_label(option),\n\
         \x20               option.help\n\
         \x20           ));\n\
         \x20       }\n\
         \x20       out.push('\\n');\n\
         \x20       shown += 1;\n\
         \x20   }\n\
         \x20   if want_topic.is_none() {\n\
         \x20       for section in STATIC_SECTIONS {\n\
         \x20           if !include_dev && section.audience != \"user\" {\n\
         \x20               continue;\n\
         \x20           }\n\
         \x20           out.push_str(section.title);\n\
         \x20           out.push_str(\":\\n\");\n\
         \x20           for line in section.lines {\n\
         \x20               out.push_str(line);\n\
         \x20               out.push('\\n');\n\
         \x20           }\n\
         \x20           out.push('\\n');\n\
         \x20           shown += 1;\n\
         \x20       }\n\
         \x20   }\n\
         \x20   if shown == 0 {\n\
         \x20       if let Some(topic) = want_topic {\n\
         \x20           if include_dev {\n\
         \x20               return Err(format!(\"help topic '{topic}' has no options\"));\n\
         \x20           }\n\
         \x20           return Err(format!(\n\
         \x20               \"help topic '{topic}' has no user options; try --help-all {topic}\"\n\
         \x20           ));\n\
         \x20       }\n\
         \x20   }\n\
         \x20   if want_topic.is_none() {\n\
         \x20       if !include_dev {\n\
         \x20           out.push_str(\"Use 'rhetsim-cli --help-all' to include developer options.\\n\");\n\
         \x20       }\n\
         \x20       let topics = HELP_SECTIONS\n\
         \x20           .iter()\n\
         \x20           .map(|section| section.id)\n\
         \x20           .collect::<Vec<_>>()\n\
         \x20           .join(\", \");\n\
         \x20       out.push_str(&format!(\"Topics: {topics}\\n\"));\n\
         \x20       out.push_str(\"Use 'rhetsim-cli --help <topic>' to show one section.\\n\");\n\
         \x20   }\n\
         \x20   Ok(out)\n\
         }\n\n\
         pub fn is_quick_flag(arg: &str) -> bool {\n\
         \x20   OPTIONS\n\
         \x20       .iter()\n\
         \x20       .any(|option| option.selects_quick && (option.name == arg || option.aliases.contains(&arg)))\n\
         }\n\n\
         pub fn validate_args(args: &[String]) -> Result<(), String> {\n\
         \x20   let mut skip_next = false;\n\
         \x20   for arg in args.iter().skip(1) {\n\
         \x20       if skip_next {\n\
         \x20           skip_next = false;\n\
         \x20           continue;\n\
         \x20       }\n\
         \x20       if arg == \"--\" {\n\
         \x20           break;\n\
         \x20       }\n\
         \x20       if !arg.starts_with('-') || arg == \"-\" {\n\
         \x20           continue;\n\
         \x20       }\n\
         \x20       let (name, inline) = match arg.split_once('=') {\n\
         \x20           Some((name, _)) => (name, true),\n\
         \x20           None => (arg.as_str(), false),\n\
         \x20       };\n\
         \x20       let Some(option) = find_option(name) else {\n\
         \x20           return Err(format!(\"unknown option '{name}' (try --help)\"));\n\
         \x20       };\n\
         \x20       if option.takes_value && !inline {\n\
         \x20           skip_next = true;\n\
         \x20       }\n\
         \x20   }\n\
         \x20   Ok(())\n\
         }\n",
    );

    let out_path = PathBuf::from(env::var("OUT_DIR").unwrap()).join("options_generated.rs");
    fs::write(&out_path, out).unwrap();
}
