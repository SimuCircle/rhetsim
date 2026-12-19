//! CLI-UX P2.B — user-facing inspect/validate/evidence subcommands and
//! structured `--error-json` errors.

#[path = "../support/mod.rs"]
mod support;
use rhetsim_core::digest::sha256_prefixed;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run_cli(args: &[&str]) -> Output {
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

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-subcommands-{label}-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_file(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).expect("write fixture");
    path
}

const MANIFEST: &str = r#"name = "sub-demo"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#;

const INVALID_MANIFEST: &str = r#"name = "bad-demo"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#;

#[test]
fn inspect_default_overview_and_json() {
    let dir = temp_dir("inspect");
    let manifest = write_file(&dir, "manifest.toml", MANIFEST);
    let path = manifest.to_str().unwrap();

    let text = run_cli(&["inspect", path]);
    assert_eq!(text.status.code(), Some(0), "{}", stderr(&text));
    assert!(text.stderr.is_empty(), "{}", stderr(&text));
    let body = stdout(&text);
    for needle in [
        "Manifest 'sub-demo' (1 domain(s), 0 boundary(ies), 0 power grant(s), 0 boot step(s))",
        "Domains (1) for 'sub-demo':",
        "root  parent=-",
        "Execution scopes (1) for 'sub-demo':",
        "  [0] mode=deterministic origin=domain:root state=created domains=root units=1 buses=0",
        "Boundaries (0) for 'sub-demo':",
        "Power domains (1) for 'sub-demo':",
        "Boot asset plan for 'sub-demo':",
        "Boot sequence (0 step(s)):",
    ] {
        assert!(body.contains(needle), "inspect missing {needle:?}:\n{body}");
    }

    let json_output = run_cli(&["inspect", path, "--json"]);
    assert_eq!(
        json_output.status.code(),
        Some(0),
        "{}",
        stderr(&json_output)
    );
    let payload: Value = serde_json::from_str(&stdout(&json_output)).expect("inspect JSON");
    assert_eq!(payload["name"], "sub-demo");
    assert_eq!(payload["domain_count"], 1);
    assert_eq!(payload["scope_count"], 1);
    assert_eq!(payload["boundary_count"], 0);
    assert_eq!(payload["domains"][0]["path"], "root");
    assert_eq!(payload["domains"][0]["units"], 1);
    assert_eq!(payload["domains"][0]["execution"], "inherit");
    assert_eq!(payload["boot_plan"][0]["domain"], "root");
    assert_eq!(payload["boot_plan"][0]["role"], "root");
    assert_eq!(payload["warnings"]["boot"], serde_json::json!([]));

    let legacy = run_cli(&[path, "--list-domains"]);
    let subcommand = run_cli(&["inspect", path, "--list-domains"]);
    assert_eq!(subcommand.status.code(), Some(0), "{}", stderr(&subcommand));
    assert_eq!(stdout(&subcommand), stdout(&legacy));

    let json_action = run_cli(&["inspect", path, "--list-domains", "--json"]);
    assert_eq!(
        json_action.status.code(),
        Some(2),
        "{}",
        stderr(&json_action)
    );
    assert!(
        stderr(&json_action).contains("--json"),
        "{}",
        stderr(&json_action)
    );

    let missing = run_cli(&["inspect"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(stderr(&missing).contains("missing inspect source"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn validate_accepts_valid_and_rejects_invalid_sources() {
    let dir = temp_dir("validate");
    let manifest = write_file(&dir, "manifest.toml", MANIFEST);
    let path = manifest.to_str().unwrap();

    let text = run_cli(&["validate", path]);
    assert_eq!(text.status.code(), Some(0), "{}", stderr(&text));
    assert!(text.stderr.is_empty(), "{}", stderr(&text));
    assert!(
        stdout(&text).starts_with("valid: sub-demo (1 domain(s), 0 boundary(ies), 0 warning(s))"),
        "{}",
        stdout(&text)
    );

    let json_output = run_cli(&["validate", path, "--json"]);
    assert_eq!(
        json_output.status.code(),
        Some(0),
        "{}",
        stderr(&json_output)
    );
    let payload: Value = serde_json::from_str(&stdout(&json_output)).expect("validate JSON");
    assert_eq!(payload["valid"], true);
    assert_eq!(payload["name"], "sub-demo");
    assert_eq!(payload["domains"], 1);
    assert_eq!(payload["boundaries"], 0);
    assert_eq!(payload["warnings"], serde_json::json!([]));

    let inspect_flag = run_cli(&["validate", path, "--list-domains"]);
    assert_eq!(
        inspect_flag.status.code(),
        Some(2),
        "{}",
        stderr(&inspect_flag)
    );
    assert!(
        stderr(&inspect_flag).contains("inspection flags cannot be combined with validate"),
        "{}",
        stderr(&inspect_flag)
    );

    let bad = write_file(&dir, "bad.toml", INVALID_MANIFEST);
    let invalid = run_cli(&["validate", bad.to_str().unwrap()]);
    assert_eq!(invalid.status.code(), Some(1), "{}", stderr(&invalid));
    assert!(invalid.stdout.is_empty());
    let error = stderr(&invalid);
    assert!(error.starts_with("rhetsim: error:"), "{error}");
    assert!(error.contains("duplicate unit id"), "{error}");

    let invalid_json = run_cli(&["--error-json", "validate", bad.to_str().unwrap()]);
    assert_eq!(invalid_json.status.code(), Some(1));
    assert!(invalid_json.stdout.is_empty());
    let payload: Value = serde_json::from_str(&stderr(&invalid_json)).expect("error JSON");
    assert_eq!(payload["error"]["binary"], "rhetsim");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert_eq!(payload["error"]["exit_code"], 1);
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("duplicate unit id")));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn scenario_sources_work_for_inspect_and_validate() {
    let dir = temp_dir("scenario");
    let scenario_text = format!(
        r#"{MANIFEST}
[scenario]
schema_version = 1
description = "subcommand scenario"

[scenario.run]
run_time_ns = 1000
quantum_ns = 100
"#
    );
    let scenario = write_file(&dir, "demo.toml", &scenario_text);
    let path = scenario.to_str().unwrap();

    let inspect = run_cli(&["inspect", path, "--json"]);
    assert_eq!(inspect.status.code(), Some(0), "{}", stderr(&inspect));
    let payload: Value = serde_json::from_str(&stdout(&inspect)).expect("inspect scenario JSON");
    assert_eq!(payload["name"], "sub-demo");
    assert_eq!(payload["domain_count"], 1);

    let validate = run_cli(&["validate", path, "--json"]);
    assert_eq!(validate.status.code(), Some(0), "{}", stderr(&validate));
    let payload: Value = serde_json::from_str(&stdout(&validate)).expect("validate scenario JSON");
    assert_eq!(payload["valid"], true);
    assert_eq!(payload["name"], "sub-demo");

    let bad_meta = write_file(
        &dir,
        "bad-meta.toml",
        &format!("{MANIFEST}\n[scenario]\nschema_version = 2\n"),
    );
    let invalid = run_cli(&["--error-json", "validate", bad_meta.to_str().unwrap()]);
    assert_eq!(invalid.status.code(), Some(1));
    let payload: Value = serde_json::from_str(&stderr(&invalid)).expect("scenario error JSON");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("unsupported scenario schema_version 2")));
    let _ = std::fs::remove_dir_all(dir);
}

fn write_evidence_bundle(run_dir: &Path) {
    std::fs::create_dir_all(run_dir).expect("create run dir");
    let report = "# Evidence report\n";
    std::fs::write(run_dir.join("report.md"), report).expect("write report");
    let timeline_text = rhetsim_core::time::Timeline::new(0).to_jsonl();
    std::fs::write(run_dir.join("timeline.jsonl"), &timeline_text).expect("write timeline");
    let timeline_digest = rhetsim_control::replay::timeline_sha256(0, &[]);
    let mut document = serde_json::json!({
        "schema_version": 1,
        "complete": true,
        "replayable": true,
        "manifest": {"name": "sub-evidence", "digest": null, "source": "scenario"},
        "replay": {
            "backend": "platform",
            "seed": 0,
            "checker_mode": "warn",
            "run_time_ns": 100,
            "quantum_ns": 10,
            "component_pins": {},
            "env": {},
        },
        "session": {
            "state": "destroyed",
            "steps": 1,
            "simulated_ns": 10,
            "command_count": 0,
            "event_count": 0,
            "exit_code": 0,
            "exit_status": "ok",
        },
        "commands": [],
        "checker": {
            "path": "checker.json",
            "mode": "warn",
            "status": "passed",
            "passed": true,
            "violations": 0,
            "summary": {"total": 0, "by_rule": []},
        },
        "metrics": {
            "path": "metrics.json",
            "digest": "sha256:00",
            "units": 0,
            "descriptors": 0,
            "canonical_samples": 0,
            "observed_samples": 0,
        },
        "timeline": {
            "path": "timeline.jsonl",
            "digest": timeline_digest,
            "events": 0,
            "canonical": 0,
            "observed": 0,
        },
        "artifacts": [
            {
                "path": "report.md",
                "bytes": report.len(),
                "sha256": sha256_prefixed(report.as_bytes()),
            },
            {
                "path": "timeline.jsonl",
                "bytes": timeline_text.len(),
                "sha256": sha256_prefixed(timeline_text.as_bytes()),
            },
        ],
    });
    let digest = rhetsim_control::canonical_sha256(&document);
    let object = document.as_object_mut().expect("evidence object");
    object.insert("digest_alg".to_string(), serde_json::json!("sha256"));
    object.insert("digest".to_string(), serde_json::json!(digest));
    object.insert("observed".to_string(), serde_json::json!({}));
    std::fs::write(
        run_dir.join("evidence.json"),
        serde_json::to_string_pretty(&document).expect("serialize evidence"),
    )
    .expect("write evidence");
}

#[test]
fn evidence_show_reports_summary_and_verifies_artifacts() {
    let dir = temp_dir("evidence");
    let run_dir = dir.join("run");
    write_evidence_bundle(&run_dir);
    let path = run_dir.to_str().unwrap();

    let text = run_cli(&["evidence", "show", path]);
    assert_eq!(text.status.code(), Some(0), "{}", stderr(&text));
    assert!(text.stderr.is_empty(), "{}", stderr(&text));
    let body = stdout(&text);
    for needle in [
        "Evidence: ",
        "status: complete (complete=true, replayable=true)",
        "digest: sha256:",
        "manifest: sub-evidence (source=scenario",
        "replay: backend=platform seed=0 checker_mode=warn",
        "session: state=destroyed exit=ok steps=1",
        "checker: mode=warn status=passed violations=0",
        "metrics: units=0 descriptors=0 canonical_samples=0 observed_samples=0",
        "timeline: events=0 canonical=0 observed=0",
        "artifacts: 2 verified",
    ] {
        assert!(
            body.contains(needle),
            "evidence show missing {needle:?}:\n{body}"
        );
    }

    let json_output = run_cli(&["evidence", "show", path, "--json"]);
    assert_eq!(
        json_output.status.code(),
        Some(0),
        "{}",
        stderr(&json_output)
    );
    let payload: Value = serde_json::from_str(&stdout(&json_output)).expect("evidence JSON");
    assert_eq!(payload["schema_version"], 1);
    assert_eq!(payload["complete"], true);
    assert_eq!(payload["replayable"], true);
    assert_eq!(payload["digest_verified"], true);
    assert_eq!(payload["manifest"]["name"], "sub-evidence");
    assert_eq!(payload["artifact_count"], 2);
    assert_eq!(payload["artifacts_verified"], true);
    assert_eq!(payload["session"]["state"], "destroyed");

    let inspect_flag = run_cli(&["evidence", "show", path, "--list-domains"]);
    assert_eq!(
        inspect_flag.status.code(),
        Some(2),
        "{}",
        stderr(&inspect_flag)
    );
    assert!(
        stderr(&inspect_flag).contains("inspection flags cannot be combined with evidence show"),
        "{}",
        stderr(&inspect_flag)
    );

    let report = run_dir.join("report.md");
    let original = std::fs::read(&report).expect("read report");
    std::fs::write(&report, b"# Tampered report\n").expect("tamper report");
    let tampered_artifact = run_cli(&["--error-json", "evidence", "show", path]);
    assert_eq!(tampered_artifact.status.code(), Some(1));
    let payload: Value = serde_json::from_str(&stderr(&tampered_artifact)).expect("error JSON");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("report.md") && message.contains("sha256")));

    // `observed.artifacts` is not part of the canonical digest and must not
    // override the canonical artifact metadata used for verification.
    let evidence_path = run_dir.join("evidence.json");
    let original_evidence = std::fs::read_to_string(&evidence_path).expect("read evidence");
    let tampered = b"# Tampered report\n";
    let mut document: Value = serde_json::from_str(&original_evidence).expect("parse evidence");
    document["observed"] = serde_json::json!({
        "artifacts": [{
            "path": "report.md",
            "bytes": tampered.len(),
            "sha256": sha256_prefixed(tampered),
        }]
    });
    std::fs::write(
        &evidence_path,
        serde_json::to_string_pretty(&document).expect("serialize evidence"),
    )
    .expect("write observed override evidence");
    let observed_override = run_cli(&["--error-json", "evidence", "show", path]);
    assert_eq!(
        observed_override.status.code(),
        Some(1),
        "{}",
        stderr(&observed_override)
    );
    let payload: Value = serde_json::from_str(&stderr(&observed_override)).expect("error JSON");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("report.md") && message.contains("sha256")));
    std::fs::write(&report, original).expect("restore report");
    std::fs::write(&evidence_path, &original_evidence).expect("restore evidence");

    let mutated = original_evidence.replace("sub-evidence", "sub-evidence-tampered");
    std::fs::write(&evidence_path, mutated).expect("tamper evidence");
    let tampered_digest = run_cli(&["evidence", "show", path]);
    assert_eq!(tampered_digest.status.code(), Some(1));
    assert!(stderr(&tampered_digest).contains("canonical digest mismatch"));
    std::fs::write(&evidence_path, &original_evidence).expect("restore evidence");

    let missing = run_cli(&["evidence", "show", dir.join("missing").to_str().unwrap()]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("evidence file not found"));

    let bad_command = run_cli(&["evidence", "list", path]);
    assert_eq!(bad_command.status.code(), Some(2));
    assert!(stderr(&bad_command).contains("expected show"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn error_json_covers_usage_runtime_and_both_binaries() {
    let dir = temp_dir("error-json");

    let usage = run_cli(&["--error-json", "--bogus"]);
    assert_eq!(usage.status.code(), Some(2));
    assert!(usage.stdout.is_empty());
    let payload: Value = serde_json::from_str(&stderr(&usage)).expect("usage error JSON");
    assert_eq!(payload["error"]["binary"], "rhetsim");
    assert_eq!(payload["error"]["kind"], "usage");
    assert_eq!(payload["error"]["exit_code"], 2);
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("--bogus")));

    let missing = run_cli(&["--error-json"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(missing.stdout.is_empty());
    let payload: Value = serde_json::from_str(&stderr(&missing)).expect("missing path JSON");
    assert_eq!(payload["error"]["kind"], "usage");
    assert_eq!(payload["error"]["message"], "missing manifest path");

    let runtime = run_cli(&["--error-json", dir.join("missing.toml").to_str().unwrap()]);
    assert_eq!(runtime.status.code(), Some(1));
    assert!(runtime.stdout.is_empty());
    let payload: Value = serde_json::from_str(&stderr(&runtime)).expect("runtime error JSON");
    assert_eq!(payload["error"]["binary"], "rhetsim");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert_eq!(payload["error"]["exit_code"], 1);

    let test_usage = Command::new(support::test_bin())
        .args(["--error-json", "--bogus"])
        .output()
        .expect("run rhetsim-test");
    assert_eq!(test_usage.status.code(), Some(2));
    let payload: Value = serde_json::from_str(&stderr(&test_usage)).expect("test error JSON");
    assert_eq!(payload["error"]["binary"], "rhetsim-test");
    assert_eq!(payload["error"]["kind"], "usage");

    let success = run_cli(&["--error-json", "--version"]);
    assert_eq!(success.status.code(), Some(0));
    assert!(success.stderr.is_empty());
    assert!(stdout(&success).starts_with("rhetsim "));

    let manifest = write_file(&dir, "manifest.toml", MANIFEST);
    let valid = run_cli(&["--error-json", "validate", manifest.to_str().unwrap()]);
    assert_eq!(valid.status.code(), Some(0));
    assert!(valid.stderr.is_empty());
    assert!(stdout(&valid).starts_with("valid: sub-demo"));
    let _ = std::fs::remove_dir_all(dir);
}

fn run_cli_env(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut command = Command::new(support::cli_bin());
    command.args(args);
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("run rhetsim")
}

#[test]
fn completion_generates_deterministic_shell_scripts() {
    let bash = run_cli(&["completion", "bash"]);
    assert_eq!(bash.status.code(), Some(0), "{}", stderr(&bash));
    assert!(bash.stderr.is_empty(), "{}", stderr(&bash));
    let bash_text = stdout(&bash);
    assert!(
        bash_text.starts_with("# bash completion for rhetsim"),
        "{bash_text}"
    );
    for needle in [
        "complete -o default -F _rhetsim_completions rhetsim",
        "run inspect validate evidence completion component conformance",
        "--error-json",
        "bash zsh fish",
        "riscv-virt",
        "x86-kvm",
    ] {
        assert!(
            bash_text.contains(needle),
            "bash completion missing {needle:?}"
        );
    }
    assert!(!bash_text.contains("--dump-mem"), "{bash_text}");
    assert!(!bash_text.contains("--dev-monitor"), "{bash_text}");
    let second = run_cli(&["completion", "bash"]);
    assert_eq!(stdout(&second), bash_text);

    let dir = temp_dir("completion");
    let script = write_file(&dir, "rhetsim-completion.bash", &bash_text);
    let syntax = Command::new("bash")
        .args(["-n", script.to_str().unwrap()])
        .output()
        .expect("run bash -n");
    assert!(
        syntax.status.success(),
        "bash completion syntax error: {}",
        stderr(&syntax)
    );

    let zsh = run_cli(&["completion", "zsh"]);
    assert_eq!(zsh.status.code(), Some(0), "{}", stderr(&zsh));
    let zsh_text = stdout(&zsh);
    for needle in [
        "#compdef rhetsim",
        "compdef _rhetsim rhetsim",
        "completion)",
        "bash zsh fish",
        "--error-json",
    ] {
        assert!(
            zsh_text.contains(needle),
            "zsh completion missing {needle:?}"
        );
    }

    let fish = run_cli(&["completion", "fish"]);
    assert_eq!(fish.status.code(), Some(0), "{}", stderr(&fish));
    let fish_text = stdout(&fish);
    for needle in [
        "# fish completion for rhetsim",
        "complete -c 'rhetsim' -f",
        "'__fish_use_subcommand'",
        "'completion' -d 'Generate shell completion'",
        "'--error-json'",
    ] {
        assert!(
            fish_text.contains(needle),
            "fish completion missing {needle:?}"
        );
    }

    let bad = run_cli(&["--error-json", "completion", "nope"]);
    assert_eq!(bad.status.code(), Some(2));
    let payload: Value = serde_json::from_str(&stderr(&bad)).expect("completion error JSON");
    assert_eq!(payload["error"]["kind"], "usage");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("unsupported completion shell 'nope'")));

    let missing = run_cli(&["completion"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(stderr(&missing).contains("missing completion shell"));
    let extra = run_cli(&["completion", "bash", "extra"]);
    assert_eq!(extra.status.code(), Some(2));
    assert!(stderr(&extra).contains("unexpected argument 'extra'"));
    let json = run_cli(&["completion", "bash", "--json"]);
    assert_eq!(json.status.code(), Some(2));
    assert!(stderr(&json).contains("--json is not supported"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn component_new_scaffolds_the_timer_template() {
    let dir = temp_dir("component-new");
    let target = dir.join("demo-timer");
    let output = run_cli(&[
        "component",
        "new",
        "demo-timer",
        "--dir",
        target.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(output.stderr.is_empty(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains(&format!(
            "created component 'demo-timer' at {}",
            target.display()
        )),
        "{}",
        stdout(&output)
    );
    let cargo = std::fs::read_to_string(target.join("Cargo.toml")).expect("read Cargo.toml");
    assert!(cargo.contains("name = \"demo-timer\""), "{cargo}");
    let root = support::repo_root();
    for dependency in [
        root.join("foundation/rhetsim-kit"),
        root.join("simulator/rhetsim-component-conformance"),
        root.join("simulator/rhetsim-manifest"),
    ] {
        let needle = format!("path = \"{}\"", dependency.display());
        assert!(
            cargo.contains(&needle),
            "generated Cargo.toml missing {needle}:\n{cargo}"
        );
        assert!(dependency.join("Cargo.toml").is_file());
    }
    let library =
        std::fs::read_to_string(target.join("src/lib.rs")).expect("read generated src/lib.rs");
    assert!(
        library.contains("ComponentClass::builder(\"demo-timer\""),
        "{library}"
    );
    assert!(!library.contains("component-timer"));
    assert!(library.contains("ctx.trace(\"demo-timer\")"), "{library}");
    let conformance = std::fs::read_to_string(target.join("tests/conformance.rs"))
        .expect("read generated conformance test");
    assert!(conformance.contains("use demo_timer::{timer_class, timer_regs};"));
    let manifest =
        std::fs::read_to_string(target.join("tests/manifest.rs")).expect("read manifest test");
    assert!(manifest.contains("kind = \"demo-timer\""));
    assert!(target.join("README.md").is_file());

    let again = run_cli(&[
        "--error-json",
        "component",
        "new",
        "demo-timer",
        "--dir",
        target.to_str().unwrap(),
    ]);
    assert_eq!(again.status.code(), Some(1));
    let payload: Value = serde_json::from_str(&stderr(&again)).expect("component error JSON");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("already exists")));

    let bad_name = run_cli(&["component", "new", "Bad Name"]);
    assert_eq!(bad_name.status.code(), Some(2));
    assert!(stderr(&bad_name).contains("invalid component name"));
    let missing = run_cli(&["component", "new"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(stderr(&missing).contains("missing component name"));
    let unknown = run_cli(&["component", "bogus"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(stderr(&unknown).contains("unknown component command"));
    let json = run_cli(&["component", "new", "demo-timer", "--json"]);
    assert_eq!(json.status.code(), Some(2));
    assert!(stderr(&json).contains("--json is not supported"));
    let _ = std::fs::remove_dir_all(dir);
}

fn write_fake_conformance_crate(dir: &Path, passed: bool) -> PathBuf {
    let crate_dir = dir.join(if passed { "fake-ok" } else { "fake-bad" });
    std::fs::create_dir_all(crate_dir.join("tests")).expect("create fake crate");
    std::fs::write(
        crate_dir.join("Cargo.toml"),
        "[package]\nname = \"fake-conformance\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
    )
    .expect("write fake Cargo.toml");
    let assertion = if passed {
        "assert!(true);"
    } else {
        "panic!(\"intentional conformance failure\");"
    };
    let report = serde_json::json!({
        "kind": "fake-kind",
        "passed": passed,
        "cases": [{"name": "smoke", "ok": passed, "detail": if passed { "" } else { "failed" } }],
        "digest": "fnv1a64:0000000000000000",
    });
    let body = format!(
        r##"#[test]
fn conformance() {{
    if let Ok(report_dir) = std::env::var("RHETSIM_CONFORMANCE_DIR") {{
        std::fs::create_dir_all(&report_dir).expect("create report dir");
        std::fs::write(
            format!("{{report_dir}}/fake-conformance.json"),
            r#"{report}"#,
        )
        .expect("write report");
    }}
    {assertion}
}}
"##,
        report = serde_json::to_string(&report).expect("serialize report"),
    );
    std::fs::write(crate_dir.join("tests/conformance.rs"), body).expect("write conformance test");
    crate_dir
}

#[test]
fn conformance_runs_the_crate_test_and_summarizes_reports() {
    let dir = temp_dir("conformance");
    let target_dir = dir.join("cargo-target");
    let target_dir_text = target_dir.to_str().unwrap().to_string();
    let good = write_fake_conformance_crate(&dir, true);
    let envs = [("CARGO_TARGET_DIR", target_dir_text.as_str())];

    let json_output = run_cli_env(&["conformance", good.to_str().unwrap(), "--json"], &envs);
    assert_eq!(
        json_output.status.code(),
        Some(0),
        "{}",
        stderr(&json_output)
    );
    assert!(json_output.stderr.is_empty(), "{}", stderr(&json_output));
    let payload: Value = serde_json::from_str(&stdout(&json_output)).expect("conformance JSON");
    assert_eq!(payload["passed"], true);
    assert_eq!(payload["report_count"], 1);
    assert_eq!(payload["reports"][0]["file"], "fake-conformance.json");
    assert_eq!(payload["reports"][0]["report"]["kind"], "fake-kind");
    assert_eq!(payload["reports"][0]["report"]["passed"], true);

    let text_output = run_cli_env(&["conformance", good.to_str().unwrap()], &envs);
    assert_eq!(
        text_output.status.code(),
        Some(0),
        "{}",
        stderr(&text_output)
    );
    let text = stdout(&text_output);
    assert!(text.contains("conformance: passed"), "{text}");
    assert!(text.contains("fake-conformance.json: fake-kind"), "{text}");

    let bad = write_fake_conformance_crate(&dir, false);
    let failed = run_cli_env(
        &["--error-json", "conformance", bad.to_str().unwrap()],
        &envs,
    );
    assert_eq!(failed.status.code(), Some(1));
    let payload: Value = serde_json::from_str(&stderr(&failed)).expect("conformance error JSON");
    assert_eq!(payload["error"]["kind"], "runtime");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("conformance failed")));

    let missing = run_cli(&["conformance", dir.join("nope").to_str().unwrap()]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("is not a directory"));
    let no_manifest = write_file(&dir, "no-manifest.toml", "");
    let no_manifest_dir = dir.join("empty");
    std::fs::create_dir_all(&no_manifest_dir).expect("create empty dir");
    let _ = no_manifest;
    let missing_manifest = run_cli(&["conformance", no_manifest_dir.to_str().unwrap()]);
    assert_eq!(missing_manifest.status.code(), Some(1));
    assert!(stderr(&missing_manifest).contains("missing Cargo.toml"));
    let extra = run_cli(&["conformance", good.to_str().unwrap(), "extra"]);
    assert_eq!(extra.status.code(), Some(2));
    assert!(stderr(&extra).contains("unexpected argument 'extra'"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[cfg(unix)]
fn conformance_rejects_empty_and_stale_reports_and_handles_utf8_tail() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("conformance-edge");
    let target_dir = dir.join("cargo-target");
    let target_text = target_dir.to_str().unwrap().to_string();
    let empty = dir.join("empty-report");
    std::fs::create_dir_all(empty.join("tests")).expect("create empty crate");
    std::fs::write(
        empty.join("Cargo.toml"),
        "[package]\nname = \"empty-conformance\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
    )
    .expect("write fake Cargo.toml");
    std::fs::write(
        empty.join("tests/conformance.rs"),
        "#[test]\nfn conformance() {}\n",
    )
    .expect("write empty conformance test");

    let report_dir = dir.join("reports");
    std::fs::create_dir_all(&report_dir).expect("create report dir");
    let stale = report_dir.join("stale-conformance.json");
    std::fs::write(&stale, r#"{"kind":"stale","passed":true}"#).expect("write stale report");
    let envs = [
        ("CARGO_TARGET_DIR", target_text.as_str()),
        ("RHETSIM_CONFORMANCE_DIR", report_dir.to_str().unwrap()),
    ];
    let empty_output = run_cli_env(
        &["--error-json", "conformance", empty.to_str().unwrap()],
        &envs,
    );
    assert_eq!(
        empty_output.status.code(),
        Some(1),
        "{}",
        stderr(&empty_output)
    );
    let payload: Value = serde_json::from_str(&stderr(&empty_output)).expect("error JSON");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("produced no")));
    assert!(
        !stale.exists(),
        "stale report must be cleared before the run"
    );

    let good = write_fake_conformance_crate(&dir, true);
    let good_output = run_cli_env(&["conformance", good.to_str().unwrap(), "--json"], &envs);
    assert_eq!(
        good_output.status.code(),
        Some(0),
        "{}",
        stderr(&good_output)
    );
    let payload: Value = serde_json::from_str(&stdout(&good_output)).expect("conformance JSON");
    assert_eq!(payload["report_count"], 1);
    assert_eq!(payload["reports"][0]["file"], "fake-conformance.json");

    let fake_cargo = dir.join("fake-cargo.sh");
    let euro = "€".repeat(3000);
    let script = format!("#!/bin/sh\nprintf '%s' '{euro}' >&2\nexit 1\n");
    std::fs::write(&fake_cargo, script).expect("write fake cargo");
    let mut permissions = std::fs::metadata(&fake_cargo)
        .expect("fake cargo metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&fake_cargo, permissions).expect("chmod fake cargo");
    let utf8_envs = [
        ("CARGO", fake_cargo.to_str().unwrap()),
        ("RHETSIM_CONFORMANCE_DIR", report_dir.to_str().unwrap()),
    ];
    let utf8_output = run_cli_env(
        &["--error-json", "conformance", empty.to_str().unwrap()],
        &utf8_envs,
    );
    assert_eq!(
        utf8_output.status.code(),
        Some(1),
        "{}",
        stderr(&utf8_output)
    );
    let payload: Value = serde_json::from_str(&stderr(&utf8_output)).expect("error JSON");
    assert!(payload["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("conformance failed")));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn env_flag_parsing_treats_false_like_values_as_disabled() {
    for value in ["", "0", "false", "FALSE", "no", "No", "off", " off "] {
        assert!(!support::parse_env_flag(value), "{value:?}");
    }
    for value in ["1", "true", "YES", "on"] {
        assert!(support::parse_env_flag(value), "{value:?}");
    }
}

#[test]
fn debug_tool_rejects_unsupported_arguments() {
    let bin = support::build_workspace_bin("rhetsim-dbg", "rhetsim-dbg");
    let help = Command::new(&bin).output().expect("run rhetsim-dbg");
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stderr).contains("rhetsim-dbg"));

    let bad = Command::new(&bin)
        .arg("--bogus")
        .output()
        .expect("run rhetsim-dbg");
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unsupported argument"));
}
