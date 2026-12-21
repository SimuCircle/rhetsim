//! CLI monitor/session tests.

#![cfg(target_arch = "x86_64")]

#[path = "../support/mod.rs"]
mod support;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 16-bit real-mode code: `mov dx, 0x3f8; mov al, <byte>; out dx, al` per byte,
/// then `hlt`.
fn com1_payload(message: &[u8]) -> Vec<u8> {
    let mut code = Vec::new();
    for &byte in message {
        code.extend_from_slice(&[0xba, 0xf8, 0x03]);
        code.extend_from_slice(&[0xb0, byte]);
        code.push(0xee);
    }
    code.push(0xf4);
    code
}

fn com1_poweroff_payload(message: &[u8]) -> Vec<u8> {
    let mut code = com1_payload(message);
    code.pop(); // drop hlt
                // mov dx, 0x604; mov ax, 0x2000 (SLP_EN); out dx, ax; hlt
    code.extend_from_slice(&[0xba, 0x04, 0x06]);
    code.extend_from_slice(&[0xb8, 0x00, 0x20]);
    code.push(0xef);
    code.push(0xf4);
    code
}

#[test]
fn monitor_applies_commands_and_writes_evidence() {
    if !support::require_kvm("monitor CLI test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-monitor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let payload = dir.join("hello.bin");
    std::fs::write(&payload, com1_payload(b"RHETSIM_MONITOR_OK\n")).expect("write payload");
    let run_dir = dir.join("run");

    let mut child = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-kernel")
        .arg(&payload)
        .arg("--monitor")
        .arg("stdio")
        .arg("--monitor-json")
        .arg("--run-dir")
        .arg(&run_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rhetsim");
    child
        .stdin
        .as_mut()
        .expect("piped stdin")
        .write_all(b"status\nshutdown\n")
        .expect("write monitor commands");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait for rhetsim");

    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\"name\":\"status\""), "stdout: {stdout}");
    assert!(stdout.contains("\"state\":\"running\""), "stdout: {stdout}");
    let json_lines: Vec<Value> = stdout
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("non-JSON monitor stdout line {line:?}: {error}"))
        })
        .collect();
    assert!(json_lines
        .iter()
        .all(|value| value["schema_version"] == json!(1)));
    assert!(
        !stdout.contains("RHETSIM_MONITOR_OK"),
        "guest console bytes must not mix into monitor JSON stdout: {stdout}"
    );
    assert!(run_dir.join("logs/console.log").is_file());

    let evidence_path = run_dir.join("evidence.json");
    let evidence: Value =
        serde_json::from_str(&std::fs::read_to_string(&evidence_path).expect("read evidence.json"))
            .expect("parse evidence.json");
    assert_eq!(evidence["schema_version"], 1);
    assert_eq!(evidence["session"]["state"], "destroyed");
    assert_eq!(evidence["session"]["command_count"], 2);
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["replayable"], false);
    assert_eq!(evidence["digest_alg"], "sha256");
    assert!(evidence["digest"].as_str().unwrap().starts_with("sha256:"));
    assert!(evidence["manifest"]["digest"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert_eq!(evidence["manifest"]["source"], "quick");
    assert!(evidence["observed"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|artifact| artifact["path"] == "logs/console.log"));
    assert!(evidence["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|artifact| artifact["path"] == "report.md"));
    assert!(run_dir.join("logs/console.log").is_file());
    assert!(run_dir.join("report.md").is_file());

    let _ = std::fs::remove_dir_all(&dir);
}

fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("dev monitor socket {} was not created", path.display());
}

fn call_collecting(
    reader: &mut BufReader<UnixStream>,
    writer: &mut UnixStream,
    id: u64,
    command: &str,
    events: &mut Vec<Value>,
) -> Value {
    writeln!(writer, "{}", json!({ "id": id, "command": command })).expect("write dev request");
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("read dev response");
        assert!(
            !line.is_empty(),
            "dev monitor closed the connection while waiting for id {id} ({command})"
        );
        let value: Value = serde_json::from_str(line.trim()).expect("parse dev response");
        if value.get("event").is_some() && value.get("id").is_none() {
            events.push(value);
            continue;
        }
        if value.get("id") == Some(&json!(id))
            && (value.get("result").is_some() || value.get("error").is_some())
        {
            return value;
        }
    }
}

fn call(
    reader: &mut BufReader<UnixStream>,
    writer: &mut UnixStream,
    id: u64,
    command: &str,
) -> Value {
    call_collecting(reader, writer, id, command, &mut Vec::new())
}

#[test]
fn dev_monitor_accepts_unix_json_commands() {
    if !support::require_kvm("dev monitor CLI test") {
        return;
    }

    let dir = std::env::temp_dir().join(format!("rhetsim-dev-monitor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let payload = dir.join("hello.bin");
    std::fs::write(&payload, com1_payload(b"RHETSIM_DEV_OK\n")).expect("write payload");
    let run_dir = dir.join("run");
    let socket = dir.join("dev.sock");

    let child = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-kernel")
        .arg(&payload)
        .arg("--dev-monitor")
        .arg(format!("unix:{}", socket.display()))
        .arg("--run-dir")
        .arg(&run_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rhetsim");
    wait_for_socket(&socket);

    let mode = std::fs::metadata(&socket)
        .expect("stat dev socket")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "dev monitor socket must be owner-only");

    let stream = UnixStream::connect(&socket).expect("connect dev monitor");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("clone dev stream"));
    let mut writer = stream;

    let mut events = Vec::new();
    let status = call_collecting(&mut reader, &mut writer, 1, "status", &mut events);
    assert_eq!(status["schema_version"], 1);
    assert_eq!(status["name"], "status");
    assert_eq!(status["result"]["state"], "running");
    assert_eq!(
        status["result"]["run_dir"].as_str(),
        Some(run_dir.to_str().expect("utf-8 run dir"))
    );

    let shutdown = call_collecting(&mut reader, &mut writer, 2, "shutdown", &mut events);
    assert_eq!(shutdown["result"], "destroyed");

    let output = child.wait_with_output().expect("wait for rhetsim");
    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!events.is_empty(), "dev monitor did not broadcast events");
    for event in &events {
        assert_eq!(event["schema_version"], 1);
        assert!(
            matches!(event["audience"].as_str(), Some("user" | "dev")),
            "unexpected event audience: {event}"
        );
        assert!(event["seq"].as_u64().is_some());
        assert!(event["step"].as_u64().is_some());
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    while socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!socket.exists(), "dev monitor socket was not removed");

    let evidence: Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence.json"),
    )
    .expect("parse evidence.json");
    assert_eq!(evidence["session"]["state"], "destroyed");
    assert_eq!(evidence["session"]["command_count"], 2);
    assert_eq!(evidence["digest_alg"], "sha256");
    assert!(evidence["digest"].as_str().unwrap().starts_with("sha256:"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn monitor_runs_user_commands_and_lifecycle() {
    let dir = std::env::temp_dir().join(format!("rhetsim-monitor-commands-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let manifest = dir.join("manifest.toml");
    std::fs::write(
        &manifest,
        r#"name = "monitor-commands"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576
"#,
    )
    .expect("write manifest");
    let run_dir = dir.join("run");

    let mut child = Command::new(support::rhetsim_bin())
        .arg("run")
        .arg(&manifest)
        .arg("--monitor")
        .arg("stdio")
        .arg("--monitor-json")
        .arg("--run-dir")
        .arg(&run_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rhetsim");
    child
        .stdin
        .as_mut()
        .expect("piped stdin")
        .write_all(
            b"\x01cstatus\nlist\nhelp\nmetrics\nstop\nstatus\nrun\nlogs\nevidence\nshutdown\n",
        )
        .expect("write monitor commands");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait for rhetsim");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "rhetsim failed: {stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let responses: Vec<Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|value| value.get("name").is_some())
        .collect();
    let by_name = |name: &str| -> Vec<&Value> {
        responses
            .iter()
            .filter(|value| value["name"] == name)
            .collect()
    };
    assert_eq!(by_name("status").len(), 2, "{stdout}");
    assert_eq!(by_name("status")[0]["result"]["state"], "running");
    assert_eq!(by_name("status")[1]["result"]["state"], "stopped");
    assert_eq!(by_name("stop")[0]["result"], "stopped");
    assert_eq!(by_name("run")[0]["result"], "running");
    assert_eq!(by_name("shutdown")[0]["result"], "destroyed");
    let help = by_name("help")[0]["result"]["commands"].as_array().unwrap();
    for command in [
        "status", "list", "run", "stop", "shutdown", "console", "evidence", "logs", "help",
    ] {
        assert!(
            help.iter().any(|entry| entry["name"] == command),
            "help missing {command}: {stdout}"
        );
    }
    assert!(
        !help.iter().any(|entry| entry["name"] == "metrics"),
        "user help must not advertise the dev-only metrics command: {stdout}"
    );
    assert!(
        !help.iter().any(|entry| entry["name"] == "timeline"),
        "user help must not advertise the dev-only timeline command: {stdout}"
    );
    assert!(
        stdout.contains("\"error\":\"command requires Dev audience\""),
        "user monitor must reject dev-only queries: {stdout}"
    );
    assert_eq!(by_name("logs")[0]["result"]["logs"][0], "console.log");
    assert_eq!(by_name("evidence")[0]["result"]["complete"], false);
    assert!(run_dir.join("evidence.json").is_file());

    let all_lines: Vec<Value> = stdout
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("invalid monitor JSON line {line:?}: {error}"))
        })
        .collect();
    assert!(all_lines
        .iter()
        .all(|value| value["schema_version"] == json!(1)));
    let events: Vec<&Value> = all_lines
        .iter()
        .filter(|value| value.get("event").is_some())
        .collect();
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| event["event"].as_str())
        .collect();
    for kind in [
        "session.started",
        "session.stopped",
        "session.resumed",
        "session.destroyed",
        "session.evidence",
        "command.completed",
    ] {
        assert!(kinds.contains(&kind), "missing event {kind}: {stdout}");
    }
    let mut previous_seq = 0;
    for event in &events {
        assert_eq!(event["audience"], "user");
        let seq = event["seq"].as_u64().expect("event seq");
        assert!(seq > previous_seq, "event seq is not monotonic: {stdout}");
        previous_seq = seq;
        assert!(event["step"].as_u64().is_some());
        assert!(event.get("detail").is_some());
    }
    let evidence_event = events
        .iter()
        .find(|event| event["event"] == "session.evidence")
        .expect("session.evidence event");
    assert!(evidence_event["detail"]
        .as_str()
        .is_some_and(|detail| detail.ends_with("evidence.json")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dev_monitor_metrics_query_writes_bundle_and_checker() {
    let dir = std::env::temp_dir().join(format!("rhetsim-monitor-metrics-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let scenario = dir.join("metrics.toml");
    std::fs::write(
        &scenario,
        r#"name = "metrics-query"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576

[[units]]
id = "npu0"
kind = "rhetsim-npu-selfdef"

[units.config]
base = 268435456
"#,
    )
    .expect("write scenario");
    let run_dir = dir.join("run");
    let socket = dir.join("dev.sock");

    let child = Command::new(support::rhetsim_bin())
        .arg("run")
        .arg(&scenario)
        .arg("--checker")
        .arg("warn")
        .arg("--dev-monitor")
        .arg(format!("unix:{}", socket.display()))
        .arg("--run-dir")
        .arg(&run_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rhetsim");
    wait_for_socket(&socket);

    let stream = UnixStream::connect(&socket).expect("connect dev monitor");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("clone dev stream"));
    let mut writer = stream;

    let metrics = call(&mut reader, &mut writer, 1, "metrics");
    let result = &metrics["result"];
    assert_eq!(result["schema_version"], 1);
    assert_eq!(result["digest_alg"], "sha256");
    assert_eq!(result["observed_samples"], 0);
    let units = result["units"].as_array().expect("metrics units");
    assert_eq!(units.len(), 1, "{result}");
    let npu = &units[0];
    assert_eq!(npu["id"], "npu0");
    assert_eq!(npu["kind"], "rhetsim-npu-selfdef");
    assert_eq!(npu["domain"], "root");
    assert_eq!(npu["deterministic"], true);
    assert_eq!(npu["canonical"], true);
    assert_eq!(npu["model"], "functional");
    assert!(npu["descriptors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|desc| desc["name"] == "total_macs"
            && desc["unit"] == "count"
            && desc["kind"] == "counter"));
    assert!(npu["samples"]
        .as_array()
        .unwrap()
        .iter()
        .any(|sample| sample["name"] == "total_macs" && sample["canonical"] == true));
    assert!(result["aggregate"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "total_macs" && entry["canonical"] == true));
    assert!(
        run_dir.join("metrics.json").is_file(),
        "on-demand metrics query must write metrics.json"
    );

    let timeline = call(&mut reader, &mut writer, 2, "timeline");
    let timeline_result = &timeline["result"];
    assert_eq!(timeline_result["schema_version"], 1);
    assert_eq!(timeline_result["seed"], 0);
    assert!(timeline_result["digest"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    let live_events = timeline_result["events"]
        .as_array()
        .expect("live timeline events");
    assert!(live_events
        .iter()
        .any(|event| event["kind"] == "session.start" && event["correlation_id"] == "run"));
    assert!(
        live_events
            .iter()
            .any(|event| event["kind"] == "topology.platform"
                && event["correlation_id"] == "topology")
    );
    let mut previous = (0u64, 0u64);
    for event in live_events {
        let step = event["step"].as_u64().unwrap();
        let seq = event["seq"].as_u64().unwrap();
        assert!((step, seq) >= previous);
        previous = (step, seq);
    }

    let shutdown = call(&mut reader, &mut writer, 3, "shutdown");
    assert_eq!(shutdown["result"], "destroyed");
    let output = child.wait_with_output().expect("wait for rhetsim");
    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let metrics_file = run_dir.join("metrics.json");
    let metrics_text = std::fs::read_to_string(&metrics_file).expect("read metrics.json");
    let metrics_value: Value = serde_json::from_str(&metrics_text).expect("parse metrics.json");
    assert_eq!(
        &metrics_value, result,
        "on-demand result must match metrics.json"
    );
    let checker_text =
        std::fs::read_to_string(run_dir.join("checker.json")).expect("read checker.json");
    let checker: Value = serde_json::from_str(&checker_text).expect("parse checker.json");
    assert_eq!(checker["schema_version"], 1);
    assert_eq!(checker["mode"], "warn");
    assert_eq!(checker["checked"], true);
    assert_eq!(checker["passed"], true);
    assert_eq!(checker["status"], "passed");
    assert_eq!(checker["violations"], json!([]));
    assert_eq!(checker["summary"]["total"], 0);

    let timeline_text =
        std::fs::read_to_string(run_dir.join("timeline.jsonl")).expect("read timeline.jsonl");
    let mut timeline_lines = timeline_text.lines();
    let header: Value = serde_json::from_str(timeline_lines.next().expect("timeline header"))
        .expect("parse timeline header");
    assert_eq!(header["schema_version"], 1);
    let timeline_events: Vec<Value> = timeline_lines
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("parse timeline event"))
        .collect();
    let mut previous = (0u64, 0u64);
    for event in &timeline_events {
        let step = event["step"].as_u64().unwrap();
        let seq = event["seq"].as_u64().unwrap();
        assert!((step, seq) >= previous);
        previous = (step, seq);
    }
    let shutdown_command = timeline_events
        .iter()
        .find(|event| {
            event["kind"] == "control.command"
                && event["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("name=shutdown"))
        })
        .expect("shutdown control.command event");
    assert_eq!(shutdown_command["correlation_id"], "cmd-2");
    let shutdown_id = shutdown_command["id"].as_u64().unwrap();
    let destroyed = timeline_events
        .iter()
        .find(|event| {
            event["kind"] == "session.state"
                && event["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("state=destroyed"))
        })
        .expect("destroyed session.state event");
    assert_eq!(destroyed["correlation_id"], "cmd-2");
    assert_eq!(destroyed["parent_id"], json!(shutdown_id));
    assert!(timeline_events.iter().any(|event| {
        event["kind"] == "control.completed"
            && event["correlation_id"] == "cmd-2"
            && event["parent_id"] == json!(shutdown_id)
    }));
    assert!(timeline_events
        .iter()
        .any(|event| event["kind"] == "checker.result" && event["correlation_id"] == "checker"));
    assert!(timeline_events.iter().any(|event| {
        event["kind"] == "metrics.snapshot" && event["correlation_id"] == "metrics"
    }));

    let evidence_text =
        std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence.json");
    let evidence: Value = serde_json::from_str(&evidence_text).expect("parse evidence.json");
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["session"]["exit_status"], "ok");
    assert_eq!(evidence["metrics"]["path"], "metrics.json");
    assert_eq!(evidence["timeline"]["path"], "timeline.jsonl");
    assert_eq!(evidence["timeline"]["events"], json!(timeline_events.len()));
    assert_eq!(
        evidence["timeline"]["canonical"],
        json!(timeline_events
            .iter()
            .filter(|event| event["observed"] == json!(false))
            .count())
    );
    assert_eq!(
        evidence["timeline"]["observed"],
        json!(timeline_events
            .iter()
            .filter(|event| event["observed"] == json!(true))
            .count())
    );
    assert_eq!(evidence["timeline"]["digest"], header["canonical_digest"]);
    assert_eq!(evidence["metrics"]["units"], 1);
    assert_eq!(evidence["metrics"]["digest"], metrics_value["digest"]);
    assert_eq!(evidence["metrics"]["canonical_samples"], 6);
    assert_eq!(evidence["metrics"]["observed_samples"], 0);
    assert_eq!(evidence["checker"]["mode"], "warn");
    assert_eq!(evidence["checker"]["status"], "passed");
    assert_eq!(evidence["checker"]["violations"], 0);

    let artifacts = evidence["artifacts"].as_array().expect("artifacts");
    let timeline_file = run_dir.join("timeline.jsonl");
    for (path, file) in [
        ("metrics.json", metrics_file.clone()),
        ("checker.json", run_dir.join("checker.json")),
        ("timeline.jsonl", timeline_file),
        ("report.md", run_dir.join("report.md")),
    ] {
        let artifact = artifacts
            .iter()
            .find(|artifact| artifact["path"] == path)
            .unwrap_or_else(|| panic!("missing artifact {path}"));
        let bytes = std::fs::read(&file).expect("read artifact");
        let raw_record = evidence
            .get("observed")
            .and_then(|observed| observed.get("artifacts"))
            .and_then(Value::as_array)
            .and_then(|artifacts| artifacts.iter().find(|raw| raw["path"] == json!(path)));
        let (expected_bytes, expected_sha) = match raw_record {
            Some(raw) => (&raw["bytes"], &raw["sha256"]),
            None => (&artifact["bytes"], &artifact["sha256"]),
        };
        assert_eq!(expected_bytes, &json!(bytes.len() as u64));
        assert_eq!(
            expected_sha,
            &json!(rhetsim_core::digest::sha256_prefixed(&bytes))
        );
    }
    let report = std::fs::read_to_string(run_dir.join("report.md")).expect("read report.md");
    assert!(
        report.contains(
            "metrics: 1 unit(s), 6 descriptor(s), 6 canonical sample(s), 0 observed sample(s)"
        ),
        "{report}"
    );
    assert!(
        report.contains("checker: mode warn status **passed** violations 0"),
        "{report}"
    );
    assert!(
        report.contains(&format!("timeline: {} event(s)", timeline_events.len())),
        "{report}"
    );
    assert!(
        report.contains("`metrics.json`")
            && report.contains("`checker.json`")
            && report.contains("`timeline.jsonl`"),
        "{report}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

fn run_manifest_session_evidence(manifest: &str, label: &str) -> Value {
    let dir = std::env::temp_dir().join(format!("rhetsim-monitor-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let manifest_path = dir.join("manifest.toml");
    std::fs::write(&manifest_path, manifest).expect("write manifest");
    let run_dir = dir.join("run");

    let mut child = Command::new(support::cli_bin())
        .arg("run")
        .arg(&manifest_path)
        .arg("--monitor")
        .arg("stdio")
        .arg("--monitor-json")
        .arg("--run-dir")
        .arg(&run_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rhetsim");
    child
        .stdin
        .as_mut()
        .expect("piped stdin")
        .write_all(b"shutdown\n")
        .expect("write monitor command");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait for rhetsim");
    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let evidence = std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence");
    let value: Value = serde_json::from_str(&evidence).expect("parse evidence");
    let _ = std::fs::remove_dir_all(&dir);
    value
}

#[test]
fn deterministic_manifest_evidence_is_replayable() {
    let evidence = run_manifest_session_evidence(
        r#"name = "deterministic-evidence"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576

[[units]]
id = "npu0"
kind = "rhetsim-npu-selfdef"

[units.config]
base = 268435456
"#,
        "det",
    );
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["replayable"], true);
}

#[test]
fn free_running_manifest_evidence_is_not_replayable() {
    let evidence = run_manifest_session_evidence(
        r#"schema_version = 2
name = "free-running-evidence"

[[domains]]
id = "root"
execution = { local = "free_running" }

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[domains.units.config]
base = 2147483648
size = 1048576
"#,
        "free",
    );
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["replayable"], false);
}

#[test]
fn monitor_surfaces_guest_poweroff_and_finishes_session() {
    if !support::require_kvm("monitor guest poweroff CLI test") {
        return;
    }
    let dir = std::env::temp_dir().join(format!("rhetsim-monitor-poweroff-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let payload = dir.join("poweroff.bin");
    std::fs::write(&payload, com1_poweroff_payload(b"RHETSIM_POWEROFF\n")).expect("write payload");
    let run_dir = dir.join("run");
    let socket = dir.join("dev.sock");
    let output = Command::new(support::cli_bin())
        .arg("-machine")
        .arg("x86-kvm")
        .arg("-kernel")
        .arg(&payload)
        .arg("--dev-monitor")
        .arg(format!("unix:{}", socket.display()))
        .arg("--run-dir")
        .arg(&run_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run rhetsim monitor poweroff");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "rhetsim failed: {stderr}");
    assert!(stderr.contains("guest poweroff requested"), "{stderr}");
    let evidence: Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence.json"),
    )
    .expect("parse evidence.json");
    assert_eq!(evidence["complete"], true);
    assert_eq!(evidence["session"]["state"], "destroyed");
    assert_eq!(evidence["session"]["exit_status"], "ok");
    let timeline = std::fs::read_to_string(run_dir.join("timeline.jsonl")).expect("read timeline");
    let events: Vec<Value> = timeline
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("parse timeline event"))
        .collect();
    assert!(events
        .iter()
        .any(|event| event["kind"] == "session.guest_exit"
            && event["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("kind=poweroff"))));
    assert!(events.iter().any(|event| event["kind"] == "session.state"
        && event["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("state=shutting_down"))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn monitor_handles_sigint_and_sigterm_with_evidence_finalization() {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    for (label, signal) in [("sigint", 2), ("sigterm", 15)] {
        let dir = std::env::temp_dir().join(format!(
            "rhetsim-monitor-signal-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let manifest = dir.join("manifest.toml");
        std::fs::write(
            &manifest,
            r#"name = "monitor-signal"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576
"#,
        )
        .expect("write manifest");
        let run_dir = dir.join("run");
        let socket = dir.join("dev.sock");
        let child = Command::new(support::cli_bin())
            .arg("run")
            .arg(&manifest)
            .arg("--dev-monitor")
            .arg(format!("unix:{}", socket.display()))
            .arg("--run-dir")
            .arg(&run_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn rhetsim");
        wait_for_socket(&socket);
        // SAFETY: child.id() is this test's live child process and the
        // SIGINT/SIGTERM values are the platform constants used by libc.
        let sent = unsafe { kill(child.id() as i32, signal) };
        assert_eq!(sent, 0, "send signal {signal}");
        let output = child.wait_with_output().expect("wait for rhetsim");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{label}: {stderr}");
        assert!(stderr.contains("received signal"), "{label}: {stderr}");
        let evidence: Value = serde_json::from_str(
            &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence.json"),
        )
        .expect("parse evidence.json");
        assert_eq!(evidence["complete"], true, "{label}: {evidence}");
        assert_eq!(evidence["session"]["state"], "destroyed");
        assert_eq!(evidence["session"]["exit_status"], "ok");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
