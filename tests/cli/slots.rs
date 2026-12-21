//! A7.3a — developer-monitor slot/component dynamic topology end to end.

#[path = "../support/mod.rs"]
mod support;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("rhetsim-slots-{label}-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

const MANIFEST: &str = r#"name = "slot-demo"

[[templates]]
id = "endpoint"
kind = "rhetsim-misc-hotplug-endpoint"

[[templates]]
id = "pending-endpoint"
kind = "rhetsim-misc-hotplug-endpoint"

[templates.config]
quiesce = "pending"

[[slots]]
id = "slot0"
template = "endpoint"
intx = 7

[slots.bdf]
bus = 1
device = 0
function = 0

[slots.window]
base = 0x10000000
size = 0x1000

[[slots]]
id = "slot1"
template = "pending-endpoint"
intx = 8

[slots.bdf]
bus = 2
device = 0
function = 0

[slots.window]
base = 0x10002000
size = 0x1000

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = []
targets = []
"#;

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

fn spawn_monitor(dir: &Path, manifest: &Path) -> (Child, PathBuf, PathBuf) {
    let run_dir = dir.join("run");
    let socket = dir.join("dev.sock");
    let child = Command::new(support::cli_bin())
        .arg("run")
        .arg(manifest)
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
    (child, socket, run_dir)
}

fn connect(socket: &Path) -> (BufReader<UnixStream>, UnixStream) {
    let stream = UnixStream::connect(socket).expect("connect dev monitor");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    let reader = BufReader::new(stream.try_clone().expect("clone dev stream"));
    (reader, stream)
}

fn call_args(
    reader: &mut BufReader<UnixStream>,
    writer: &mut UnixStream,
    id: u64,
    command: &str,
    args: Value,
    events: &mut Vec<Value>,
) -> Value {
    writeln!(
        writer,
        "{}",
        json!({ "id": id, "command": command, "args": args })
    )
    .expect("write dev request");
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("read dev response");
        assert!(
            !line.is_empty(),
            "dev monitor closed while waiting for id {id} ({command})"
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

#[test]
fn manifest_validate_and_expanded_inspect_show_slots() {
    let dir = temp_dir("manifest");
    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, MANIFEST).expect("write manifest");
    let path = manifest.to_str().unwrap();
    let valid = run_cli(&["validate", path]);
    assert_eq!(valid.status.code(), Some(0), "{}", stderr(&valid));
    assert!(
        stdout(&valid).contains("valid: slot-demo"),
        "{}",
        stdout(&valid)
    );
    let expanded = run_cli(&["inspect", path, "--print-expanded"]);
    assert_eq!(expanded.status.code(), Some(0), "{}", stderr(&expanded));
    let text = stdout(&expanded);
    assert!(text.contains("[[slots]]"), "{text}");
    assert!(text.contains("slot0"), "{text}");
    assert!(text.contains("[[slot_templates]]"), "{text}");
}

#[test]
fn dev_monitor_slot_and_component_commands_emit_events_and_evidence() {
    let dir = temp_dir("monitor");
    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, MANIFEST).expect("write manifest");
    let (child, socket, run_dir) = spawn_monitor(&dir, &manifest);
    let (mut reader, mut writer) = connect(&socket);
    let mut events = Vec::new();

    let listed = call_args(
        &mut reader,
        &mut writer,
        1,
        "slot list",
        Value::Null,
        &mut events,
    );
    assert_eq!(
        listed["result"]["slots"].as_array().unwrap().len(),
        2,
        "{listed}"
    );
    assert_eq!(listed["result"]["slots"][0]["id"], "slot0");
    assert_eq!(listed["result"]["slots"][0]["presence"], "absent");
    assert_eq!(listed["result"]["slots"][0]["state"], "absent");
    assert_eq!(listed["result"]["slots"][0]["bdf"]["bus"], 1);
    assert_eq!(listed["result"]["slots"][0]["intx"], 7);

    let status = call_args(
        &mut reader,
        &mut writer,
        2,
        "slot status",
        json!({"slot": "slot0"}),
        &mut events,
    );
    assert_eq!(status["result"]["id"], "slot0", "{status}");

    let added = call_args(
        &mut reader,
        &mut writer,
        3,
        "component add",
        json!({"slot": "slot0", "template": "endpoint"}),
        &mut events,
    );
    assert_eq!(added["result"]["accepted"], true, "{added}");
    assert_eq!(added["result"]["action"], "plug", "{added}");
    let request_id = added["result"]["request_id"].as_u64().unwrap();

    let duplicate = call_args(
        &mut reader,
        &mut writer,
        4,
        "slot plug",
        json!(["slot0"]),
        &mut events,
    );
    assert_eq!(duplicate["result"]["accepted"], false, "{duplicate}");

    let status = call_args(
        &mut reader,
        &mut writer,
        5,
        "slot status",
        json!(["slot0"]),
        &mut events,
    );
    assert_eq!(status["result"]["presence"], "present", "{status}");
    assert_eq!(status["result"]["state"], "powered_off", "{status}");
    assert_eq!(
        status["result"]["child_kind"],
        "rhetsim-misc-hotplug-endpoint"
    );

    let power = call_args(
        &mut reader,
        &mut writer,
        6,
        "slot power",
        json!(["slot0", "on"]),
        &mut events,
    );
    assert_eq!(power["result"]["accepted"], true, "{power}");
    let status = call_args(
        &mut reader,
        &mut writer,
        7,
        "slot status",
        json!({"slot": "slot0"}),
        &mut events,
    );
    assert_eq!(status["result"]["power"], "on", "{status}");
    assert_eq!(status["result"]["state"], "active", "{status}");

    let attention = call_args(
        &mut reader,
        &mut writer,
        8,
        "slot attention",
        json!({"slot": "slot0", "asserted": true}),
        &mut events,
    );
    assert_eq!(attention["result"]["accepted"], true, "{attention}");
    let status = call_args(
        &mut reader,
        &mut writer,
        9,
        "slot status",
        json!({"slot": "slot0"}),
        &mut events,
    );
    assert_eq!(status["result"]["attention"], "asserted", "{status}");

    let removed = call_args(
        &mut reader,
        &mut writer,
        10,
        "component del",
        json!({"slot": "slot0"}),
        &mut events,
    );
    assert_eq!(removed["result"]["accepted"], true, "{removed}");
    let status = call_args(
        &mut reader,
        &mut writer,
        11,
        "slot status",
        json!({"slot": "slot0"}),
        &mut events,
    );
    assert_eq!(status["result"]["presence"], "absent", "{status}");
    assert_eq!(status["result"]["power"], "off", "{status}");
    assert_eq!(status["result"]["attention"], "idle", "{status}");

    let plugged = call_args(
        &mut reader,
        &mut writer,
        12,
        "slot plug",
        json!(["slot1", "pending-endpoint"]),
        &mut events,
    );
    assert_eq!(plugged["result"]["accepted"], true, "{plugged}");
    let _ = call_args(
        &mut reader,
        &mut writer,
        13,
        "slot power",
        json!({"slot": "slot1", "state": "on"}),
        &mut events,
    );
    let forced = call_args(
        &mut reader,
        &mut writer,
        14,
        "slot unplug",
        json!({"slot": "slot1", "force": true}),
        &mut events,
    );
    assert_eq!(forced["result"]["accepted"], true, "{forced}");
    let status = call_args(
        &mut reader,
        &mut writer,
        15,
        "slot status",
        json!(["slot1"]),
        &mut events,
    );
    assert_eq!(status["result"]["presence"], "absent", "{status}");

    let shutdown = call_args(
        &mut reader,
        &mut writer,
        16,
        "shutdown",
        Value::Null,
        &mut events,
    );
    assert_eq!(shutdown["result"], "destroyed", "{shutdown}");
    drop(reader);
    drop(writer);
    let output = child.wait_with_output().expect("wait for monitor");
    assert!(
        output.status.success(),
        "monitor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(events.iter().any(|event| {
        event["event"] == "slot.plug.completed"
            && event["audience"] == "dev"
            && event["detail"]
                .as_str()
                .unwrap_or("")
                .contains("slot=slot0")
    }));
    assert!(events
        .iter()
        .any(|event| event["event"] == "slot.unplug.completed"
            && event["detail"]
                .as_str()
                .unwrap_or("")
                .contains("forced=true")));
    assert!(events
        .iter()
        .any(|event| event["event"] == "slot.power.completed"));
    assert!(events
        .iter()
        .any(|event| event["event"] == "slot.attention.completed"));

    let evidence: Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    assert_eq!(evidence["slots"]["initial"].as_array().unwrap().len(), 2);
    assert_eq!(evidence["slots"]["current"].as_array().unwrap().len(), 2);
    assert!(evidence["slots"]["current"]
        .as_array()
        .unwrap()
        .iter()
        .all(|slot| slot["presence"] == "absent"));
    let history = evidence["slots"]["history"].as_array().unwrap();
    assert!(history.iter().any(|entry| {
        entry["slot"] == "slot0"
            && entry["action"] == "plug"
            && entry["outcome"] == "completed"
            && entry["request_id"] == request_id
    }));
    assert!(history.iter().any(|entry| {
        entry["slot"] == "slot1" && entry["action"] == "unplug" && entry["forced"] == true
    }));
    let timeline = std::fs::read_to_string(run_dir.join("timeline.jsonl")).expect("read timeline");
    for kind in [
        "topology.slot",
        "slot.plug.completed",
        "slot.power.completed",
        "slot.attention.completed",
        "slot.unplug.completed",
    ] {
        assert!(
            timeline.contains(&format!("\"{kind}\"")),
            "timeline missing {kind}:\n{timeline}"
        );
    }
    let replay = run_cli(&[
        "run",
        manifest.to_str().expect("manifest path"),
        "--replay",
        run_dir
            .join("evidence.json")
            .to_str()
            .expect("evidence path"),
    ]);
    assert_eq!(replay.status.code(), Some(0), "{}", stderr(&replay));
    assert!(
        stdout(&replay).contains("replay: matched"),
        "{}",
        stdout(&replay)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dev_monitor_reports_no_slots_for_plain_manifest() {
    let dir = temp_dir("no-slots");
    let manifest = dir.join("manifest.toml");
    std::fs::write(
        &manifest,
        r#"name = "no-slots"
[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 2147483648
size = 1048576
"#,
    )
    .expect("write manifest");
    let (child, socket, _run_dir) = spawn_monitor(&dir, &manifest);
    let (mut reader, mut writer) = connect(&socket);
    let mut events = Vec::new();
    let listed = call_args(
        &mut reader,
        &mut writer,
        1,
        "slot list",
        Value::Null,
        &mut events,
    );
    let error = listed["error"].as_str().unwrap_or("");
    assert!(error.contains("no hotplug slots"), "{listed}");
    let shutdown = call_args(
        &mut reader,
        &mut writer,
        2,
        "shutdown",
        Value::Null,
        &mut events,
    );
    assert_eq!(shutdown["result"], "destroyed", "{shutdown}");
    drop(reader);
    drop(writer);
    let output = child.wait_with_output().expect("wait for monitor");
    assert!(output.status.success());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn slot_controller_advances_once_per_session_step() {
    let dir = temp_dir("single-step");
    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, MANIFEST).expect("write manifest");
    let (child, socket, run_dir) = spawn_monitor(&dir, &manifest);
    let (mut reader, mut writer) = connect(&socket);
    let mut events = Vec::new();

    let plugged = call_args(
        &mut reader,
        &mut writer,
        1,
        "slot plug",
        json!(["slot1", "pending-endpoint"]),
        &mut events,
    );
    assert_eq!(plugged["result"]["accepted"], true, "{plugged}");
    let unplugged = call_args(
        &mut reader,
        &mut writer,
        2,
        "slot unplug",
        json!({"slot": "slot1"}),
        &mut events,
    );
    assert_eq!(unplugged["result"]["accepted"], true, "{unplugged}");
    std::thread::sleep(Duration::from_millis(100));
    let status = call_args(
        &mut reader,
        &mut writer,
        3,
        "slot status",
        json!(["slot1"]),
        &mut events,
    );
    assert_eq!(status["result"]["presence"], "present", "{status}");
    let shutdown = call_args(
        &mut reader,
        &mut writer,
        4,
        "shutdown",
        Value::Null,
        &mut events,
    );
    assert_eq!(shutdown["result"], "destroyed", "{shutdown}");
    drop(reader);
    drop(writer);
    let output = child.wait_with_output().expect("wait for monitor");
    assert!(
        output.status.success(),
        "monitor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let timeline = std::fs::read_to_string(run_dir.join("timeline.jsonl")).expect("read timeline");
    let timeline_events: Vec<Value> = timeline
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("parse timeline event"))
        .collect();
    let unplug_command = timeline_events
        .iter()
        .find(|event| {
            event["kind"] == "control.command"
                && event["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("name=slot unplug"))
        })
        .expect("slot unplug command event");
    let error = timeline_events
        .iter()
        .find(|event| {
            event["kind"] == "slot.error"
                && event["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("slot=slot1"))
        })
        .expect("slot unplug timeout completion");
    let command_step = unplug_command["step"].as_u64().unwrap();
    let error_step = error["step"].as_u64().unwrap();
    assert_eq!(
        error_step,
        command_step + 3,
        "quiesce timeout of 4 steps must take exactly 4 session steps: {timeline}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
