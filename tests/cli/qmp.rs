//! CLI-UX P2.C — local QMP compatibility frontend wiring.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[path = "../support/mod.rs"]
mod support;

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("rhetsim-qmp-{label}-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

const MANIFEST: &str = r#"name = "qmp-demo"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576
"#;

fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("QMP socket {} was not created", path.display());
}

fn spawn_qmp(dir: &Path) -> (Child, PathBuf, PathBuf) {
    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, MANIFEST).expect("write manifest");
    let run_dir = dir.join("run");
    let socket = dir.join("qmp.sock");
    let child = Command::new(support::rhetsim_bin())
        .arg("run")
        .arg(&manifest)
        .arg("--qmp")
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

struct QmpClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    events: Vec<Value>,
}

impl QmpClient {
    fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).expect("connect QMP socket");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let reader = BufReader::new(stream.try_clone().expect("clone stream"));
        Self {
            reader,
            writer: stream,
            events: Vec::new(),
        }
    }

    fn read_line(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).expect("read QMP response");
        assert!(!line.is_empty(), "QMP connection closed unexpectedly");
        serde_json::from_str(line.trim()).unwrap_or_else(|error| {
            panic!("invalid QMP JSON line {line:?}: {error}");
        })
    }

    fn greeting(&mut self) -> Value {
        self.read_line()
    }

    fn command(&mut self, execute: &str, arguments: Value) -> Value {
        writeln!(
            self.writer,
            "{}",
            json!({"execute": execute, "arguments": arguments})
        )
        .expect("write QMP command");
        self.writer.flush().expect("flush QMP command");
        loop {
            let value = self.read_line();
            if value.get("event").is_some() {
                self.events.push(value);
                continue;
            }
            return value;
        }
    }

    fn wait_for_event(&mut self, name: &str) -> Value {
        for (index, event) in self.events.iter().enumerate() {
            if event["event"] == name {
                return self.events.remove(index);
            }
        }
        loop {
            let value = self.read_line();
            if value.get("event").is_some() {
                if value["event"] == name {
                    return value;
                }
                self.events.push(value);
                continue;
            }
            panic!("expected QMP event {name}, got response {value}");
        }
    }
}

fn assert_event_shape(event: &Value) {
    assert!(event["timestamp"]["seconds"].as_u64().is_some());
    assert!(event["timestamp"]["microseconds"].as_u64().is_some());
    assert!(event["data"].is_object());
}

#[test]
fn qmp_maps_commands_and_events_to_the_session() {
    let dir = temp_dir("commands");
    let (child, socket, run_dir) = spawn_qmp(&dir);
    let mode = std::fs::metadata(&socket)
        .expect("stat QMP socket")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "QMP socket must be owner-only");

    let mut client = QmpClient::connect(&socket);
    let greeting = client.greeting();
    assert_eq!(greeting["QMP"]["version"]["package"], "rhetsim");
    assert_eq!(greeting["QMP"]["version"]["qemu"]["major"], 8);
    assert_eq!(greeting["QMP"]["capabilities"], json!([]));

    assert_eq!(
        client.command("qmp_capabilities", Value::Null)["return"],
        json!({})
    );
    let version = client.command("query-version", Value::Null);
    assert_eq!(version["return"]["package"], "rhetsim");

    let commands = client.command("query-commands", Value::Null);
    let names: Vec<&str> = commands["return"]
        .as_array()
        .expect("query-commands list")
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect();
    for name in [
        "qmp_capabilities",
        "query-status",
        "query-version",
        "query-commands",
        "stop",
        "cont",
        "quit",
        "system_powerdown",
    ] {
        assert!(
            names.contains(&name),
            "query-commands missing {name}: {names:?}"
        );
    }
    let unknown = client.command("bogus-command", Value::Null);
    assert_eq!(unknown["error"]["class"], "CommandNotFound");

    let status = client.command("query-status", Value::Null);
    assert_eq!(status["return"]["status"], "running");
    assert_eq!(status["return"]["running"], true);
    assert_eq!(status["return"]["singlestep"], false);

    assert_eq!(client.command("stop", Value::Null)["return"], json!({}));
    let stop_event = client.wait_for_event("STOP");
    assert_event_shape(&stop_event);
    let status = client.command("query-status", Value::Null);
    assert_eq!(status["return"]["status"], "paused");
    assert_eq!(status["return"]["running"], false);

    assert_eq!(client.command("cont", Value::Null)["return"], json!({}));
    let resume_event = client.wait_for_event("RESUME");
    assert_event_shape(&resume_event);
    let status = client.command("query-status", Value::Null);
    assert_eq!(status["return"]["status"], "running");
    assert_eq!(status["return"]["running"], true);

    let reset = client.command("system_reset", Value::Null);
    assert_eq!(reset["error"]["class"], "CommandNotFound", "{reset}");
    assert!(
        reset["error"]["desc"]
            .as_str()
            .is_some_and(|desc| desc.contains("system_reset") && desc.contains("not supported")),
        "{reset}"
    );

    assert_eq!(client.command("quit", Value::Null)["return"], json!({}));
    let shutdown_event = client.wait_for_event("SHUTDOWN");
    assert_event_shape(&shutdown_event);

    let output = child.wait_with_output().expect("wait for rhetsim");
    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!socket.exists(), "QMP socket was not removed");
    let evidence: Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence.json"),
    )
    .expect("parse evidence.json");
    assert_eq!(evidence["session"]["state"], "destroyed");
    assert_eq!(evidence["complete"], true);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn qmp_powerdown_and_invalid_json_errors() {
    let dir = temp_dir("powerdown");
    let (child, socket, _run_dir) = spawn_qmp(&dir);
    let mut client = QmpClient::connect(&socket);
    client.greeting();

    writeln!(client.writer, "not json").expect("write invalid JSON");
    client.writer.flush().expect("flush invalid JSON");
    let invalid = client.read_line();
    assert_eq!(invalid["error"]["class"], "GenericError");

    assert_eq!(
        client.command("qmp_capabilities", Value::Null)["return"],
        json!({})
    );
    assert_eq!(
        client.command("system_powerdown", Value::Null)["return"],
        json!({})
    );
    let powerdown = client.wait_for_event("POWERDOWN");
    assert_event_shape(&powerdown);
    let shutdown = client.wait_for_event("SHUTDOWN");
    assert_event_shape(&shutdown);

    let output = child.wait_with_output().expect("wait for rhetsim");
    assert!(
        output.status.success(),
        "rhetsim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(dir);
}
