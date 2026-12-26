//! Mock external adapter process tests (stdio and Unix socket transports).

use rhetsim_core::error::RhetError;
use rhetsim_external::{
    connect_transport, ExternalClient, ExternalConnectConfig, ExternalHelloRequest, WindowDesc,
    WindowSide,
};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MOCK_ADAPTER: &str = r#"
import json, os, socket, struct, sys, time

MAGIC = b"RHEX"
HEADER = struct.Struct(">4sBBHII")

def read_exact(read, n):
    chunks = []
    while n > 0:
        chunk = read(n)
        if not chunk:
            return None
        chunks.append(chunk)
        n -= len(chunk)
    return b"".join(chunks)

def serve(read, write, stall=False):
    while True:
        header = read_exact(read, 16)
        if header is None:
            return
        magic, version, frame_type, flags, request_id, payload_len = HEADER.unpack(header)
        payload = read_exact(read, payload_len)
        if payload is None:
            return
        request = json.loads(payload.decode())
        op = request.get("op")
        if stall:
            time.sleep(2.0)
        if op == "hello":
            body = json.dumps({
                "status": "ok",
                "protocol_version": 1,
                "adapter_name": "mock-adapter",
                "adapter_version": "1.0",
            }).encode()
        elif op in ("quiesce", "reset", "shutdown"):
            body = b'{"status":"ok"}'
        else:
            body = b'{"status":"not_supported","detail":"mock data plane"}'
        write(HEADER.pack(MAGIC, 1, 2, 0, request_id, len(body)) + body)
        if op == "shutdown":
            return

mode = sys.argv[1]
if mode == "stall":
    if len(sys.argv) > 2:
        with open(sys.argv[2], "w") as pidfile:
            pidfile.write(str(os.getpid()))
    serve(lambda n: sys.stdin.buffer.read(n),
          lambda data: (sys.stdout.buffer.write(data), sys.stdout.buffer.flush()), stall=True)
elif mode in ("hello_exit", "oversized_response", "extra_frame"):
    if len(sys.argv) > 2:
        with open(sys.argv[2], "w") as pidfile:
            pidfile.write(str(os.getpid()))
    header = read_exact(sys.stdin.buffer.read, 16)
    if header is not None:
        magic, version, frame_type, flags, request_id, payload_len = HEADER.unpack(header)
        if payload_len <= 1024 * 1024:
            read_exact(sys.stdin.buffer.read, payload_len)
        if mode == "oversized_response":
            sys.stdout.buffer.write(HEADER.pack(MAGIC, 1, 2, 0, request_id, 1024 * 1024 + 1))
            sys.stdout.buffer.flush()
        elif mode == "extra_frame":
            body = b'{"status":"ok","protocol_version":1,"adapter_name":"mock-adapter","adapter_version":"1.0"}'
            frame = HEADER.pack(MAGIC, 1, 2, 0, request_id, len(body)) + body
            sys.stdout.buffer.write(frame + frame)
            sys.stdout.buffer.flush()
elif mode == "stdio":
    serve(lambda n: sys.stdin.buffer.read(n),
          lambda data: (sys.stdout.buffer.write(data), sys.stdout.buffer.flush()))
elif mode == "grandchild":
    import subprocess
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    with open(sys.argv[2], "w") as pidfile:
        pidfile.write(str(child.pid))
    serve(lambda n: sys.stdin.buffer.read(n),
          lambda data: (sys.stdout.buffer.write(data), sys.stdout.buffer.flush()))
elif mode == "unix":
    path = sys.argv[2]
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(path)
    server.listen(1)
    connection, _ = server.accept()
    try:
        serve(connection.recv, connection.sendall)
    finally:
        connection.close()
        server.close()
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass
else:
    raise SystemExit("unknown mode")
"#;

fn mock_command(mode: &str, extra: Option<&str>) -> Vec<String> {
    let mut command = vec![
        "python3".to_string(),
        "-c".to_string(),
        MOCK_ADAPTER.to_string(),
        mode.to_string(),
    ];
    if let Some(extra) = extra {
        command.push(extra.to_string());
    }
    command
}

fn hello(adapter: &str) -> ExternalHelloRequest {
    ExternalHelloRequest {
        op: "hello".into(),
        time_ns: 0,
        protocol_version: 1,
        boundary_id: "ext0".into(),
        adapter: adapter.into(),
        capabilities: vec!["sync".into(), "address_window".into()],
        windows: vec![WindowDesc {
            id: 0,
            side: WindowSide::A,
            base: 0x1000,
            size: 0x1000,
            target_base: 0x2000,
        }],
        irqs: Vec::new(),
        epoch: 0,
        event_results: Vec::new(),
    }
}

fn config(
    adapter: &str,
    endpoint: Option<&str>,
    command: Option<Vec<String>>,
    timeout: Duration,
) -> ExternalConnectConfig {
    ExternalConnectConfig {
        adapter: adapter.into(),
        endpoint: endpoint.map(str::to_string),
        command,
        timeout,
        test_double: Default::default(),
    }
}

fn unique_path(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("rhex-{label}-{}-{nanos}", std::process::id()))
}

#[test]
fn stdio_mock_process_handshake_controls_and_cleanup() {
    let connect = config(
        "qemu",
        Some("stdio"),
        Some(mock_command("stdio", None)),
        Duration::from_secs(2),
    );
    let transport = connect_transport(&connect).expect("spawn stdio mock");
    let mut client = ExternalClient::new(transport);
    assert_eq!(client.transport_name(), "qemu");
    let response = client.handshake(&hello("qemu")).expect("handshake");
    assert_eq!(response.adapter_name.as_deref(), Some("mock-adapter"));
    assert_eq!(response.adapter_version.as_deref(), Some("1.0"));
    assert_eq!(response.protocol_version, Some(1));
    assert_eq!(client.roundtrips(), 1);
    client.quiesce().expect("quiesce");
    client.reset(1).expect("reset");
    client.shutdown().expect("shutdown");
    assert_eq!(client.roundtrips(), 4);
}

#[test]
fn unix_mock_process_with_command_handshake_and_cleanup() {
    let socket = unique_path("unix");
    let endpoint = format!("unix:{}", socket.display());
    let connect = config(
        "rtl",
        Some(&endpoint),
        Some(mock_command("unix", Some(socket.to_str().unwrap()))),
        Duration::from_secs(2),
    );
    let transport = connect_transport(&connect).expect("spawn unix mock");
    let mut client = ExternalClient::new(transport);
    let response = client.handshake(&hello("rtl")).expect("handshake");
    assert_eq!(response.adapter_name.as_deref(), Some("mock-adapter"));
    client.shutdown().expect("shutdown");
    assert_eq!(client.roundtrips(), 2);
    let deadline = Instant::now() + Duration::from_secs(2);
    while socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn unix_endpoint_without_command_connects_to_listening_mock() {
    let socket = unique_path("direct");
    let mut child = Command::new("python3")
        .args(["-c", MOCK_ADAPTER, "unix"])
        .arg(&socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("spawn listening mock");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(socket.exists(), "mock socket did not appear");
    let endpoint = format!("unix:{}", socket.display());
    let connect = config("systemc", Some(&endpoint), None, Duration::from_secs(2));
    let transport = connect_transport(&connect).expect("connect unix mock");
    let mut client = ExternalClient::new(transport);
    let response = client.handshake(&hello("systemc")).expect("handshake");
    assert_eq!(response.adapter_name.as_deref(), Some("mock-adapter"));
    client.shutdown().expect("shutdown");
    let _ = child.wait();
}

#[test]
fn connect_failures_return_realize_failed_and_cleanup() {
    let missing_socket = unique_path("missing");
    let endpoint = format!("unix:{}", missing_socket.display());
    let connect = config("qemu", Some(&endpoint), None, Duration::from_millis(200));
    assert!(matches!(
        connect_transport(&connect),
        Err(RhetError::RealizeFailed(_))
    ));

    let connect = config(
        "qemu",
        Some("stdio"),
        Some(vec!["/definitely/not/a/rhetsim/adapter-binary".into()]),
        Duration::from_millis(200),
    );
    assert!(matches!(
        connect_transport(&connect),
        Err(RhetError::RealizeFailed(_))
    ));

    let connect = config(
        "test_double",
        Some("unix:/tmp/not-inproc"),
        None,
        Duration::from_millis(200),
    );
    assert!(matches!(
        connect_transport(&connect),
        Err(RhetError::InvalidConfig(_))
    ));

    let connect = config("qemu", None, None, Duration::from_millis(200));
    assert!(matches!(
        connect_transport(&connect),
        Err(RhetError::InvalidConfig(_))
    ));
}

fn process_alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // A killed orphan grandchild can remain a zombie until the runner's
    // subreaper reaps it; treat zombie/exiting entries as dead.
    match stat.rsplit_once(')') {
        Some((_, rest)) => !matches!(rest.trim_start().chars().next(), Some('Z' | 'X')),
        None => true,
    }
}

#[test]
fn handshake_timeout_returns_timeout_and_reaps_child() {
    let pidfile = unique_path("pid");
    let connect = config(
        "qemu",
        Some("stdio"),
        Some(mock_command("stall", Some(pidfile.to_str().unwrap()))),
        Duration::from_millis(200),
    );
    let transport = connect_transport(&connect).expect("spawn stalling mock");
    let mut client = ExternalClient::new(transport);
    let started = Instant::now();
    let error = client.handshake(&hello("qemu")).expect_err("timeout");
    assert!(matches!(error, RhetError::Timeout(_)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(client);

    let deadline = Instant::now() + Duration::from_secs(2);
    while !pidfile.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .expect("pid file")
        .trim()
        .parse()
        .expect("pid");
    let deadline = Instant::now() + Duration::from_secs(2);
    while process_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!process_alive(pid), "stalled child {pid} was not reaped");
    let _ = std::fs::remove_file(pidfile);
}

#[test]
fn large_write_to_non_consuming_peer_times_out_without_blocking() {
    let connect = config(
        "qemu",
        Some("stdio"),
        Some(vec![
            "python3".into(),
            "-c".into(),
            "import time; time.sleep(30)".into(),
        ]),
        Duration::from_millis(200),
    );
    let mut transport = connect_transport(&connect).expect("spawn silent mock");
    let frame = vec![0u8; 2 * 1024 * 1024];
    let started = Instant::now();
    let error = transport.exchange(&frame).expect_err("write must time out");
    assert!(matches!(error, RhetError::Timeout(_)), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "write timed out too slowly: {:?}",
        started.elapsed()
    );
}

#[test]
fn unix_connect_fails_fast_when_child_exits() {
    let socket = unique_path("early-exit");
    let endpoint = format!("unix:{}", socket.display());
    let connect = config(
        "qemu",
        Some(&endpoint),
        Some(vec!["sh".into(), "-c".into(), "exit 7".into()]),
        Duration::from_secs(5),
    );
    let started = Instant::now();
    let error = match connect_transport(&connect) {
        Ok(_) => panic!("child exited before listening but transport was returned"),
        Err(error) => error,
    };
    assert!(matches!(error, RhetError::RealizeFailed(_)), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "connect waited for timeout instead of observing child exit: {:?}",
        started.elapsed()
    );
}

#[test]
fn shutdown_kills_child_process_group_and_reaps_grandchild() {
    let pidfile = unique_path("grandchild-pid");
    let connect = config(
        "qemu",
        Some("stdio"),
        Some(mock_command("grandchild", Some(pidfile.to_str().unwrap()))),
        Duration::from_secs(2),
    );
    let transport = connect_transport(&connect).expect("spawn grandchild mock");
    let mut client = ExternalClient::new(transport);
    client.handshake(&hello("qemu")).expect("handshake");

    let deadline = Instant::now() + Duration::from_secs(2);
    while !pidfile.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let grandchild: u32 = std::fs::read_to_string(&pidfile)
        .expect("grandchild pid file")
        .trim()
        .parse()
        .expect("grandchild pid");
    assert!(process_alive(grandchild));
    drop(client);

    let deadline = Instant::now() + Duration::from_secs(2);
    while process_alive(grandchild) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !process_alive(grandchild),
        "grandchild {grandchild} survived process-group cleanup"
    );
    let _ = std::fs::remove_file(pidfile);
}

#[test]
fn handshake_child_exit_mid_exchange_fails_fast_and_reaps() {
    let pidfile = unique_path("handshake-exit");
    let connect = config(
        "qemu",
        Some("stdio"),
        Some(mock_command("hello_exit", Some(pidfile.to_str().unwrap()))),
        Duration::from_secs(5),
    );
    let transport = connect_transport(&connect).expect("spawn exit-on-hello mock");
    let mut client = ExternalClient::new(transport);
    let started = Instant::now();
    let error = client
        .handshake(&hello("qemu"))
        .expect_err("child exits during handshake");
    assert!(
        matches!(error, RhetError::ProtocolError(_) | RhetError::Io(_)),
        "{error}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "handshake did not fail fast on child exit: {:?}",
        started.elapsed()
    );
    drop(client);

    let deadline = Instant::now() + Duration::from_secs(2);
    while !pidfile.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .expect("pid file")
        .trim()
        .parse()
        .expect("pid");
    let deadline = Instant::now() + Duration::from_secs(2);
    while process_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!process_alive(pid), "exited child {pid} was not reaped");
    let _ = std::fs::remove_file(pidfile);
}

#[test]
fn handshake_rejects_oversized_response_header_before_allocating() {
    let pidfile = unique_path("oversized-response");
    let connect = config(
        "qemu",
        Some("stdio"),
        Some(mock_command(
            "oversized_response",
            Some(pidfile.to_str().unwrap()),
        )),
        Duration::from_secs(5),
    );
    let transport = connect_transport(&connect).expect("spawn oversized-response mock");
    let mut client = ExternalClient::new(transport);
    let started = Instant::now();
    let error = client
        .handshake(&hello("qemu"))
        .expect_err("oversized response header must be rejected");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");
    assert!(error.to_string().contains("exceeds limit"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "oversized response was not rejected promptly: {:?}",
        started.elapsed()
    );
    drop(client);

    let deadline = Instant::now() + Duration::from_secs(2);
    while !pidfile.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .expect("pid file")
        .trim()
        .parse()
        .expect("pid");
    let deadline = Instant::now() + Duration::from_secs(2);
    while process_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!process_alive(pid), "mock child {pid} was not reaped");
    let _ = std::fs::remove_file(pidfile);
}

#[test]
fn unrequested_trailing_frame_is_rejected() {
    let pidfile = unique_path("extra-frame");
    let connect = config(
        "qemu",
        Some("stdio"),
        Some(mock_command("extra_frame", Some(pidfile.to_str().unwrap()))),
        Duration::from_secs(5),
    );
    let transport = connect_transport(&connect).expect("spawn extra-frame mock");
    let mut client = ExternalClient::new(transport);
    let started = Instant::now();
    let error = client
        .handshake(&hello("qemu"))
        .expect_err("extra frame must be rejected");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");
    assert!(
        error.to_string().contains("trailing bytes") || error.to_string().contains("unrequested"),
        "{error}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "trailing frame was not rejected promptly: {:?}",
        started.elapsed()
    );
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !pidfile.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .expect("pid file")
        .trim()
        .parse()
        .expect("pid");
    let deadline = Instant::now() + Duration::from_secs(2);
    while process_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!process_alive(pid), "mock child {pid} was not reaped");
    let _ = std::fs::remove_file(pidfile);
}
