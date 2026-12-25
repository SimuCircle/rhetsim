//! `rhetsim-test test` — unified launcher for the workspace test suites.
//!
//! Builds the external test package (`rhetsim-tests`) with cargo and runs the
//! selected test executables directly, aggregating a deterministic summary
//! and optional JSON/Markdown reports.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const EXIT_OK: i32 = 0;
const EXIT_FAIL: i32 = 1;
const EXIT_USAGE: i32 = 2;

struct Options {
    manifest_path: PathBuf,
    package: Option<String>,
    suite: String,
    filter: Option<String>,
    list: bool,
    report_json: Option<PathBuf>,
    report_md: Option<PathBuf>,
    extra_args: Vec<String>,
}

fn usage() -> String {
    let mut text = String::new();
    text.push_str("Usage:\n");
    text.push_str("  rhetsim-test test [options] [-- <test binary args>]\n");
    text.push('\n');
    text.push_str("Run the Rhetsim test suites through the test frontend.\n");
    text.push('\n');
    text.push_str("Options:\n");
    text.push_str("  --manifest-path <Cargo.toml>  Workspace manifest (default: $RHETSIM_SRC/Cargo.toml or ./Cargo.toml)\n");
    text.push_str(
        "  --package <name>              Test package to build (default: rhetsim-tests)\n",
    );
    text.push_str("  --suite <name>                Target selection: all (default), unit, integration or a target name/prefix\n");
    text.push_str(
        "  --filter <substring>          Only run tests whose name contains <substring>\n",
    );
    text.push_str(
        "  --list                        List selected test cases without running them\n",
    );
    text.push_str(
        "  --report-json <path>          Write a deterministic JSON report (alias: --report)\n",
    );
    text.push_str("  --report-md <path>            Write a deterministic Markdown report\n");
    text.push_str("  -h, --help                    Print this help\n");
    text
}

fn usage_error(message: &str) -> i32 {
    eprintln!("rhetsim-test: error: {message}");
    EXIT_USAGE
}

fn parse_args(args: &[String]) -> Result<Options, i32> {
    let mut manifest_path: Option<PathBuf> = None;
    let mut package: Option<String> = None;
    let mut suite = "all".to_string();
    let mut filter = None;
    let mut list = false;
    let mut report_json = None;
    let mut report_md = None;
    let mut extra_args = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            extra_args.extend(args[index + 1..].iter().cloned());
            break;
        }
        match arg {
            "-h" | "--help" => {
                print!("{}", usage());
                return Err(EXIT_OK);
            }
            "--manifest-path" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage_error("--manifest-path requires a value"))?;
                manifest_path = Some(PathBuf::from(value));
            }
            "--package" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage_error("--package requires a value"))?;
                package = Some(value.clone());
            }
            "--suite" | "--target" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage_error("--suite requires a value"))?;
                suite = value.clone();
            }
            "--filter" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage_error("--filter requires a value"))?;
                filter = Some(value.clone());
            }
            "--list" => list = true,
            "--report-json" | "--report" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage_error("--report-json requires a value"))?;
                report_json = Some(PathBuf::from(value));
            }
            "--report-md" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage_error("--report-md requires a value"))?;
                report_md = Some(PathBuf::from(value));
            }
            other if other.starts_with("--") => {
                return Err(usage_error(&format!("unknown option '{other}'")));
            }
            other => {
                // Positional arguments are libtest filters.
                filter = Some(other.to_string());
            }
        }
        index += 1;
    }
    let manifest_path = match manifest_path {
        Some(path) => path,
        None => default_manifest_path()?,
    };
    Ok(Options {
        manifest_path,
        package,
        suite,
        filter,
        list,
        report_json,
        report_md,
        extra_args,
    })
}

fn default_manifest_path() -> Result<PathBuf, i32> {
    if let Ok(src) = std::env::var(rhetsim_core::diag::env::SRC) {
        let candidate = PathBuf::from(src).join("Cargo.toml");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    let candidate = PathBuf::from("Cargo.toml");
    if candidate.is_file() {
        return Ok(candidate);
    }
    Err(usage_error(
        "cannot locate the workspace manifest; pass --manifest-path <Cargo.toml>",
    ))
}

struct Target {
    name: String,
    executable: PathBuf,
}

fn build_targets(options: &Options) -> Result<Vec<Target>, String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let mut command = Command::new(cargo);
    command
        .arg("test")
        .arg("--manifest-path")
        .arg(&options.manifest_path);
    match &options.package {
        Some(package) => {
            command.args(["--package", package]);
        }
        None => {
            command.arg("--workspace");
        }
    }
    let output = command
        .args(["--no-run", "--message-format=json"])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("failed to run cargo: {error}"))?;
    if !output.status.success() {
        return Err(format!("cargo test --no-run failed with {}", output.status));
    }
    let mut targets = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if message.get("reason").and_then(Value::as_str) != Some("compiler-artifact") {
            continue;
        }
        let Some(executable) = message.get("executable").and_then(Value::as_str) else {
            continue;
        };
        let Some(target) = message.get("target") else {
            continue;
        };
        let is_test = message
            .get("profile")
            .and_then(|profile| profile.get("test"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !is_test {
            continue;
        }
        let Some(name) = target.get("name").and_then(Value::as_str) else {
            continue;
        };
        targets.push(Target {
            name: name.to_string(),
            executable: PathBuf::from(executable),
        });
    }
    targets.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.executable.cmp(&right.executable))
    });
    Ok(targets)
}

fn suite_matches(suite: &str, target: &str) -> bool {
    match suite {
        "all" => true,
        "unit" => target.starts_with("unit-"),
        "integration" => !target.starts_with("unit-"),
        other => {
            target == other
                || target.starts_with(&format!("{other}-"))
                || target.starts_with(&format!("{other}_"))
        }
    }
}

#[derive(Default)]
struct TargetResult {
    name: String,
    passed: usize,
    failed: usize,
    ignored: usize,
    filtered: usize,
    exit_code: i32,
    failed_tests: Vec<String>,
    output: String,
}

fn parse_summary(output: &str) -> Option<(usize, usize, usize, usize)> {
    for line in output.lines().rev() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("test result: ") else {
            continue;
        };
        let after_status = rest.split_once(". ").map(|(_, rest)| rest)?;
        let mut passed = 0;
        let mut failed = 0;
        let mut ignored = 0;
        let mut filtered = 0;
        let tokens: Vec<&str> = after_status.split(';').collect();
        for token in tokens {
            let words: Vec<&str> = token.split_whitespace().collect();
            if words.len() < 2 {
                continue;
            }
            let count: usize = match words[0].parse() {
                Ok(value) => value,
                Err(_) => continue,
            };
            match words[1] {
                "passed" => passed = count,
                "failed" => failed = count,
                "ignored" => ignored = count,
                "filtered" => filtered = count,
                _ => {}
            }
        }
        return Some((passed, failed, ignored, filtered));
    }
    None
}

fn failed_test_names(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix("test ")?;
            let name = rest.strip_suffix(" ... FAILED")?;
            Some(name.to_string())
        })
        .collect()
}

fn toolchain_lib_dir() -> Option<PathBuf> {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let sysroot = Command::new(&rustc)
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    let sysroot = String::from_utf8_lossy(&sysroot.stdout).trim().to_string();
    let version = Command::new(&rustc).arg("-vV").output().ok()?;
    let host = String::from_utf8_lossy(&version.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("host: ").map(str::to_string))?;
    let dir = PathBuf::from(sysroot)
        .join("lib")
        .join("rustlib")
        .join(host)
        .join("lib");
    dir.is_dir().then_some(dir)
}

fn library_path_for(executable: &Path) -> Option<PathBuf> {
    executable.ancestors().find_map(|ancestor| {
        let name = ancestor.file_name()?;
        if name == "debug" || name == "release" {
            Some(ancestor.join("deps"))
        } else {
            None
        }
    })
}

fn run_target(target: &Target, options: &Options) -> TargetResult {
    let mut result = TargetResult {
        name: target.name.clone(),
        ..TargetResult::default()
    };
    let mut command = Command::new(&target.executable);
    let mut library_paths = Vec::new();
    if let Some(deps) = library_path_for(&target.executable) {
        library_paths.push(deps);
    }
    if let Some(toolchain) = toolchain_lib_dir() {
        library_paths.push(toolchain);
    }
    if !library_paths.is_empty() {
        let existing = std::env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
        library_paths.extend(std::env::split_paths(&existing));
        if let Ok(joined) = std::env::join_paths(library_paths) {
            command.env("LD_LIBRARY_PATH", joined);
        }
    }
    if let Some(filter) = &options.filter {
        command.arg(filter);
    }
    if options.list {
        command.arg("--list");
    }
    command.args(&options.extra_args);
    match command.output() {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            result.exit_code = output.status.code().unwrap_or(EXIT_FAIL);
            result.output = if stderr.is_empty() {
                stdout.clone()
            } else {
                format!("{stdout}{stderr}")
            };
            if let Some((passed, failed, ignored, filtered)) = parse_summary(&stdout) {
                result.passed = passed;
                result.failed = failed;
                result.ignored = ignored;
                result.filtered = filtered;
                result.failed_tests = failed_test_names(&stdout);
            } else if result.exit_code != 0 {
                result.failed = 1;
            }
        }
        Err(error) => {
            result.exit_code = EXIT_FAIL;
            result.failed = 1;
            result.output = format!("failed to run test binary: {error}\n");
        }
    }
    result
}

fn write_json_report(
    path: &Path,
    options: &Options,
    results: &[TargetResult],
) -> Result<(), String> {
    let passed: usize = results.iter().map(|result| result.passed).sum();
    let failed: usize = results.iter().map(|result| result.failed).sum();
    let ignored: usize = results.iter().map(|result| result.ignored).sum();
    let filtered: usize = results.iter().map(|result| result.filtered).sum();
    let targets: Vec<Value> = results
        .iter()
        .map(|result| {
            serde_json::json!({
                "name": result.name,
                "passed": result.passed,
                "failed": result.failed,
                "ignored": result.ignored,
                "filtered": result.filtered,
                "exit_code": result.exit_code,
                "failed_tests": result.failed_tests,
            })
        })
        .collect();
    let payload = serde_json::json!({
        "version": 1,
        "kind": "test-run",
        "package": options.package.clone().unwrap_or_else(|| "workspace".to_string()),
        "suite": options.suite,
        "filter": options.filter,
        "ok": failed == 0,
        "totals": {
            "targets": results.len(),
            "passed": passed,
            "failed": failed,
            "ignored": ignored,
            "filtered": filtered,
        },
        "targets": targets,
    });
    let text = serde_json::to_string_pretty(&payload)
        .map_err(|error| format!("serialize report: {error}"))?;
    std::fs::write(path, text + "\n")
        .map_err(|error| format!("write report '{}': {error}", path.display()))
}

fn write_md_report(path: &Path, options: &Options, results: &[TargetResult]) -> Result<(), String> {
    let passed: usize = results.iter().map(|result| result.passed).sum();
    let failed: usize = results.iter().map(|result| result.failed).sum();
    let ignored: usize = results.iter().map(|result| result.ignored).sum();
    let mut text = String::new();
    text.push_str("# RhetSim test report\n\n");
    text.push_str(&format!(
        "- package: `{}`\n",
        options.package.as_deref().unwrap_or("workspace")
    ));
    text.push_str(&format!("- suite: `{}`\n", options.suite));
    if let Some(filter) = &options.filter {
        text.push_str(&format!("- filter: `{filter}`\n"));
    }
    text.push_str(&format!(
        "- totals: {} targets, {passed} passed, {failed} failed, {ignored} ignored\n\n",
        results.len()
    ));
    text.push_str("| Target | Passed | Failed | Ignored | Exit |\n");
    text.push_str("|---|---:|---:|---:|---:|\n");
    for result in results {
        text.push_str(&format!(
            "| `{}` | {} | {} | {} | {} |\n",
            result.name, result.passed, result.failed, result.ignored, result.exit_code
        ));
    }
    std::fs::write(path, text)
        .map_err(|error| format!("write report '{}': {error}", path.display()))
}

pub fn run(args: &[String]) -> i32 {
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(code) => return code,
    };
    let targets = match build_targets(&options) {
        Ok(targets) => targets,
        Err(error) => {
            eprintln!("rhetsim-test: error: {error}");
            return EXIT_FAIL;
        }
    };
    let selected: Vec<&Target> = targets
        .iter()
        .filter(|target| suite_matches(&options.suite, &target.name))
        .collect();
    if selected.is_empty() {
        eprintln!(
            "rhetsim-test: error: no test targets match suite '{}'",
            options.suite
        );
        return EXIT_FAIL;
    }
    if options.list {
        for target in &selected {
            let result = run_target(target, &options);
            println!("== {} ==", target.name);
            for line in result.output.lines() {
                if line.contains(": test") {
                    println!("{line}");
                }
            }
        }
        return EXIT_OK;
    }
    let mut results = Vec::with_capacity(selected.len());
    for target in &selected {
        println!("== {} ==", target.name);
        let result = run_target(target, &options);
        print!("{}", result.output);
        if !result.output.ends_with('\n') {
            println!();
        }
        results.push(result);
    }
    let passed: usize = results.iter().map(|result| result.passed).sum();
    let failed: usize = results.iter().map(|result| result.failed).sum();
    let ignored: usize = results.iter().map(|result| result.ignored).sum();
    println!(
        "rhetsim-test: test summary: {} target(s), {passed} passed, {failed} failed, {ignored} ignored",
        results.len()
    );
    if let Some(path) = &options.report_json {
        if let Err(error) = write_json_report(path, &options, &results) {
            eprintln!("rhetsim-test: error: {error}");
            return EXIT_FAIL;
        }
    }
    if let Some(path) = &options.report_md {
        if let Err(error) = write_md_report(path, &options, &results) {
            eprintln!("rhetsim-test: error: {error}");
            return EXIT_FAIL;
        }
    }
    if results
        .iter()
        .any(|result| result.failed > 0 || result.exit_code != 0)
    {
        EXIT_FAIL
    } else {
        EXIT_OK
    }
}
