//! Generic option-table help rendering, quick-flag detection and argv
//! validation shared by the simulator frontends.

use crate::options_generated::{HelpSectionDef, OptDef, StaticSectionDef};

/// Option/help metadata for one frontend.
pub struct HelpTable<'a> {
    /// Binary name shown in usage hints and error messages.
    pub binary: &'a str,
    /// Accepted options (user and developer options).
    pub options: &'a [OptDef],
    /// Help section order and titles.
    pub help_sections: &'a [HelpSectionDef],
    /// Static (non-option) help sections.
    pub static_sections: &'a [StaticSectionDef],
    /// `Usage:` header lines.
    pub usage_lines: &'a [&'static str],
}

/// Options whose name or alias matches `name`.
pub fn find_option<'a>(options: &'a [OptDef], name: &str) -> Option<&'a OptDef> {
    options
        .iter()
        .find(|option| option.name == name || option.aliases.contains(&name))
}

/// Whether `arg` is an option that selects quick mode.
pub fn is_quick_flag(options: &[OptDef], arg: &str) -> bool {
    options
        .iter()
        .any(|option| option.selects_quick && (option.name == arg || option.aliases.contains(&arg)))
}

/// Reject unknown options and detect missing values before parsing.
pub fn validate_args(options: &[OptDef], args: &[String]) -> Result<(), String> {
    let mut skip_next = false;
    for arg in args.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--" {
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, _)) => (name, true),
            None => (arg.as_str(), false),
        };
        let Some(option) = find_option(options, name) else {
            return Err(format!("unknown option '{name}' (try --help)"));
        };
        if option.takes_value && !inline {
            skip_next = true;
        }
    }
    Ok(())
}

fn option_label(option: &OptDef) -> String {
    if option.arg.is_empty() {
        option.name.to_string()
    } else {
        format!("{} {}", option.name, option.arg)
    }
}

/// Render audience-aware `--help` / `--help-all` text for a frontend.
pub fn help_text(
    table: &HelpTable<'_>,
    include_dev: bool,
    topic: Option<&str>,
) -> Result<String, String> {
    let mut out = String::new();
    for line in table.usage_lines {
        out.push_str(line);
        out.push('\n');
    }
    let topic = topic.map(|value| value.trim().to_ascii_lowercase());
    let want_topic = topic.as_deref();
    let available_topics: Vec<&str> = table
        .help_sections
        .iter()
        .filter(|section| {
            table
                .options
                .iter()
                .any(|option| option.help_section == section.id)
        })
        .map(|section| section.id)
        .collect();
    if let Some(topic) = want_topic {
        if !available_topics.contains(&topic) {
            return Err(format!(
                "unknown help topic '{topic}' (available topics: {})",
                available_topics.join(", ")
            ));
        }
    }
    let mut shown = 0usize;
    for section in table.help_sections {
        if want_topic.is_some_and(|topic| section.id != topic) {
            continue;
        }
        let indexes: Vec<usize> = table
            .options
            .iter()
            .enumerate()
            .filter(|(_, option)| {
                option.help_section == section.id && (include_dev || option.audience == "user")
            })
            .map(|(index, _)| index)
            .collect();
        if indexes.is_empty() {
            continue;
        }
        let width = indexes
            .iter()
            .map(|index| option_label(&table.options[*index]).len())
            .max()
            .unwrap_or(0);
        out.push_str(section.title);
        out.push_str(":\n");
        for index in indexes {
            let option = &table.options[index];
            out.push_str(&format!(
                "  {:<width$}  {}\n",
                option_label(option),
                option.help
            ));
        }
        out.push('\n');
        shown += 1;
    }
    if want_topic.is_none() {
        for section in table.static_sections {
            if !include_dev && section.audience != "user" {
                continue;
            }
            out.push_str(section.title);
            out.push_str(":\n");
            for line in section.lines {
                out.push_str(line);
                out.push('\n');
            }
            out.push('\n');
            shown += 1;
        }
    }
    if shown == 0 {
        if let Some(topic) = want_topic {
            if include_dev {
                return Err(format!("help topic '{topic}' has no options"));
            }
            return Err(format!(
                "help topic '{topic}' has no user options; try --help-all {topic}"
            ));
        }
    }
    if want_topic.is_none() {
        if !include_dev {
            out.push_str(&format!(
                "Use '{} --help-all' to include developer options.\n",
                table.binary
            ));
        }
        out.push_str(&format!("Topics: {}\n", available_topics.join(", ")));
        out.push_str(&format!(
            "Use '{} --help <topic>' to show one section.\n",
            table.binary
        ));
    }
    Ok(out)
}

/// User help text (non-developer options only).
pub fn usage_text(table: &HelpTable<'_>) -> String {
    help_text(table, false, None).expect("user help exists")
}
