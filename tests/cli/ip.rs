//! A7.2 — CLI `ip` library commands, `--ip` startup loading and developer
//! monitor IP control-plane events/evidence.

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
    let dir = std::env::temp_dir().join(format!("rhetsim-ip-{label}-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn host_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn write_package(root: &Path, timer_config: Option<(&str, &str)>) -> PathBuf {
    let library = support::build_workspace_cdylib(
        "rhetsim-plugin-timer-fixture",
        "rhetsim_plugin_timer_fixture",
    );
    let package = root.join("fixture-ip");
    std::fs::create_dir_all(package.join("lib")).expect("create lib dir");
    std::fs::copy(
        &library,
        package.join("lib/librhetsim_plugin_timer_fixture.so"),
    )
    .expect("copy fixture library");
    let mut manifest = r#"schema_version = 1
name = "fixture-plugin-timer"
version = "0.1.0"
abi = "1.0"
license = "MIT"
source = "cli-test"

[[class]]
kind = "fixture-plugin-timer"
"#
    .to_string();
    if let Some((relative, contents)) = timer_config {
        let config_path = package.join(relative);
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent).expect("create config dir");
        }
        std::fs::write(&config_path, contents).expect("write config");
        manifest.push_str(&format!("config = \"{relative}\"\n"));
    }
    manifest.push_str(&format!(
        r#"
[[class]]
kind = "fixture-plugin-dma"

[[library]]
platform = "{}"
path = "lib/librhetsim_plugin_timer_fixture.so"
"#,
        host_platform()
    ));
    std::fs::write(package.join("ip.toml"), manifest).expect("write ip.toml");
    package
}

fn run_cli_env(ip_root: &Path, args: &[&str]) -> Output {
    Command::new(support::cli_bin())
        .env("RHETSIM_IP_DIR", ip_root)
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

const PLUGIN_MANIFEST: &str = r#"name = "ip-cli"

[[units]]
id = "timer0"
kind = "fixture-plugin-timer"

[units.config]
period_ns = 1000

[[units]]
id = "dma0"
kind = "fixture-plugin-dma"

[[units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["dma0"]
targets = [
  { unit = "timer0", base = 0x1000, size = 0x100 },
  { unit = "plic0", base = 0x0c000000, size = 0x400000 },
]

[[buses]]
kind = "irq"
id = "irq-bus"
connections = [{ from = "timer0", to = "plic0", irq = 1 }]
"#;

const SIMPLE_MANIFEST: &str = r#"name = "ip-monitor"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[units.config]
base = 2147483648
size = 1048576
"#;

const RUNTIME_IP_MANIFEST: &str = r#"name = "ip-runtime-hotplug"

[[domain_templates]]
id = "ipdom"
pcie_function = "func0"

[domain_templates.ready]
boundary = "chan0"
register = 0
value = 1
window_base = 0x10000000
window_size = 0x1000
timeout_steps = 8

[[domain_templates.units]]
id = "func0"
kind = "rhetsim-io-virtio-blk-pci"
[domain_templates.units.config]
backend = "memory"
size = 4096

[[domain_templates.units]]
id = "ready0"
kind = "rhetsim-misc-hotplug-ready"
[domain_templates.units.config]
after_polls = 1
value = 1

[[domain_templates.units]]
id = "inner_mem"
kind = "rhetsim-mem-dram"
[domain_templates.units.config]
base = 536870912
size = 4096

[[domain_templates.units]]
id = "dma0"
kind = "fixture-plugin-dma"

[[domain_templates.buses]]
kind = "mem"
id = "dom-bus"
initiators = ["func0", "dma0"]

[[domain_templates.buses.targets]]
unit = "inner_mem"
base = 536870912

[[domain_templates.buses.targets]]
unit = "dma0"
base = 536875008
size = 256

[[slots]]
id = "slot0"
template = "ipdom"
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

#[test]
fn cli_ip_install_list_preload_and_remove() {
    let dir = temp_dir("cli");
    let ip_root = dir.join("ip-root");
    let package = write_package(&dir, None);
    let package_str = package.to_str().unwrap();

    let installed = run_cli_env(&ip_root, &["ip", "install", package_str, "--json"]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    let payload: Value = serde_json::from_str(&stdout(&installed)).expect("install JSON");
    assert_eq!(payload["package"]["name"], "fixture-plugin-timer");
    assert_eq!(payload["package"]["version"], "0.1.0");
    assert_eq!(payload["already_installed"], false);
    assert_eq!(payload["package"]["classes"].as_array().unwrap().len(), 2);
    assert!(payload["package"]["digest"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert_eq!(payload["package"]["license"], "MIT");
    assert_eq!(payload["package"]["source"], "cli-test");

    let listed = run_cli_env(&ip_root, &["ip", "list", "--json"]);
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    let listed: Value = serde_json::from_str(&stdout(&listed)).expect("list JSON");
    assert_eq!(listed["installed"].as_array().unwrap().len(), 1);
    assert_eq!(listed["installed"][0]["name"], "fixture-plugin-timer");

    let units = run_cli_env(
        &ip_root,
        &[
            "--ip",
            "fixture-plugin-timer@0.1.0",
            "--list-units",
            "--json",
        ],
    );
    assert_eq!(units.status.code(), Some(0), "{}", stderr(&units));
    let units: Vec<Value> = serde_json::from_str(&stdout(&units)).expect("units JSON");
    let timer = units
        .iter()
        .find(|unit| unit["kind"] == "fixture-plugin-timer")
        .expect("timer class from IP library");
    assert_eq!(timer["source"], "external");
    let dma = units
        .iter()
        .find(|unit| unit["kind"] == "fixture-plugin-dma")
        .expect("dma class from IP library");
    assert_eq!(dma["source"], "external");

    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, PLUGIN_MANIFEST).expect("write manifest");
    let manifest_str = manifest.to_str().unwrap();
    let validated = run_cli_env(
        &ip_root,
        &[
            "--ip",
            "fixture-plugin-timer@0.1.0",
            "validate",
            manifest_str,
        ],
    );
    assert_eq!(validated.status.code(), Some(0), "{}", stderr(&validated));
    assert!(
        stdout(&validated).contains("valid: ip-cli"),
        "{}",
        stdout(&validated)
    );
    let run = run_cli_env(
        &ip_root,
        &[
            "--ip",
            "fixture-plugin-timer@0.1.0",
            "run",
            manifest_str,
            "--batch",
        ],
    );
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));

    let removed = run_cli_env(
        &ip_root,
        &["ip", "remove", "fixture-plugin-timer@0.1.0", "--json"],
    );
    assert_eq!(removed.status.code(), Some(0), "{}", stderr(&removed));
    let removed: Value = serde_json::from_str(&stdout(&removed)).expect("remove JSON");
    assert_eq!(removed["removed"]["name"], "fixture-plugin-timer");
    let listed = run_cli_env(&ip_root, &["ip", "list", "--json"]);
    let listed: Value = serde_json::from_str(&stdout(&listed)).expect("list JSON");
    assert!(listed["installed"].as_array().unwrap().is_empty());

    let missing = run_cli_env(
        &ip_root,
        &[
            "--error-json",
            "--ip",
            "fixture-plugin-timer@0.1.0",
            "--list-units",
        ],
    );
    assert_eq!(missing.status.code(), Some(1), "{}", stderr(&missing));
    let error: Value = serde_json::from_str(&stderr(&missing)).expect("error JSON");
    assert_eq!(error["error"]["kind"], "runtime");
    assert!(error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not installed"));

    let bad_package = write_package(&dir, Some(("conformance/bad.json", "{\"unknown\":1}")));
    let bad = run_cli_env(
        &ip_root,
        &[
            "--error-json",
            "ip",
            "install",
            bad_package.to_str().unwrap(),
        ],
    );
    assert_eq!(bad.status.code(), Some(1), "{}", stderr(&bad));
    let error: Value = serde_json::from_str(&stderr(&bad)).expect("error JSON");
    assert!(error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("conformance failed"));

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

fn spawn_monitor(
    dir: &Path,
    manifest: &Path,
    ip_root: &Path,
    preload: Option<&str>,
) -> (Child, PathBuf, PathBuf) {
    let run_dir = dir.join("run");
    let socket = dir.join("dev.sock");
    let mut command = Command::new(support::cli_bin());
    command
        .arg("run")
        .arg(manifest)
        .arg("--dev-monitor")
        .arg(format!("unix:{}", socket.display()))
        .arg("--run-dir")
        .arg(&run_dir)
        .env("RHETSIM_IP_DIR", ip_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(spec) = preload {
        command.arg("--ip").arg(spec);
    }
    let child = command.spawn().expect("spawn rhetsim");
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
fn dev_monitor_installs_loads_unloads_and_records_events_evidence() {
    let dir = temp_dir("monitor");
    let ip_root = dir.join("ip-root");
    let package = write_package(&dir, None);
    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, SIMPLE_MANIFEST).expect("write manifest");
    let (child, socket, run_dir) = spawn_monitor(&dir, &manifest, &ip_root, None);
    let (mut reader, mut writer) = connect(&socket);
    let mut events = Vec::new();

    let empty = call_args(
        &mut reader,
        &mut writer,
        1,
        "ip list",
        Value::Null,
        &mut events,
    );
    assert_eq!(empty["result"]["installed"].as_array().unwrap().len(), 0);
    assert_eq!(empty["result"]["loaded"].as_array().unwrap().len(), 0);

    let installed = call_args(
        &mut reader,
        &mut writer,
        2,
        "ip install",
        json!({"path": package.to_str().unwrap()}),
        &mut events,
    );
    assert_eq!(
        installed["result"]["package"]["name"], "fixture-plugin-timer",
        "{installed}"
    );
    assert_eq!(installed["result"]["already_installed"], false);

    let loaded = call_args(
        &mut reader,
        &mut writer,
        3,
        "ip load",
        json!({"spec": "fixture-plugin-timer@0.1.0"}),
        &mut events,
    );
    assert_eq!(loaded["result"]["name"], "fixture-plugin-timer", "{loaded}");
    assert_eq!(loaded["result"]["classes"].as_array().unwrap().len(), 2);

    let unloaded = call_args(
        &mut reader,
        &mut writer,
        4,
        "ip unload",
        json!({"spec": "fixture-plugin-timer"}),
        &mut events,
    );
    assert_eq!(
        unloaded["result"]["name"], "fixture-plugin-timer",
        "{unloaded}"
    );

    let status = call_args(
        &mut reader,
        &mut writer,
        5,
        "status",
        Value::Null,
        &mut events,
    );
    assert_eq!(status["result"]["state"], "running", "{status}");

    let removed = call_args(
        &mut reader,
        &mut writer,
        6,
        "ip remove",
        json!({"spec": "fixture-plugin-timer@0.1.0"}),
        &mut events,
    );
    assert_eq!(
        removed["result"]["name"], "fixture-plugin-timer",
        "{removed}"
    );

    let shutdown = call_args(
        &mut reader,
        &mut writer,
        7,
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
    assert!(events
        .iter()
        .any(|event| event["event"] == "ip.loaded" && event["audience"] == "dev"));
    assert!(events
        .iter()
        .any(|event| event["event"] == "ip.unloaded" && event["audience"] == "dev"));

    let evidence_path = run_dir.join("evidence.json");
    let evidence: Value =
        serde_json::from_str(&std::fs::read_to_string(&evidence_path).expect("read evidence"))
            .expect("parse evidence");
    assert_eq!(evidence["ips"]["loaded"].as_array().unwrap().len(), 0);
    assert_eq!(evidence["ips"]["packages"].as_array().unwrap().len(), 1);
    assert_eq!(
        evidence["ips"]["packages"][0]["name"],
        "fixture-plugin-timer"
    );
    assert_eq!(evidence["ips"]["packages"][0]["license"], "MIT");
    assert!(
        evidence["ips"]["packages"][0]["classes"][0]["conformance_digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    let actions: Vec<&str> = evidence["ips"]["audit"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, vec!["install", "remove"]);
    let timeline = std::fs::read_to_string(run_dir.join("timeline.jsonl")).expect("read timeline");
    assert!(timeline.contains("\"ip.loaded\""), "{timeline}");
    assert!(timeline.contains("\"ip.unloaded\""), "{timeline}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dev_monitor_rejects_unload_of_package_with_live_instances() {
    let dir = temp_dir("busy");
    let ip_root = dir.join("ip-root");
    let package = write_package(&dir, None);
    let installed = run_cli_env(&ip_root, &["ip", "install", package.to_str().unwrap()]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, PLUGIN_MANIFEST).expect("write manifest");
    let (child, socket, run_dir) = spawn_monitor(
        &dir,
        &manifest,
        &ip_root,
        Some("fixture-plugin-timer@0.1.0"),
    );
    let (mut reader, mut writer) = connect(&socket);
    let mut events = Vec::new();

    let listed = call_args(
        &mut reader,
        &mut writer,
        1,
        "ip list",
        Value::Null,
        &mut events,
    );
    assert_eq!(listed["result"]["installed"].as_array().unwrap().len(), 1);
    assert_eq!(listed["result"]["loaded"].as_array().unwrap().len(), 1);

    let rejected = call_args(
        &mut reader,
        &mut writer,
        2,
        "ip unload",
        json!({"spec": "fixture-plugin-timer@0.1.0"}),
        &mut events,
    );
    let error = rejected["error"].as_str().unwrap_or("");
    assert!(error.contains("live instance"), "{rejected}");
    assert!(
        error.contains("fixture-plugin-timer (1 live)"),
        "{rejected}"
    );
    assert!(error.contains("fixture-plugin-dma (1 live)"), "{rejected}");

    let status = call_args(
        &mut reader,
        &mut writer,
        3,
        "status",
        Value::Null,
        &mut events,
    );
    assert_eq!(status["result"]["state"], "running", "{status}");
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
    let evidence: Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    assert_eq!(evidence["ips"]["loaded"].as_array().unwrap().len(), 1);
    assert_eq!(evidence["ips"]["loaded"][0]["name"], "fixture-plugin-timer");
    assert_eq!(evidence["ips"]["loaded"][0]["version"], "0.1.0");
    assert!(evidence["ips"]["loaded"][0]["digest"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert_eq!(evidence["ips"]["loaded"][0]["abi"], "1.0");
    assert_eq!(evidence["ips"]["loaded"][0]["license"], "MIT");
    let timeline = std::fs::read_to_string(run_dir.join("timeline.jsonl")).expect("read timeline");
    assert!(timeline.contains("\"ip.loaded\""), "{timeline}");
    assert!(timeline.contains("origin=startup"), "{timeline}");
    assert!(!timeline.contains("\"ip.unloaded\""), "{timeline}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scenario_ip_references_are_gated_and_versions_recorded() {
    let dir = temp_dir("scenario-ip");
    let ip_root = dir.join("ip-root");
    let package = write_package(&dir, None);
    let installed = run_cli_env(&ip_root, &["ip", "install", package.to_str().unwrap()]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));

    let scenario = dir.join("scenario.toml");
    std::fs::write(
        &scenario,
        format!(
            "{PLUGIN_MANIFEST}\n[scenario]\nschema_version = 1\nips = [\"fixture-plugin-timer@0.1.0\"]\n"
        ),
    )
    .expect("write scenario");
    let scenario_str = scenario.to_str().unwrap();

    let missing = run_cli_env(&ip_root, &["run", scenario_str, "--batch"]);
    assert_eq!(missing.status.code(), Some(1), "{}", stderr(&missing));
    let message = stderr(&missing);
    assert!(
        message.contains("scenario requires IP package(s) not loaded"),
        "{message}"
    );
    assert!(message.contains("fixture-plugin-timer@0.1.0"), "{message}");
    assert!(message.contains("--ip <name@version>"), "{message}");

    let ok = run_cli_env(
        &ip_root,
        &[
            "--ip",
            "fixture-plugin-timer@0.1.0",
            "run",
            scenario_str,
            "--batch",
        ],
    );
    assert_eq!(ok.status.code(), Some(0), "{}", stderr(&ok));

    let run_dir = dir.join("run");
    let mut child = Command::new(support::cli_bin())
        .env("RHETSIM_IP_DIR", &ip_root)
        .args([
            "--ip",
            "fixture-plugin-timer@0.1.0",
            "run",
            scenario_str,
            "--monitor",
            "stdio",
            "--monitor-json",
            "--run-dir",
            run_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn scenario run");
    child
        .stdin
        .as_mut()
        .expect("piped stdin")
        .write_all(b"shutdown\n")
        .expect("write shutdown");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait for scenario run");
    assert!(
        output.status.success(),
        "scenario run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let evidence: Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    let loaded = evidence["ips"]["loaded"].as_array().expect("loaded IPs");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0]["name"], "fixture-plugin-timer");
    assert_eq!(loaded[0]["version"], "0.1.0");
    assert!(loaded[0]["digest"].as_str().unwrap().starts_with("sha256:"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn replay_preserves_ip_session_commands_and_evidence() {
    let dir = temp_dir("replay-load");
    let ip_root = dir.join("ip-root");
    let package = write_package(&dir, None);
    let installed = run_cli_env(&ip_root, &["ip", "install", package.to_str().unwrap()]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, SIMPLE_MANIFEST).expect("write manifest");
    let (child, socket, run_dir) = spawn_monitor(&dir, &manifest, &ip_root, None);
    let (mut reader, mut writer) = connect(&socket);
    let mut events = Vec::new();
    for (id, command, args) in [
        (1, "ip list", Value::Null),
        (2, "ip load", json!({"spec": "fixture-plugin-timer@0.1.0"})),
        (3, "ip list", Value::Null),
        (
            4,
            "ip unload",
            json!({"spec": "fixture-plugin-timer@0.1.0"}),
        ),
        (5, "shutdown", Value::Null),
    ] {
        let response = call_args(&mut reader, &mut writer, id, command, args, &mut events);
        assert!(response.get("error").is_none(), "{command}: {response}");
    }
    drop(reader);
    drop(writer);
    let output = child.wait_with_output().expect("wait for monitor");
    assert!(
        output.status.success(),
        "monitor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let evidence_path = run_dir.join("evidence.json");
    let evidence: Value =
        serde_json::from_str(&std::fs::read_to_string(&evidence_path).expect("read evidence"))
            .expect("parse evidence");
    assert_eq!(
        evidence["ips"]["packages"].as_array().unwrap().len(),
        1,
        "{evidence}"
    );
    let replay = run_cli_env(
        &ip_root,
        &[
            "run",
            manifest.to_str().unwrap(),
            "--replay",
            evidence_path.to_str().unwrap(),
        ],
    );
    assert!(
        replay.status.success(),
        "replay failed: {}",
        stderr(&replay)
    );
    assert!(
        stdout(&replay).contains("replay: matched"),
        "{}",
        stdout(&replay)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn batch_evidence_records_preloaded_ip_and_replays() {
    let dir = temp_dir("batch-replay");
    let ip_root = dir.join("ip-root");
    let package = write_package(&dir, None);
    let installed = run_cli_env(&ip_root, &["ip", "install", package.to_str().unwrap()]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, SIMPLE_MANIFEST).expect("write manifest");
    let run_dir = dir.join("run");
    let run = run_cli_env(
        &ip_root,
        &[
            "--ip",
            "fixture-plugin-timer@0.1.0",
            "run",
            manifest.to_str().unwrap(),
            "--batch",
            "--run-time",
            "1000",
            "--run-dir",
            run_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    let evidence_path = run_dir.join("evidence.json");
    let evidence: Value =
        serde_json::from_str(&std::fs::read_to_string(&evidence_path).expect("read evidence"))
            .expect("parse evidence");
    assert_eq!(
        evidence["ips"]["loaded"].as_array().unwrap().len(),
        1,
        "{evidence}"
    );
    assert_eq!(
        evidence["ips"]["packages"][0]["name"],
        "fixture-plugin-timer"
    );
    let timeline = std::fs::read_to_string(run_dir.join("timeline.jsonl")).expect("read timeline");
    assert!(timeline.contains("\"ip.loaded\""), "{timeline}");
    assert!(timeline.contains("origin=startup"), "{timeline}");
    let replay = run_cli_env(
        &ip_root,
        &[
            "--ip",
            "fixture-plugin-timer@0.1.0",
            "run",
            manifest.to_str().unwrap(),
            "--replay",
            evidence_path.to_str().unwrap(),
        ],
    );
    assert!(
        replay.status.success(),
        "replay failed: {}",
        stderr(&replay)
    );
    assert!(
        stdout(&replay).contains("replay: matched"),
        "{}",
        stdout(&replay)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn runtime_ip_load_drives_hotplug_catalog_and_live_unload_checks() {
    let dir = temp_dir("runtime-load-hotplug");
    let ip_root = dir.join("ip-root");
    let package = write_package(&dir, None);
    let installed = run_cli_env(&ip_root, &["ip", "install", package.to_str().unwrap()]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    let manifest = dir.join("manifest.toml");
    std::fs::write(&manifest, RUNTIME_IP_MANIFEST).expect("write manifest");
    let (child, socket, run_dir) = spawn_monitor(
        &dir,
        &manifest,
        &ip_root,
        Some("fixture-plugin-timer@0.1.0"),
    );
    let (mut reader, mut writer) = connect(&socket);
    let mut events = Vec::new();
    let mut id = 1u64;

    // Unloading the startup-preloaded IP succeeds while no slot child exists,
    // and removes its classes from the session's shared catalog.
    let unloaded = call_args(
        &mut reader,
        &mut writer,
        id,
        "ip unload",
        json!({"spec": "fixture-plugin-timer@0.1.0"}),
        &mut events,
    );
    id += 1;
    assert!(unloaded.get("error").is_none(), "{unloaded}");
    assert_eq!(unloaded["result"]["name"], "fixture-plugin-timer");

    // Runtime load must re-register the classes into the shared catalog.
    let loaded = call_args(
        &mut reader,
        &mut writer,
        id,
        "ip load",
        json!({"spec": "fixture-plugin-timer@0.1.0"}),
        &mut events,
    );
    id += 1;
    assert!(loaded.get("error").is_none(), "{loaded}");
    assert_eq!(loaded["result"]["name"], "fixture-plugin-timer");

    // Plugging the H2 slot realizes a child domain containing the runtime-loaded
    // fixture-plugin-dma class through the shared catalog.
    let added = call_args(
        &mut reader,
        &mut writer,
        id,
        "component add",
        json!({"slot": "slot0", "template": "ipdom"}),
        &mut events,
    );
    id += 1;
    assert_eq!(added["result"]["accepted"], true, "{added}");

    let deadline = Instant::now() + Duration::from_secs(5);
    let plugged = loop {
        std::thread::sleep(Duration::from_millis(10));
        let status = call_args(
            &mut reader,
            &mut writer,
            id,
            "slot status",
            json!({"slot": "slot0"}),
            &mut events,
        );
        id += 1;
        assert!(status.get("error").is_none(), "{status}");
        if status["result"]["presence"] == "present" {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "slot did not become present: {status}; events={:?}",
            events
                .iter()
                .filter(|event| event["event"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("slot") || kind.starts_with("ip")))
                .collect::<Vec<_>>()
        );
    };
    assert_eq!(plugged["result"]["child_kind"], "domain:ipdom", "{plugged}");

    // Live counts come from the runtime (including the H2 child domain), so
    // unloading the loaded IP is rejected while fixture-plugin-dma is live.
    let busy = call_args(
        &mut reader,
        &mut writer,
        id,
        "ip unload",
        json!({"spec": "fixture-plugin-timer@0.1.0"}),
        &mut events,
    );
    id += 1;
    let busy_error = busy["error"].as_str().unwrap_or("");
    assert!(busy_error.contains("live instance"), "{busy}");
    assert!(busy_error.contains("fixture-plugin-dma (1 live)"), "{busy}");

    let removed = call_args(
        &mut reader,
        &mut writer,
        id,
        "component del",
        json!({"slot": "slot0"}),
        &mut events,
    );
    id += 1;
    assert_eq!(removed["result"]["accepted"], true, "{removed}");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        std::thread::sleep(Duration::from_millis(10));
        let status = call_args(
            &mut reader,
            &mut writer,
            id,
            "slot status",
            json!({"slot": "slot0"}),
            &mut events,
        );
        id += 1;
        assert!(status.get("error").is_none(), "{status}");
        if status["result"]["presence"] == "absent" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "slot did not become absent: {status}"
        );
    }

    let unloaded_again = call_args(
        &mut reader,
        &mut writer,
        id,
        "ip unload",
        json!({"spec": "fixture-plugin-timer@0.1.0"}),
        &mut events,
    );
    id += 1;
    assert!(unloaded_again.get("error").is_none(), "{unloaded_again}");
    assert_eq!(unloaded_again["result"]["name"], "fixture-plugin-timer");

    let shutdown = call_args(
        &mut reader,
        &mut writer,
        id,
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
    assert!(events.iter().any(|event| event["event"] == "ip.loaded"));
    assert!(events.iter().any(|event| event["event"] == "ip.unloaded"));
    let evidence: Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("evidence.json")).expect("read evidence"),
    )
    .expect("parse evidence");
    assert!(
        evidence["ips"]["loaded"].as_array().unwrap().is_empty(),
        "{evidence}"
    );
    assert_eq!(
        evidence["ips"]["packages"][0]["name"],
        "fixture-plugin-timer"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
