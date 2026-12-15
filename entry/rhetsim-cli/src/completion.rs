//! Shell completion generation from the shared option metadata.

use crate::cli::Binary;
use crate::options_generated;
use std::path::Path;

const SUBCOMMANDS: &[&str] = &[
    "run",
    "inspect",
    "validate",
    "evidence",
    "completion",
    "component",
    "conformance",
    "ip",
];

fn program_name() -> String {
    std::env::args()
        .next()
        .and_then(|arg| {
            Path::new(&arg)
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "rhetsim".to_string())
}

fn option_words(binary: Binary) -> Vec<String> {
    let mut words = Vec::new();
    for option in options_generated::OPTIONS {
        if !options_generated::option_applies(option, binary.key()) || option.audience != "user" {
            continue;
        }
        words.push(option.name.to_string());
        for alias in option.aliases {
            words.push((*alias).to_string());
        }
    }
    words
}

fn machine_words() -> Vec<String> {
    let registry = rhetsim_control::providers::default_registry();
    let mut words = Vec::new();
    for provider in registry.providers() {
        words.push(provider.name().to_string());
        for alias in provider.aliases() {
            words.push((*alias).to_string());
        }
    }
    words.sort();
    words.dedup();
    words
}

fn bash_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn escaped_shell_name(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn bash_script(program: &str, binary: Binary) -> String {
    let function = format!("_{}_completions", escaped_shell_name(program));
    let commands = SUBCOMMANDS.join(" ");
    let options = option_words(binary).join(" ");
    let machines = machine_words().join(" ");
    format!(
        r#"# bash completion for {program}
{function}() {{
    local cur prev
    cur="${{COMP_WORDS[COMP_CWORD]}}"
    prev="${{COMP_WORDS[COMP_CWORD-1]}}"
    local commands={commands_q}
    local options={options_q}
    if [ "$COMP_CWORD" -eq 1 ]; then
        COMPREPLY=( $(compgen -W "$commands $options" -- "$cur") )
        return 0
    fi
    case "$prev" in
        -machine|--machine)
            COMPREPLY=( $(compgen -W {machines_q} -- "$cur") )
            return 0
            ;;
        --monitor)
            COMPREPLY=( $(compgen -W "stdio" -- "$cur") )
            return 0
            ;;
        completion)
            COMPREPLY=( $(compgen -W "bash zsh fish" -- "$cur") )
            return 0
            ;;
        evidence)
            COMPREPLY=( $(compgen -W "show" -- "$cur") )
            return 0
            ;;
        component)
            COMPREPLY=( $(compgen -W "new" -- "$cur") )
            return 0
            ;;
        ip)
            COMPREPLY=( $(compgen -W "install remove list" -- "$cur") )
            return 0
            ;;
    esac
    if [[ "$cur" == -* ]]; then
        COMPREPLY=( $(compgen -W "$options" -- "$cur") )
    fi
}}
complete -o default -F {function} {program}
"#,
        commands_q = bash_quote(&commands),
        options_q = bash_quote(&options),
        machines_q = bash_quote(&machines),
    )
}

fn zsh_script(program: &str, binary: Binary) -> String {
    let function = format!("_{}", escaped_shell_name(program));
    let commands = SUBCOMMANDS.join(" ");
    let options = option_words(binary).join(" ");
    let machines = machine_words().join(" ");
    format!(
        r#"#compdef {program}
{function}() {{
    local -a commands options machines
    commands=({commands})
    options=({options})
    machines=({machines})
    if (( CURRENT == 2 )); then
        compadd -- $commands $options
        return
    fi
    case $words[2] in
        completion)
            compadd -- bash zsh fish
            ;;
        evidence)
            compadd -- show
            ;;
        component)
            compadd -- new
            ;;
        ip)
            compadd -- install remove list
            ;;
        *)
            if [[ ${{words[CURRENT-1]}} == "-machine" || ${{words[CURRENT-1]}} == "--machine" ]]; then
                compadd -- $machines
            elif [[ ${{words[CURRENT-1]}} == "--monitor" ]]; then
                compadd -- stdio
            else
                compadd -- $options
            fi
            ;;
    esac
}}
compdef {function} {program}
"#,
        commands = commands,
        options = options,
        machines = machines,
    )
}

fn fish_script(program: &str, binary: Binary) -> String {
    let mut out = String::new();
    out.push_str(&format!("# fish completion for {program}\n"));
    let program = fish_quote(program);
    out.push_str(&format!("complete -c {} -f\n", program));
    for (command, description) in [
        ("run", "Run a scenario or manifest"),
        (
            "inspect",
            "Inspect domains, boundaries, power and boot plan",
        ),
        ("validate", "Validate a manifest or scenario"),
        ("evidence", "Show and verify an evidence bundle"),
        ("completion", "Generate shell completion"),
        ("component", "Component authoring commands"),
        ("conformance", "Run a component crate conformance test"),
        ("ip", "Local IP library management"),
    ] {
        out.push_str(&format!(
            "complete -c {} -n '__fish_use_subcommand' -a {} -d {}\n",
            program,
            fish_quote(command),
            fish_quote(description)
        ));
    }
    for (command, words) in [
        ("completion", "bash zsh fish"),
        ("evidence", "show"),
        ("component", "new"),
        ("ip", "install remove list"),
    ] {
        out.push_str(&format!(
            "complete -c {} -n '__fish_seen_subcommand_from {}' -a {}\n",
            program,
            command,
            fish_quote(words)
        ));
    }
    for option in options_generated::OPTIONS {
        if !options_generated::option_applies(option, binary.key()) || option.audience != "user" {
            continue;
        }
        out.push_str(&format!(
            "complete -c {} -a {} -d {}\n",
            program,
            fish_quote(option.name),
            fish_quote(option.help)
        ));
        for alias in option.aliases {
            out.push_str(&format!(
                "complete -c {} -a {} -d {}\n",
                program,
                fish_quote(alias),
                fish_quote(option.help)
            ));
        }
    }
    out
}

/// Generate the completion script for `shell`.
pub(crate) fn script(shell: &str, binary: Binary) -> Result<String, String> {
    let program = program_name();
    match shell {
        "bash" => Ok(bash_script(&program, binary)),
        "zsh" => Ok(zsh_script(&program, binary)),
        "fish" => Ok(fish_script(&program, binary)),
        other => Err(format!(
            "unsupported completion shell '{other}' (expected bash, zsh or fish)"
        )),
    }
}
