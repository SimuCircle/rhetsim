//! CLI-UX P2.A — user CLI option boundary tests.
//!
//! Test-driver flags live on `rhetsim-test` only; `rhetsim-cli` must reject
//! them immediately and must not advertise them in help.

#[path = "../support/mod.rs"]
mod support;
use std::process::{Command, Output};

fn run_cli(args: &[&str]) -> Output {
    Command::new(support::cli_bin())
        .args(args)
        .output()
        .expect("run rhetsim-cli")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn test_only_options() -> Vec<String> {
    let options: toml::Value = toml::from_str(include_str!("../../entry/rhetsim-cli/options.toml"))
        .expect("parse options.toml");
    options
        .get("option")
        .and_then(toml::Value::as_array)
        .expect("option entries")
        .iter()
        .filter(|option| option.get("binary").and_then(toml::Value::as_str) == Some("rhetsim-test"))
        .filter_map(|option| option.get("name").and_then(toml::Value::as_str))
        .map(str::to_string)
        .collect()
}

#[test]
fn cli_help_all_hides_test_driver_options_and_topic() {
    let user = run_cli(&["--help"]);
    assert_eq!(user.status.code(), Some(0), "{}", stderr(&user));
    let user_text = stdout(&user);
    assert!(!user_text.contains("Test hooks:"), "{user_text}");
    assert!(!user_text.contains("--dump-mem"), "{user_text}");

    let all = run_cli(&["--help-all"]);
    assert_eq!(all.status.code(), Some(0), "{}", stderr(&all));
    let all_text = stdout(&all);
    for needle in [
        "Manifest inspection:",
        "--print-expanded",
        "--print-boot-plan",
        "--list-domains",
        "--dev-monitor",
        "Topics: general, boot, devices, debug, fidelity, k230, x86, inspection",
    ] {
        assert!(all_text.contains(needle), "help-all missing {needle:?}");
    }
    for hidden in [
        "Test hooks:",
        "--dump-mem",
        "--child-stop-marker",
        "--child-uart-input-at",
        "--k230-media-frames",
        "--k230-perf-report",
        "--no-init-early-stop",
        "--report-json",
        "--report-md",
        "--replay <evidence.json>",
    ] {
        assert!(!all_text.contains(hidden), "CLI help-all leaked {hidden:?}");
    }

    for args in [&["--help", "test"][..], &["--help-all", "test"][..]] {
        let output = run_cli(args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            stderr(&output)
        );
        assert!(output.stdout.is_empty(), "{args:?} wrote stdout");
        let error = stderr(&output);
        assert!(error.contains("unknown help topic 'test'"), "{error}");
        assert!(!error.contains("test,"), "{error}");
    }

    let inspection_user = run_cli(&["--help", "inspection"]);
    assert_eq!(
        inspection_user.status.code(),
        Some(2),
        "{}",
        stderr(&inspection_user)
    );
    assert!(
        stderr(&inspection_user).contains("no user options"),
        "{}",
        stderr(&inspection_user)
    );
    let inspection_dev = run_cli(&["--help-all", "inspection"]);
    assert_eq!(
        inspection_dev.status.code(),
        Some(0),
        "{}",
        stderr(&inspection_dev)
    );
    assert!(stdout(&inspection_dev).contains("--print-expanded"));
}

#[test]
fn cli_rejects_every_test_driver_flag() {
    let options = test_only_options();
    assert!(!options.is_empty(), "options.toml has no test-only flags");
    for name in &options {
        let output = run_cli(&["--batch", name]);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{name}: expected exit 2, got {} (stdout={:?}, stderr={:?})",
            output.status.code().unwrap_or(-1),
            stdout(&output),
            stderr(&output)
        );
        assert!(output.stdout.is_empty(), "{name}: wrote stdout");
        let error = stderr(&output);
        assert!(
            error.starts_with("rhetsim-cli: error:"),
            "{name}: missing CLI error prefix: {error}"
        );
        assert!(
            error.contains(&format!("unknown option '{name}'")),
            "{name}: wrong error: {error}"
        );
    }
}

#[test]
fn cli_help_all_lists_every_cli_option_but_no_test_option() {
    let options: toml::Value = toml::from_str(include_str!("../../entry/rhetsim-cli/options.toml"))
        .expect("parse options.toml");
    let entries = options
        .get("option")
        .and_then(toml::Value::as_array)
        .expect("option entries");
    let all = run_cli(&["--help-all"]);
    assert_eq!(all.status.code(), Some(0), "{}", stderr(&all));
    let text = stdout(&all);
    for option in entries {
        let name = option
            .get("name")
            .and_then(toml::Value::as_str)
            .expect("option name");
        let binary = option
            .get("binary")
            .and_then(toml::Value::as_str)
            .unwrap_or("both");
        if binary == "rhetsim-test" {
            assert!(
                !text.contains(name),
                "CLI help-all leaked test option {name}"
            );
        } else {
            assert!(text.contains(name), "CLI help-all missing option {name}");
        }
    }
}
