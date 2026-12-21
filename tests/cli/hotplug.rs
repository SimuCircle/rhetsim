//! A7.4a — domain-bound virtio-pci slot through the developer monitor.

#[path = "../support/mod.rs"]
mod support;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-hotplug-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

const MANIFEST: &str = r#"name = "hotplug-pci"

[[templates]]
id = "virtio"
kind = "rhetsim-io-virtio-blk-pci"

[templates.config]
backend = "memory"
size = 4096

[[slots]]
id = "slot0"
template = "virtio"
domain = "root"
intx = 32
guest_requests = true

[slots.bdf]
bus = 1
device = 0
function = 0

[slots.window]
base = 0x40000000
size = 0x4000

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

[[buses.targets]]
unit = "dram0"
base = 2147483648
"#;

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
fn domain_bound_virtio_pci_slot_lifecycle() {
    let dir = temp_dir("monitor");
    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, MANIFEST).expect("write manifest");
    let (child, socket, run_dir) = spawn_monitor(&dir, &manifest);
    let stream = UnixStream::connect(&socket).expect("connect dev monitor");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut writer = stream;
    let mut events = Vec::new();

    let listed = call_args(
        &mut reader,
        &mut writer,
        1,
        "slot list",
        Value::Null,
        &mut events,
    );
    assert_eq!(listed["result"]["slots"][0]["domain"], "root", "{listed}");

    let plugged = call_args(
        &mut reader,
        &mut writer,
        2,
        "slot plug",
        json!(["slot0"]),
        &mut events,
    );
    assert_eq!(plugged["result"]["accepted"], true, "{plugged}");
    let status = call_args(
        &mut reader,
        &mut writer,
        3,
        "slot status",
        json!(["slot0"]),
        &mut events,
    );
    assert_eq!(status["result"]["presence"], "present", "{status}");
    assert_eq!(status["result"]["state"], "powered_off", "{status}");

    for (id, command, args, expected) in [
        (4, "slot power", json!(["slot0", "on"]), "active"),
        (5, "slot attention", json!(["slot0", "assert"]), "active"),
        (6, "slot power", json!(["slot0", "off"]), "powered_off"),
    ] {
        let response = call_args(&mut reader, &mut writer, id, command, args, &mut events);
        assert_eq!(response["result"]["accepted"], true, "{response}");
        let status = call_args(
            &mut reader,
            &mut writer,
            id + 100,
            "slot status",
            json!(["slot0"]),
            &mut events,
        );
        assert_eq!(status["result"]["state"], expected, "{status}");
    }

    let unplugged = call_args(
        &mut reader,
        &mut writer,
        7,
        "slot unplug",
        json!(["slot0"]),
        &mut events,
    );
    assert_eq!(unplugged["result"]["accepted"], true, "{unplugged}");
    let status = call_args(
        &mut reader,
        &mut writer,
        8,
        "slot status",
        json!(["slot0"]),
        &mut events,
    );
    assert_eq!(status["result"]["presence"], "absent", "{status}");

    let shutdown = call_args(
        &mut reader,
        &mut writer,
        9,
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

    for kind in [
        "slot.plug.completed",
        "slot.power.completed",
        "slot.attention.completed",
        "slot.unplug.completed",
    ] {
        assert!(
            events.iter().any(|event| event["event"] == kind
                && event["detail"]
                    .as_str()
                    .unwrap_or("")
                    .contains("slot=slot0")),
            "missing {kind}: {events:?}"
        );
    }
    let evidence: Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    let history = evidence["slots"]["history"].as_array().unwrap();
    assert!(history
        .iter()
        .any(|entry| entry["action"] == "plug" && entry["outcome"] == "completed"));
    assert!(history
        .iter()
        .any(|entry| entry["action"] == "unplug" && entry["outcome"] == "completed"));
    let _ = std::fs::remove_dir_all(&dir);
}
