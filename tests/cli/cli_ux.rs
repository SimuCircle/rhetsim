//! CLI-UX P0: help audience/sections, version, machine discovery, streams and
//! exit codes, and the historical `-nographic` semantics.

#[path = "../support/mod.rs"]
mod support;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(support::cli_bin())
        .args(args)
        .output()
        .expect("run rhetsim")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn help_is_user_focused_and_help_all_includes_dev_options() {
    let user = run(&["--help"]);
    assert_eq!(user.status.code(), Some(0), "{}", stderr(&user));
    assert!(
        user.stderr.is_empty(),
        "help wrote stderr: {}",
        stderr(&user)
    );
    let text = stdout(&user);
    assert!(text.starts_with("Usage:"), "{text}");
    for needle in [
        "General options:",
        "Boot and machine:",
        "Devices and networking:",
        "Debug and trace:",
        "Fidelity and performance:",
        "Platform devices:",
        "x86 and heterogeneous:",
        "Quick mode:",
        "--help-all",
        "--version",
        "--list-machines",
        "--list-units",
        "--print-models",
        "--json",
        "--schema",
        "-machine <name>",
        "-nographic",
        "--batch",
    ] {
        assert!(text.contains(needle), "user help is missing {needle:?}");
    }
    for hidden in [
        "Test hooks:",
        "Manifest inspection:",
        "--dump-mem",
        "--child-stop-marker",
        "--print-expanded",
        "--dev-monitor",
        "--ip",
    ] {
        assert!(!text.contains(hidden), "user help leaks {hidden:?}");
    }

    let all = run(&["--help-all"]);
    assert_eq!(all.status.code(), Some(0), "{}", stderr(&all));
    assert!(
        all.stderr.is_empty(),
        "help-all wrote stderr: {}",
        stderr(&all)
    );
    let all_text = stdout(&all);
    for needle in [
        "Manifest inspection:",
        "--print-expanded",
        "--print-boot-plan",
        "--dev-monitor",
        "--ip <name[@version]>",
    ] {
        assert!(all_text.contains(needle), "help-all is missing {needle:?}");
    }
    for hidden in [
        "Test hooks:",
        "--dump-mem <addr:len>",
        "--child-uart-input-at <domain>:<ms>:<path>",
        "--child-stop-marker <domain>:<marker>",
        "--media-frames <N>",
        "--report-json <path>",
    ] {
        assert!(!all_text.contains(hidden), "CLI help-all leaked {hidden:?}");
    }

    for needle in [
        "--run-time <ns>",
        "(alias: --time",
        "10000",
        "10000000000 for x86 bzImage",
        "--quantum <ns>",
        "1000000",
        "--steps <n>",
        "100000000",
    ] {
        assert!(
            text.contains(needle),
            "user help is missing time budget {needle:?}"
        );
    }

    let short = run(&["-h"]);
    assert_eq!(short.status.code(), Some(0), "{}", stderr(&short));
    assert!(short.stderr.is_empty());
    assert_eq!(stdout(&short), text, "-h must match --help");
}

#[test]
fn help_all_lists_every_declared_option() {
    let options: toml::Value = toml::from_str(include_str!("../../entry/rhetsim-cli/options.toml"))
        .expect("parse options.toml");
    let all = run(&["--help-all"]);
    assert_eq!(all.status.code(), Some(0), "{}", stderr(&all));
    let text = stdout(&all);
    let entries = options
        .get("option")
        .and_then(toml::Value::as_array)
        .expect("option entries");
    assert!(!entries.is_empty());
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
            continue;
        }
        assert!(text.contains(name), "help-all is missing option {name}");
    }
}

#[test]
fn help_supports_user_and_developer_topics() {
    let boot = run(&["--help", "boot"]);
    assert_eq!(boot.status.code(), Some(0), "{}", stderr(&boot));
    assert!(boot.stderr.is_empty());
    let text = stdout(&boot);
    assert!(text.starts_with("Usage:"), "{text}");
    assert!(text.contains("Boot and machine:"), "{text}");
    assert!(text.contains("-machine <name>"), "{text}");
    assert!(!text.contains("Devices and networking:"), "{text}");
    assert!(!text.contains("Test hooks:"), "{text}");

    let x86 = run(&["--help", "x86"]);
    assert_eq!(x86.status.code(), Some(0), "{}", stderr(&x86));
    let x86_text = stdout(&x86);
    assert!(x86_text.contains("--boot-timeout <s>"), "{x86_text}");
    assert!(x86_text.contains("mapped to --run-time"), "{x86_text}");

    let hidden = run(&["--help", "test"]);
    assert_eq!(hidden.status.code(), Some(2));
    assert!(hidden.stdout.is_empty());
    let error = stderr(&hidden);
    assert!(error.contains("unknown help topic 'test'"), "{error}");

    let hidden_dev = run(&["--help-all", "test"]);
    assert_eq!(hidden_dev.status.code(), Some(2));
    assert!(hidden_dev.stdout.is_empty());
    assert!(
        stderr(&hidden_dev).contains("unknown help topic 'test'"),
        "{}",
        stderr(&hidden_dev)
    );

    let inspection = run(&["--help-all", "inspection"]);
    assert_eq!(inspection.status.code(), Some(0), "{}", stderr(&inspection));
    assert!(inspection.stderr.is_empty());
    assert!(stdout(&inspection).contains("--print-expanded"));

    let inspection_user = run(&["--help", "inspection"]);
    assert_eq!(inspection_user.status.code(), Some(2));
    assert!(stderr(&inspection_user).contains("no user options"));

    let bogus = run(&["--help", "bogus"]);
    assert_eq!(bogus.status.code(), Some(2));
    assert!(bogus.stdout.is_empty());
    assert!(stderr(&bogus).contains("unknown help topic 'bogus'"));
}

#[test]
fn version_reports_version_commit_and_pin_on_stdout() {
    let output = run(&["--version"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        output.stderr.is_empty(),
        "version wrote stderr: {}",
        stderr(&output)
    );
    let text = stdout(&output);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "unexpected version output: {text}");
    assert!(lines[0].starts_with("rhetsim "), "{text}");
    assert!(lines[0].len() > "rhetsim ".len());
    assert!(lines[1].starts_with("build commit: "), "{text}");
    assert!(lines[2].starts_with("simulator pin: "), "{text}");
    for line in &lines[1..] {
        let value = line.split_once(": ").expect("label: value").1;
        assert!(!value.is_empty(), "empty value in {line:?}");
    }
}

#[test]
fn list_machines_reports_registry_metadata() {
    let output = run(&["--list-machines"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        output.stderr.is_empty(),
        "list-machines wrote stderr: {}",
        stderr(&output)
    );
    let text = stdout(&output);
    assert!(text.starts_with("Available machines:"), "{text}");
    for needle in [
        "riscv-virt",
        "virt",
        "riscv-virt-advanced",
        "advanced",
        "canmv-k230",
        "c908",
        "visionfive2",
        "u74",
        "x86-kvm",
        "x86",
        "(default)",
    ] {
        assert!(text.contains(needle), "list-machines is missing {needle:?}");
    }

    let json = run(&["--list-machines", "--json"]);
    assert_eq!(json.status.code(), Some(0), "{}", stderr(&json));
    assert!(json.stderr.is_empty());
    let machines: serde_json::Value =
        serde_json::from_str(&stdout(&json)).expect("parse machines JSON");
    let machines = machines.as_array().expect("machine array");
    assert!(machines.len() >= 5, "{machines:?}");
    let virt = machines
        .iter()
        .find(|machine| machine["name"] == "riscv-virt")
        .expect("riscv-virt machine");
    assert_eq!(virt["aliases"], serde_json::json!(["virt"]));
    assert_eq!(virt["arch"], "riscv64");
    assert_eq!(virt["default_cpu"], "virt");
    assert_eq!(virt["default"], true);
    assert!(virt["description"]
        .as_str()
        .is_some_and(|text| !text.is_empty()));
    let x86 = machines
        .iter()
        .find(|machine| machine["name"] == "x86-kvm")
        .expect("x86-kvm machine");
    assert_eq!(x86["aliases"], serde_json::json!(["x86"]));
    assert_eq!(x86["arch"], "x86_64");
    assert!(x86["default_cpu"].is_null());
    assert_eq!(x86["default"], true);
}

#[test]
fn usage_and_runtime_errors_use_distinct_streams_and_exit_codes() {
    let empty = run(&[]);
    assert_eq!(empty.status.code(), Some(2));
    assert!(empty.stdout.is_empty());
    let text = stderr(&empty);
    assert!(text.contains("Usage:"), "{text}");
    assert!(!text.contains("Test hooks:"), "{text}");

    let unknown = run(&["--bogus"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(unknown.stdout.is_empty());
    let text = stderr(&unknown);
    assert!(text.starts_with("rhetsim: error:"), "{text}");
    assert!(text.contains("unknown option '--bogus'"), "{text}");

    let missing_value = run(&["--kernel"]);
    assert_eq!(missing_value.status.code(), Some(2));
    assert!(missing_value.stdout.is_empty());
    assert!(stderr(&missing_value).contains("requires a value"));

    let missing_manifest = run(&["--batch"]);
    assert_eq!(missing_manifest.status.code(), Some(2));
    assert!(missing_manifest.stdout.is_empty());
    let text = stderr(&missing_manifest);
    assert!(text.contains("missing manifest path"), "{text}");
    assert!(text.contains("Usage:"), "{text}");

    let missing_file = run(&["--batch", "/nonexistent/rhetsim-manifest.toml"]);
    assert_eq!(
        missing_file.status.code(),
        Some(1),
        "{}",
        stderr(&missing_file)
    );
    assert!(missing_file.stdout.is_empty());
    let text = stderr(&missing_file);
    assert!(text.starts_with("rhetsim: error:"), "{text}");

    let log_runtime = run(&[
        "--log-file",
        "/nonexistent/rhetsim-log-dir/rhe.log",
        "--batch",
    ]);
    assert_eq!(
        log_runtime.status.code(),
        Some(1),
        "{}",
        stderr(&log_runtime)
    );
    assert!(log_runtime.stdout.is_empty());
    let text = stderr(&log_runtime);
    assert!(text.starts_with("rhetsim: error:"), "{text}");
    assert!(text.contains("failed to create"), "{text}");

    let quick_usage = run(&["-machine", "x86-kvm"]);
    assert_eq!(
        quick_usage.status.code(),
        Some(2),
        "{}",
        stderr(&quick_usage)
    );
    assert!(quick_usage.stdout.is_empty());
    assert!(stderr(&quick_usage).contains("requires -kernel"));

    let missing_arch = run(&["-m", "64M"]);
    assert_eq!(missing_arch.status.code(), Some(2));
    assert!(missing_arch.stdout.is_empty());
    assert!(stderr(&missing_arch).contains("missing architecture"));

    let quick_runtime = run(&[
        "-machine",
        "x86-kvm",
        "-kernel",
        "/nonexistent/rhetsim-payload.bin",
    ]);
    assert_eq!(
        quick_runtime.status.code(),
        Some(1),
        "{}",
        stderr(&quick_runtime)
    );
    assert!(quick_runtime.stdout.is_empty());
    assert!(stderr(&quick_runtime).contains("read x86 payload"));

    let bad_checker = run(&["/nonexistent/rhetsim-manifest.toml", "--checker", "bogus"]);
    assert_eq!(bad_checker.status.code(), Some(2));
    assert!(bad_checker.stdout.is_empty());
    assert!(stderr(&bad_checker).contains("unknown checker mode 'bogus'"));
}

#[test]
fn nographic_remains_a_non_interactive_quick_flag() {
    let help = run(&["--help"]);
    let text = stdout(&help);
    assert!(text.contains("equivalent to --batch"), "{text}");
    assert!(text.contains("normative non-interactive"), "{text}");

    let dir = std::env::temp_dir().join(format!("rhetsim-ux-nographic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let dtb = dir.join("virt.dtb");
    let output = run(&[
        "-machine",
        "virt",
        "-nographic",
        "--print-manifest",
        "--dtb-out",
        dtb.to_str().expect("path"),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(output.stderr.is_empty(), "{}", stderr(&output));
    let flat = stdout(&output);
    assert!(flat.contains("name = \"riscv-virt\""), "{flat}");
    assert!(dtb.is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quick_mode_is_detected_after_leading_options() {
    let dir = std::env::temp_dir().join(format!("rhetsim-ux-quick-order-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let dtb = dir.join("virt.dtb");
    let output = run(&[
        "--batch",
        "-machine",
        "virt",
        "--print-manifest",
        "--dtb-out",
        dtb.to_str().expect("path"),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let flat = stdout(&output);
    assert!(flat.contains("name = \"riscv-virt\""), "{flat}");
    assert!(dtb.is_file());
    let _ = std::fs::remove_dir_all(&dir);
}
