//! Process and in-process transports for the external-adapter protocol.

use crate::frame::{
    decode_frame, decode_header, encode_frame, FrameType, HEADER_LEN, MAX_FRAME_PAYLOAD,
};
use crate::message::{
    decode_hex, encode_hex, encode_json_bounded, parse_request, Event, EventResult,
    ExternalHelloResponse, ExternalMemAtomicResponse, ExternalMemReadResponse, Request,
    ResponseStatus, StatusResponse, WindowDesc, WindowSide,
};
use rhetsim_core::error::{RhetError, RhetResult};
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Maximum stderr bytes retained per spawned external adapter.
const MAX_STDERR_LOG: usize = 8 << 10;

#[derive(Default)]
struct BoundedLog {
    bytes: VecDeque<u8>,
}

impl BoundedLog {
    fn push(&mut self, data: &[u8]) {
        for &byte in data {
            if self.bytes.len() >= MAX_STDERR_LOG {
                self.bytes.pop_front();
            }
            self.bytes.push_back(byte);
        }
    }

    fn text(&self) -> String {
        let bytes: Vec<u8> = self.bytes.iter().copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

type StderrLog = Arc<Mutex<BoundedLog>>;

fn empty_stderr() -> StderrLog {
    Arc::new(Mutex::new(BoundedLog::default()))
}

fn stderr_tail(log: &StderrLog) -> String {
    match log.lock() {
        Ok(log) => log.text(),
        Err(poisoned) => poisoned.into_inner().text(),
    }
}

fn capture_stderr(mut stderr: ChildStderr) -> (StderrLog, Option<JoinHandle<()>>) {
    let log = empty_stderr();
    let thread_log = Arc::clone(&log);
    let handle = std::thread::spawn(move || {
        let mut buffer = [0u8; 1024];
        loop {
            match stderr.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    if let Ok(mut log) = thread_log.lock() {
                        log.push(&buffer[..read]);
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
    (log, Some(handle))
}

fn log_stderr_tail(log: &StderrLog) {
    let tail = stderr_tail(log);
    let tail = tail.trim();
    if !tail.is_empty() {
        eprintln!("external adapter stderr: {tail}");
    }
}

fn abort_spawned(child: &mut Child, stderr_thread: Option<JoinHandle<()>>) {
    terminate_child(child, Duration::ZERO);
    if let Some(thread) = stderr_thread {
        let _ = thread.join();
    }
}

fn set_nonblocking(fd: RawFd) -> RhetResult<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(RhetError::Io(std::io::Error::last_os_error()));
    }
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if rc < 0 {
        return Err(RhetError::Io(std::io::Error::last_os_error()));
    }
    Ok(())
}

/// One request/response frame transport.
pub trait Transport: Send {
    /// Stable transport/adapter name.
    fn name(&self) -> &str;
    /// Send one encoded request frame and return one encoded response frame.
    fn exchange(&mut self, request_frame: &[u8]) -> RhetResult<Vec<u8>>;
    /// Close the connection/process; idempotent.
    fn shutdown(&mut self);
}

/// Parsed endpoint declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// Unix stream socket path (`unix:<path>`).
    Unix(PathBuf),
    /// Child process stdio (requires `command`).
    Stdio,
    /// In-process test double (`inproc`, test_double only).
    Inproc,
}

/// Parse an endpoint string.
pub fn parse_endpoint(raw: &str) -> RhetResult<Endpoint> {
    let value = raw.trim();
    match value {
        "stdio" => Ok(Endpoint::Stdio),
        "inproc" => Ok(Endpoint::Inproc),
        other => match other.strip_prefix("unix:") {
            Some(path) if !path.trim().is_empty() => Ok(Endpoint::Unix(PathBuf::from(path))),
            Some(_) => Err(RhetError::InvalidConfig(
                "external unix endpoint path must not be empty".into(),
            )),
            None => Err(RhetError::InvalidConfig(format!(
                "unsupported external endpoint '{other}' (expected unix:<path>, stdio or inproc)"
            ))),
        },
    }
}

/// Connection/launch configuration for one external boundary.
#[derive(Debug, Clone)]
pub struct ExternalConnectConfig {
    /// Adapter kind (`qemu`, `systemc`, `rtl` or `test_double`).
    pub adapter: String,
    /// Declared endpoint.
    pub endpoint: Option<String>,
    /// Optional directly-executed argv.
    pub command: Option<Vec<String>>,
    /// Host-side supervision timeout.
    pub timeout: Duration,
    /// Optional in-process test-double configuration (events/errors/observer).
    pub test_double: TestDoubleConfig,
}

/// Connect or spawn the transport described by `config`.
pub fn connect_transport(config: &ExternalConnectConfig) -> RhetResult<Box<dyn Transport>> {
    let adapter = config.adapter.trim();
    if adapter == "test_double" {
        let endpoint = match config.endpoint.as_deref() {
            None => Endpoint::Inproc,
            Some(raw) => parse_endpoint(raw)?,
        };
        return match endpoint {
            Endpoint::Inproc => Ok(Box::new(TestDoubleTransport::with_config(
                config.test_double.clone(),
            ))),
            _ => Err(RhetError::InvalidConfig(
                "test_double adapter only supports the inproc endpoint".into(),
            )),
        };
    }
    let raw = config.endpoint.as_deref().ok_or_else(|| {
        RhetError::InvalidConfig(format!("external adapter '{adapter}' requires an endpoint"))
    })?;
    let endpoint = parse_endpoint(raw)?;
    match endpoint {
        Endpoint::Inproc => Err(RhetError::InvalidConfig(format!(
            "external adapter '{adapter}' does not support the inproc endpoint"
        ))),
        Endpoint::Unix(path) => {
            if let Some(command) = &config.command {
                let (mut child, stderr, stderr_thread) = spawn_process(command, false)?;
                match connect_unix_retry(&path, config.timeout, &mut child) {
                    Ok(stream) => match stream.set_nonblocking(true) {
                        Ok(()) => Ok(Box::new(UnixTransport::new(
                            adapter,
                            stream,
                            Some(child),
                            config.timeout,
                            stderr,
                            stderr_thread,
                        ))),
                        Err(error) => {
                            abort_spawned(&mut child, stderr_thread);
                            Err(RhetError::Io(error))
                        }
                    },
                    Err(error) => {
                        abort_spawned(&mut child, stderr_thread);
                        Err(error)
                    }
                }
            } else {
                let stream = UnixStream::connect(&path).map_err(|error| {
                    RhetError::RealizeFailed(format!(
                        "connect external adapter unix:{}: {error}",
                        path.display()
                    ))
                })?;
                stream.set_nonblocking(true).map_err(RhetError::Io)?;
                Ok(Box::new(UnixTransport::new(
                    adapter,
                    stream,
                    None,
                    config.timeout,
                    empty_stderr(),
                    None,
                )))
            }
        }
        Endpoint::Stdio => {
            let command = config.command.as_ref().ok_or_else(|| {
                RhetError::InvalidConfig("stdio endpoint requires a command".into())
            })?;
            let (mut child, stderr, stderr_thread) = spawn_process(command, true)?;
            let stdin = match child.stdin.take() {
                Some(stdin) => stdin,
                None => {
                    abort_spawned(&mut child, stderr_thread);
                    return Err(RhetError::RealizeFailed(
                        "stdio adapter has no stdin pipe".into(),
                    ));
                }
            };
            let stdout = match child.stdout.take() {
                Some(stdout) => stdout,
                None => {
                    abort_spawned(&mut child, stderr_thread);
                    return Err(RhetError::RealizeFailed(
                        "stdio adapter has no stdout pipe".into(),
                    ));
                }
            };
            if let Err(error) =
                set_nonblocking(stdin.as_raw_fd()).and_then(|_| set_nonblocking(stdout.as_raw_fd()))
            {
                abort_spawned(&mut child, stderr_thread);
                return Err(error);
            }
            Ok(Box::new(StdioTransport::new(
                adapter,
                stdin,
                stdout,
                child,
                config.timeout,
                stderr,
                stderr_thread,
            )))
        }
    }
}

fn spawn_process(
    command: &[String],
    pipe_stdio: bool,
) -> RhetResult<(Child, StderrLog, Option<JoinHandle<()>>)> {
    let program = command
        .first()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| RhetError::InvalidConfig("external command argv is empty".into()))?;
    let mut cmd = Command::new(program);
    cmd.args(&command[1..]).stderr(Stdio::piped());
    if pipe_stdio {
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null()).stdout(Stdio::null());
    }
    cmd.process_group(0);
    // SAFETY: the pre-exec closure only calls async-signal-safe libc functions
    // and returns an owned io::Error on failure.
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|error| {
        RhetError::RealizeFailed(format!("spawn external adapter '{program}': {error}"))
    })?;
    let (stderr, stderr_thread) = match child.stderr.take() {
        Some(stderr) => capture_stderr(stderr),
        None => (empty_stderr(), None),
    };
    Ok((child, stderr, stderr_thread))
}

fn connect_unix_retry(
    path: &PathBuf,
    timeout: Duration,
    child: &mut Child,
) -> RhetResult<UnixStream> {
    let deadline = Instant::now() + timeout;
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(error) => {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(RhetError::RealizeFailed(format!(
                        "external adapter exited before unix:{} was ready ({status}): {error}",
                        path.display()
                    )));
                }
                let now = Instant::now();
                if now >= deadline {
                    return Err(RhetError::Timeout(format!(
                        "connect external adapter unix:{} timed out: {error}",
                        path.display()
                    )));
                }
                let remaining = deadline.duration_since(now);
                std::thread::sleep(Duration::from_millis(20).min(remaining));
            }
        }
    }
}

fn terminate_child(child: &mut Child, grace: Duration) {
    let pid = child.id();
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    if let Ok(group) = libc::pid_t::try_from(pid) {
        if group > 0 {
            // Every spawned adapter runs in its own process group; kill the
            // whole group so grandchildren cannot outlive the transport.
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Unix stream transport (client connection).
pub struct UnixTransport {
    name: String,
    stream: Option<UnixStream>,
    child: Option<Child>,
    timeout: Duration,
    stderr: StderrLog,
    stderr_thread: Option<JoinHandle<()>>,
}

impl UnixTransport {
    fn new(
        name: impl Into<String>,
        stream: UnixStream,
        child: Option<Child>,
        timeout: Duration,
        stderr: StderrLog,
        stderr_thread: Option<JoinHandle<()>>,
    ) -> Self {
        Self {
            name: name.into(),
            stream: Some(stream),
            child,
            timeout,
            stderr,
            stderr_thread,
        }
    }
}

impl Transport for UnixTransport {
    fn name(&self) -> &str {
        &self.name
    }

    fn exchange(&mut self, request_frame: &[u8]) -> RhetResult<Vec<u8>> {
        let fd = self
            .stream
            .as_ref()
            .map(AsRawFd::as_raw_fd)
            .ok_or_else(|| RhetError::InvalidState("external unix transport is closed".into()))?;
        let deadline = Instant::now() + self.timeout;
        let result = reject_pending_input(fd, "request write", true)
            .and_then(|_| write_all_fd(fd, request_frame, deadline))
            .and_then(|_| read_frame_bytes_fd(fd, deadline))
            .and_then(|frame| {
                reject_pending_input(fd, "next request", true)?;
                Ok(frame)
            });
        if result.is_err() {
            log_stderr_tail(&self.stderr);
            self.shutdown();
        }
        result
    }

    fn shutdown(&mut self) {
        self.stream.take();
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child, self.timeout.min(Duration::from_secs(2)));
        }
        if let Some(thread) = self.stderr_thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for UnixTransport {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Child-process stdio transport.
pub struct StdioTransport {
    name: String,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    child: Option<Child>,
    timeout: Duration,
    stderr: StderrLog,
    stderr_thread: Option<JoinHandle<()>>,
}

impl StdioTransport {
    fn new(
        name: impl Into<String>,
        stdin: ChildStdin,
        stdout: ChildStdout,
        child: Child,
        timeout: Duration,
        stderr: StderrLog,
        stderr_thread: Option<JoinHandle<()>>,
    ) -> Self {
        Self {
            name: name.into(),
            stdin: Some(stdin),
            stdout: Some(stdout),
            child: Some(child),
            timeout,
            stderr,
            stderr_thread,
        }
    }
}

impl Transport for StdioTransport {
    fn name(&self) -> &str {
        &self.name
    }

    fn exchange(&mut self, request_frame: &[u8]) -> RhetResult<Vec<u8>> {
        let in_fd =
            self.stdin.as_ref().map(AsRawFd::as_raw_fd).ok_or_else(|| {
                RhetError::InvalidState("external stdio transport is closed".into())
            })?;
        let out_fd = self
            .stdout
            .as_ref()
            .map(AsRawFd::as_raw_fd)
            .ok_or_else(|| RhetError::InvalidState("external stdio transport is closed".into()))?;
        let deadline = Instant::now() + self.timeout;
        let result = reject_pending_input(out_fd, "request write", false)
            .and_then(|_| write_all_fd(in_fd, request_frame, deadline))
            .and_then(|_| read_frame_bytes_fd(out_fd, deadline))
            .and_then(|frame| {
                reject_pending_input(out_fd, "next request", false)?;
                Ok(frame)
            });
        if result.is_err() {
            log_stderr_tail(&self.stderr);
            self.shutdown();
        }
        result
    }

    fn shutdown(&mut self) {
        self.stdin.take();
        self.stdout.take();
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child, self.timeout.min(Duration::from_secs(2)));
        }
        if let Some(thread) = self.stderr_thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn wait_fd(fd: RawFd, events: i16, deadline: Instant, what: &str) -> RhetResult<()> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(RhetError::Timeout(format!(
                "external adapter {what} timed out"
            )));
        }
        let remaining = deadline.duration_since(now);
        let timeout_ms = remaining.as_millis().min(i32::MAX as u128) as i32;
        let mut pollfd = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pollfd, 1, timeout_ms.max(1)) };
        if rc < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(RhetError::Io(error));
        }
        if rc == 0 {
            continue;
        }
        if pollfd.revents & events != 0 {
            return Ok(());
        }
        if pollfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            return Err(RhetError::ProtocolError(
                "external adapter connection closed".into(),
            ));
        }
    }
}

fn write_all_fd(fd: RawFd, mut data: &[u8], deadline: Instant) -> RhetResult<()> {
    while !data.is_empty() {
        wait_fd(fd, libc::POLLOUT, deadline, "write")?;
        let written = unsafe { libc::write(fd, data.as_ptr().cast::<libc::c_void>(), data.len()) };
        if written < 0 {
            let error = std::io::Error::last_os_error();
            match error.kind() {
                ErrorKind::Interrupted | ErrorKind::WouldBlock => continue,
                _ => return Err(RhetError::Io(error)),
            }
        }
        if written == 0 {
            return Err(RhetError::ProtocolError(
                "external adapter write returned 0 bytes".into(),
            ));
        }
        data = &data[written as usize..];
    }
    Ok(())
}

fn read_exact_fd(fd: RawFd, mut buf: &mut [u8], deadline: Instant, what: &str) -> RhetResult<()> {
    while !buf.is_empty() {
        wait_fd(fd, libc::POLLIN, deadline, what)?;
        let read = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
        if read < 0 {
            let error = std::io::Error::last_os_error();
            match error.kind() {
                ErrorKind::Interrupted | ErrorKind::WouldBlock => continue,
                _ => return Err(RhetError::Io(error)),
            }
        }
        if read == 0 {
            return Err(RhetError::ProtocolError(
                "external adapter closed connection".into(),
            ));
        }
        let (_, rest) = buf.split_at_mut(read as usize);
        buf = rest;
    }
    Ok(())
}

fn read_frame_bytes_fd(fd: RawFd, deadline: Instant) -> RhetResult<Vec<u8>> {
    let mut header = [0u8; HEADER_LEN];
    read_exact_fd(fd, &mut header, deadline, "read")?;
    let parsed = decode_header(&header)?;
    let payload_len = parsed.payload_len as usize;
    let mut payload = vec![0u8; payload_len];
    read_exact_fd(fd, &mut payload, deadline, "read")?;
    let mut frame = Vec::with_capacity(HEADER_LEN + payload_len);
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Reject bytes already buffered on the response stream. The protocol is
/// strict half-duplex: exactly one response frame may answer one request, so
/// any readable trailing bytes are either a malformed trailing payload or an
/// unrequested frame.
fn reject_pending_input(fd: RawFd, what: &str, socket: bool) -> RhetResult<()> {
    if socket {
        let mut byte = 0u8;
        let peeked = unsafe {
            libc::recv(
                fd,
                (&mut byte as *mut u8).cast::<libc::c_void>(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        if peeked > 0 {
            return Err(RhetError::ProtocolError(format!(
                "external adapter sent trailing bytes or an unrequested frame before {what}"
            )));
        }
        if peeked < 0 {
            let error = std::io::Error::last_os_error();
            if !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) {
                return Err(RhetError::Io(error));
            }
        }
        // peeked == 0 is EOF: allowed here so the next exchange/close reports
        // the connection end in its own context.
        return Ok(());
    }
    let mut pollfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut pollfd, 1, 0) };
    if rc < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == ErrorKind::Interrupted {
            return Ok(());
        }
        return Err(RhetError::Io(error));
    }
    if rc > 0 && (pollfd.revents & libc::POLLIN) != 0 {
        return Err(RhetError::ProtocolError(format!(
            "external adapter sent trailing bytes or an unrequested frame before {what}"
        )));
    }
    Ok(())
}

/// One configurable local-memory operation emitted by the test double.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestDoubleLocalMemOp {
    /// External read from a side-B window.
    Read {
        /// Byte count.
        len: u32,
    },
    /// External write into a side-B window.
    Write {
        /// Bytes to write.
        data: Vec<u8>,
    },
    /// External atomic operation on a side-B window.
    Atomic {
        /// Access width (1/2/4/8).
        access_size: u32,
        /// Atomic operation name.
        atomic_op: String,
        /// Non-CAS source operand.
        src: Option<u64>,
        /// CAS expected value.
        expected: Option<u64>,
        /// CAS replacement value.
        new_value: Option<u64>,
    },
}

/// One scheduled inbound event emitted by the test double.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestDoubleEvent {
    /// IRQ line event.
    Irq {
        /// Event virtual time.
        time_ns: u64,
        /// Declared IRQ id.
        irq_id: String,
        /// `raise`, `lower` or `pulse`.
        action: String,
    },
    /// Side-B local memory event.
    LocalMem {
        /// Event virtual time.
        time_ns: u64,
        /// Window id.
        window: u32,
        /// Offset inside the window.
        offset: u64,
        /// Operation.
        op: TestDoubleLocalMemOp,
    },
}

impl TestDoubleEvent {
    /// Event virtual time.
    pub fn time_ns(&self) -> u64 {
        match self {
            Self::Irq { time_ns, .. } | Self::LocalMem { time_ns, .. } => *time_ns,
        }
    }

    fn to_wire(&self, id: u64, seq: u32) -> Event {
        match self {
            Self::Irq {
                time_ns,
                irq_id,
                action,
            } => Event::Irq {
                id,
                time_ns: *time_ns,
                seq,
                irq_id: irq_id.clone(),
                action: action.clone(),
            },
            Self::LocalMem {
                time_ns,
                window,
                offset,
                op,
            } => match op {
                TestDoubleLocalMemOp::Read { len } => Event::LocalMem {
                    id,
                    time_ns: *time_ns,
                    seq,
                    window: *window,
                    offset: *offset,
                    op: "read".into(),
                    len: *len,
                    data: None,
                    access_size: None,
                    atomic_op: None,
                    src: None,
                    expected: None,
                    new_value: None,
                },
                TestDoubleLocalMemOp::Write { data } => Event::LocalMem {
                    id,
                    time_ns: *time_ns,
                    seq,
                    window: *window,
                    offset: *offset,
                    op: "write".into(),
                    len: data.len() as u32,
                    data: Some(encode_hex(data)),
                    access_size: None,
                    atomic_op: None,
                    src: None,
                    expected: None,
                    new_value: None,
                },
                TestDoubleLocalMemOp::Atomic {
                    access_size,
                    atomic_op,
                    src,
                    expected,
                    new_value,
                } => Event::LocalMem {
                    id,
                    time_ns: *time_ns,
                    seq,
                    window: *window,
                    offset: *offset,
                    op: "atomic".into(),
                    len: *access_size,
                    data: None,
                    access_size: Some(*access_size),
                    atomic_op: Some(atomic_op.clone()),
                    src: *src,
                    expected: *expected,
                    new_value: *new_value,
                },
            },
        }
    }
}

/// Injected status response for one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestDoubleStatusError {
    /// Response status.
    pub status: ResponseStatus,
    /// Optional diagnostic detail.
    pub detail: Option<String>,
}

/// Observed requests and event results received by the test double.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestDoubleObservation {
    /// `(op, event_results)` for every request received, in order.
    pub requests: Vec<(String, Vec<EventResult>)>,
}

/// Test-double behavior configuration.
#[derive(Debug, Clone, Default)]
pub struct TestDoubleConfig {
    /// Scheduled inbound events.
    pub events: Vec<TestDoubleEvent>,
    /// Per-operation injected status errors.
    pub status_errors: BTreeMap<String, TestDoubleStatusError>,
    /// Optional observation sink.
    pub observer: Option<Arc<Mutex<TestDoubleObservation>>>,
    /// Simulate a closed connection on the 1-based request count.
    pub disconnect_on_request: Option<u64>,
    /// Return high unused bits set in `mem_atomic` old values (host hardening
    /// negative test hook).
    pub dirty_atomic_old: bool,
    /// Events delivered in a successful `reset` response (reset acknowledgement
    /// regression hook).
    pub reset_events: Vec<TestDoubleEvent>,
    /// Fail the Nth 1-based `mem_write_chunk` request with an internal error
    /// (multi-chunk transaction failure-injection hook).
    pub fail_write_chunk_on_call: Option<u64>,
}

impl TestDoubleConfig {
    /// Empty configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Schedule one inbound event.
    pub fn schedule_event(&mut self, event: TestDoubleEvent) -> &mut Self {
        self.events.push(event);
        self
    }

    /// Schedule one event delivered in a successful `reset` response.
    pub fn schedule_reset_event(&mut self, event: TestDoubleEvent) -> &mut Self {
        self.reset_events.push(event);
        self
    }

    /// Inject a status error for `op`.
    pub fn fail_op(&mut self, op: &str, status: ResponseStatus) -> &mut Self {
        self.fail_op_with_detail(op, status, None)
    }

    /// Inject a status error with detail for `op`.
    pub fn fail_op_with_detail(
        &mut self,
        op: &str,
        status: ResponseStatus,
        detail: Option<String>,
    ) -> &mut Self {
        self.status_errors
            .insert(op.to_string(), TestDoubleStatusError { status, detail });
        self
    }

    /// Simulate a connection failure on the 1-based request count.
    pub fn disconnect_on_request(&mut self, request: u64) -> &mut Self {
        self.disconnect_on_request = Some(request);
        self
    }

    /// Return dirty high bits in `mem_atomic` old values.
    pub fn with_dirty_atomic_old(mut self) -> Self {
        self.dirty_atomic_old = true;
        self
    }

    /// Fail the Nth 1-based `mem_write_chunk` request.
    pub fn fail_write_chunk_on_call(mut self, call: u64) -> Self {
        self.fail_write_chunk_on_call = Some(call);
        self
    }

    /// Attach an observation sink and return it.
    pub fn with_observer(mut self) -> (Self, Arc<Mutex<TestDoubleObservation>>) {
        let observer = Arc::new(Mutex::new(TestDoubleObservation::default()));
        self.observer = Some(Arc::clone(&observer));
        (self, observer)
    }
}

#[derive(Debug, Clone)]
struct ScheduledEvent {
    order: usize,
    event: TestDoubleEvent,
}

#[derive(Debug, Clone)]
struct PendingWrite {
    window: u32,
    offset: u64,
    len: u64,
    chunks: BTreeMap<u64, Vec<u8>>,
}

const TEST_DOUBLE_PAGE: u64 = 4096;

#[derive(Debug, Clone)]
struct SparseMemory {
    size: u64,
    pages: BTreeMap<u64, Vec<u8>>,
}

impl SparseMemory {
    fn new(size: u64) -> Self {
        Self {
            size,
            pages: BTreeMap::new(),
        }
    }

    fn bounds_ok(&self, offset: u64, len: u64) -> bool {
        offset.checked_add(len).is_some_and(|end| end <= self.size)
    }

    fn read_into(&self, offset: u64, out: &mut [u8]) -> bool {
        if !self.bounds_ok(offset, out.len() as u64) {
            return false;
        }
        let mut done = 0usize;
        while done < out.len() {
            let cur = offset + done as u64;
            let page = cur / TEST_DOUBLE_PAGE;
            let within = (cur % TEST_DOUBLE_PAGE) as usize;
            let take = (TEST_DOUBLE_PAGE as usize - within).min(out.len() - done);
            if let Some(data) = self.pages.get(&page) {
                out[done..done + take].copy_from_slice(&data[within..within + take]);
            }
            done += take;
        }
        true
    }

    fn write_from(&mut self, offset: u64, input: &[u8]) -> bool {
        if !self.bounds_ok(offset, input.len() as u64) {
            return false;
        }
        let mut done = 0usize;
        while done < input.len() {
            let cur = offset + done as u64;
            let page = cur / TEST_DOUBLE_PAGE;
            let within = (cur % TEST_DOUBLE_PAGE) as usize;
            let take = (TEST_DOUBLE_PAGE as usize - within).min(input.len() - done);
            let data = self
                .pages
                .entry(page)
                .or_insert_with(|| vec![0u8; TEST_DOUBLE_PAGE as usize]);
            data[within..within + take].copy_from_slice(&input[done..done + take]);
            done += take;
        }
        true
    }

    fn read_u(&self, offset: u64, width: usize) -> Option<u64> {
        let mut buf = [0u8; 8];
        if !self.read_into(offset, &mut buf[..width]) {
            return None;
        }
        Some(u64::from_le_bytes(buf))
    }

    fn write_u(&mut self, offset: u64, width: usize, value: u64) -> bool {
        let bytes = value.to_le_bytes();
        self.write_from(offset, &bytes[..width])
    }
}

/// Deterministic in-process adapter transport (test double).
///
/// Implements the full message set with sparse memory-backed side-A windows,
/// scheduled inbound events, error injection and an optional observation sink.
pub struct TestDoubleTransport {
    adapter_name: String,
    adapter_version: String,
    handshaken: bool,
    epoch: u32,
    config: TestDoubleConfig,
    scheduled: Vec<ScheduledEvent>,
    next_scheduled: usize,
    windows: Vec<WindowDesc>,
    memory: BTreeMap<u32, SparseMemory>,
    pending_writes: BTreeMap<u64, PendingWrite>,
    next_event_id: u64,
    request_count: u64,
    write_chunk_calls: u64,
}

impl Default for TestDoubleTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl TestDoubleTransport {
    /// Create a fresh in-process test double adapter.
    pub fn new() -> Self {
        Self::with_config(TestDoubleConfig::new())
    }

    /// Create a test double with configuration (events, errors, observer).
    pub fn with_config(mut config: TestDoubleConfig) -> Self {
        let mut scheduled: Vec<ScheduledEvent> = config
            .events
            .drain(..)
            .enumerate()
            .map(|(order, event)| ScheduledEvent { order, event })
            .collect();
        scheduled.sort_by_key(|scheduled| (scheduled.event.time_ns(), scheduled.order));
        Self {
            adapter_name: "test_double".into(),
            adapter_version: env!("CARGO_PKG_VERSION").into(),
            handshaken: false,
            epoch: 0,
            config,
            scheduled,
            next_scheduled: 0,
            windows: Vec::new(),
            memory: BTreeMap::new(),
            pending_writes: BTreeMap::new(),
            next_event_id: 1,
            request_count: 0,
            write_chunk_calls: 0,
        }
    }

    /// Current handshake epoch observed by the test double.
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    fn observe(&self, request: &Request) {
        if let Some(observer) = &self.config.observer {
            let mut observation = observer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            observation
                .requests
                .push((request.op().to_string(), request.event_results().to_vec()));
        }
    }

    fn status_fault(&self, op: &str) -> Option<TestDoubleStatusError> {
        self.config.status_errors.get(op).cloned()
    }

    fn take_events(&mut self, request_time: u64) -> (Vec<Event>, Option<u64>) {
        let mut events = Vec::new();
        while self.next_scheduled < self.scheduled.len() {
            let scheduled = &self.scheduled[self.next_scheduled];
            if scheduled.event.time_ns() > request_time {
                break;
            }
            let id = self.next_event_id;
            self.next_event_id = self.next_event_id.wrapping_add(1);
            let seq = events.len() as u32;
            events.push(scheduled.event.to_wire(id, seq));
            self.next_scheduled += 1;
        }
        let next_event_ns = self
            .scheduled
            .get(self.next_scheduled)
            .map(|scheduled| scheduled.event.time_ns());
        (events, next_event_ns)
    }

    fn host_window(&self, window: u32) -> Result<&WindowDesc, (ResponseStatus, String)> {
        match self
            .windows
            .iter()
            .find(|candidate| candidate.id == window && candidate.side == WindowSide::A)
        {
            Some(window) => Ok(window),
            None => Err((
                ResponseStatus::Unmapped,
                format!("window {window} is not a host-accessible window"),
            )),
        }
    }

    fn check_host_range(
        &self,
        window: u32,
        offset: u64,
        len: u64,
    ) -> Result<(), (ResponseStatus, String)> {
        let desc = self.host_window(window)?;
        if !self
            .memory
            .get(&window)
            .is_some_and(|memory| memory.bounds_ok(offset, len))
        {
            return Err((
                ResponseStatus::Unmapped,
                format!(
                    "window {window} offset {offset:#x} len {len} is outside size {:#x}",
                    desc.size
                ),
            ));
        }
        Ok(())
    }

    fn status_response(
        status: ResponseStatus,
        detail: Option<String>,
        events: Vec<Event>,
        next_event_ns: Option<u64>,
    ) -> StatusResponse {
        StatusResponse {
            status,
            detail,
            events,
            next_event_ns,
        }
    }

    fn error_status(
        error: &TestDoubleStatusError,
        events: Vec<Event>,
        next_event_ns: Option<u64>,
    ) -> StatusResponse {
        Self::status_response(error.status, error.detail.clone(), events, next_event_ns)
    }

    fn handle_request(&mut self, request_id: u32, request: Request) -> RhetResult<Vec<u8>> {
        match request {
            Request::Hello(hello) => self.handle_hello(request_id, hello),
            _ if !self.handshaken => {
                encode_response_frame(request_id, &Self::status_error("adapter is not handshaken"))
            }
            Request::MemRead(read) => self.handle_mem_read(request_id, read),
            Request::MemWrite(write) => self.handle_mem_write(request_id, write),
            Request::MemWriteBegin(begin) => self.handle_write_begin(request_id, begin),
            Request::MemWriteChunk(chunk) => self.handle_write_chunk(request_id, chunk),
            Request::MemWriteCommit(commit) => self.handle_write_commit(request_id, commit),
            Request::MemWriteAbort(abort) => self.handle_write_abort(request_id, abort),
            Request::MemAtomic(atomic) => self.handle_mem_atomic(request_id, atomic),
            Request::Sync(sync) => self.handle_sync(request_id, sync),
            Request::Quiesce(quiesce) => self.handle_quiesce(request_id, quiesce),
            Request::Reset(reset) => self.handle_reset(request_id, reset),
            Request::Shutdown(shutdown) => self.handle_shutdown(request_id, shutdown),
        }
    }

    fn handle_hello(
        &mut self,
        request_id: u32,
        hello: crate::message::ExternalHelloRequest,
    ) -> RhetResult<Vec<u8>> {
        if let Some(error) = self.status_fault("hello") {
            let response = ExternalHelloResponse {
                status: error.status,
                detail: error.detail,
                protocol_version: None,
                adapter_name: None,
                adapter_version: None,
                events: Vec::new(),
                next_event_ns: None,
            };
            return encode_response_frame(request_id, &response);
        }
        let response = if hello.protocol_version != 1 {
            Self::hello_error(format!(
                "unsupported protocol_version {}",
                hello.protocol_version
            ))
        } else if hello.adapter != "test_double" {
            Self::hello_error(format!(
                "adapter '{}' does not match test_double",
                hello.adapter
            ))
        } else {
            self.handshaken = true;
            self.epoch = hello.epoch;
            self.windows = hello.windows.clone();
            self.memory.retain(|id, _| {
                self.windows
                    .iter()
                    .any(|window| window.id == *id && window.side == WindowSide::A)
            });
            for window in &self.windows {
                if window.side == WindowSide::A {
                    match self.memory.get_mut(&window.id) {
                        Some(memory) => memory.size = window.size,
                        None => {
                            self.memory
                                .insert(window.id, SparseMemory::new(window.size));
                        }
                    }
                }
            }
            let (events, next_event_ns) = self.take_events(hello.time_ns);
            ExternalHelloResponse {
                status: ResponseStatus::Ok,
                detail: None,
                protocol_version: Some(1),
                adapter_name: Some(self.adapter_name.clone()),
                adapter_version: Some(self.adapter_version.clone()),
                events,
                next_event_ns,
            }
        };
        encode_response_frame(request_id, &response)
    }

    fn handle_mem_read(
        &mut self,
        request_id: u32,
        read: crate::message::ExternalMemReadRequest,
    ) -> RhetResult<Vec<u8>> {
        let (events, next_event_ns) = self.take_events(read.time_ns);
        if let Some(error) = self.status_fault("mem_read") {
            let response = ExternalMemReadResponse {
                status: error.status,
                detail: error.detail,
                data: None,
                events,
                next_event_ns,
            };
            return encode_response_frame(request_id, &response);
        }
        let response = match self.check_host_range(read.window, read.offset, u64::from(read.len)) {
            Err((status, detail)) => ExternalMemReadResponse {
                status,
                detail: Some(detail),
                data: None,
                events,
                next_event_ns,
            },
            Ok(()) => {
                let mut data = vec![0u8; read.len as usize];
                if let Some(memory) = self.memory.get(&read.window) {
                    memory.read_into(read.offset, &mut data);
                }
                ExternalMemReadResponse {
                    status: ResponseStatus::Ok,
                    detail: None,
                    data: Some(encode_hex(&data)),
                    events,
                    next_event_ns,
                }
            }
        };
        encode_response_frame(request_id, &response)
    }

    fn handle_mem_write(
        &mut self,
        request_id: u32,
        write: crate::message::ExternalMemWriteRequest,
    ) -> RhetResult<Vec<u8>> {
        let (events, next_event_ns) = self.take_events(write.time_ns);
        if let Some(error) = self.status_fault("mem_write") {
            return encode_response_frame(
                request_id,
                &Self::error_status(&error, events, next_event_ns),
            );
        }
        let data = decode_hex(&write.data)?;
        let response = match self.check_host_range(write.window, write.offset, u64::from(write.len))
        {
            Err((status, detail)) => {
                Self::status_response(status, Some(detail), events, next_event_ns)
            }
            Ok(()) => {
                if let Some(memory) = self.memory.get_mut(&write.window) {
                    memory.write_from(write.offset, &data);
                }
                Self::status_response(ResponseStatus::Ok, None, events, next_event_ns)
            }
        };
        encode_response_frame(request_id, &response)
    }

    fn handle_write_begin(
        &mut self,
        request_id: u32,
        begin: crate::message::ExternalMemWriteBeginRequest,
    ) -> RhetResult<Vec<u8>> {
        let (events, next_event_ns) = self.take_events(begin.time_ns);
        if let Some(error) = self.status_fault("mem_write_begin") {
            return encode_response_frame(
                request_id,
                &Self::error_status(&error, events, next_event_ns),
            );
        }
        let response = if self.pending_writes.contains_key(&begin.write_id) {
            Self::status_response(
                ResponseStatus::InvalidState,
                Some(format!("write_id {} is already active", begin.write_id)),
                events,
                next_event_ns,
            )
        } else {
            match self.check_host_range(begin.window, begin.offset, begin.len) {
                Err((status, detail)) => {
                    Self::status_response(status, Some(detail), events, next_event_ns)
                }
                Ok(()) => {
                    self.pending_writes.insert(
                        begin.write_id,
                        PendingWrite {
                            window: begin.window,
                            offset: begin.offset,
                            len: begin.len,
                            chunks: BTreeMap::new(),
                        },
                    );
                    Self::status_response(ResponseStatus::Ok, None, events, next_event_ns)
                }
            }
        };
        encode_response_frame(request_id, &response)
    }

    fn handle_write_chunk(
        &mut self,
        request_id: u32,
        chunk: crate::message::ExternalMemWriteChunkRequest,
    ) -> RhetResult<Vec<u8>> {
        let (events, next_event_ns) = self.take_events(chunk.time_ns);
        self.write_chunk_calls = self.write_chunk_calls.saturating_add(1);
        if let Some(error) = self.status_fault("mem_write_chunk") {
            return encode_response_frame(
                request_id,
                &Self::error_status(&error, events, next_event_ns),
            );
        }
        if self.config.fail_write_chunk_on_call == Some(self.write_chunk_calls) {
            return encode_response_frame(
                request_id,
                &Self::status_response(
                    ResponseStatus::InternalError,
                    Some(format!(
                        "injected write chunk failure on call {}",
                        self.write_chunk_calls
                    )),
                    events,
                    next_event_ns,
                ),
            );
        }
        let data = decode_hex(&chunk.data)?;
        let chunk_end = chunk.chunk_offset.saturating_add(data.len() as u64);
        let response = match self.pending_writes.get_mut(&chunk.write_id) {
            None => Self::status_response(
                ResponseStatus::InvalidState,
                Some(format!("unknown write_id {}", chunk.write_id)),
                events,
                next_event_ns,
            ),
            Some(pending) if chunk_end > pending.len => Self::status_response(
                ResponseStatus::ProtocolError,
                Some(format!(
                    "write chunk range {}..{chunk_end} exceeds len {}",
                    chunk.chunk_offset, pending.len
                )),
                events,
                next_event_ns,
            ),
            Some(pending)
                if pending.chunks.iter().any(|(start, buf)| {
                    let end = start.saturating_add(buf.len() as u64);
                    chunk.chunk_offset < end && *start < chunk_end
                }) =>
            {
                Self::status_response(
                    ResponseStatus::ProtocolError,
                    Some(format!(
                        "write chunk range {}..{chunk_end} overlaps a staged chunk",
                        chunk.chunk_offset
                    )),
                    events,
                    next_event_ns,
                )
            }
            Some(pending) => {
                pending.chunks.insert(chunk.chunk_offset, data);
                Self::status_response(ResponseStatus::Ok, None, events, next_event_ns)
            }
        };
        encode_response_frame(request_id, &response)
    }

    fn handle_write_commit(
        &mut self,
        request_id: u32,
        commit: crate::message::ExternalMemWriteCommitRequest,
    ) -> RhetResult<Vec<u8>> {
        let (events, next_event_ns) = self.take_events(commit.time_ns);
        if let Some(error) = self.status_fault("mem_write_commit") {
            return encode_response_frame(
                request_id,
                &Self::error_status(&error, events, next_event_ns),
            );
        }
        let valid = match self.pending_writes.get(&commit.write_id) {
            None => {
                let response = Self::status_response(
                    ResponseStatus::InvalidState,
                    Some(format!("unknown write_id {}", commit.write_id)),
                    events,
                    next_event_ns,
                );
                return encode_response_frame(request_id, &response);
            }
            Some(pending) => {
                let mut cursor = 0u64;
                let mut complete = true;
                for (start, buf) in &pending.chunks {
                    if *start != cursor {
                        complete = false;
                        break;
                    }
                    cursor = match cursor.checked_add(buf.len() as u64) {
                        Some(next) => next,
                        None => {
                            complete = false;
                            break;
                        }
                    };
                }
                if cursor != pending.len {
                    complete = false;
                }
                complete
            }
        };
        let response = if !valid {
            Self::status_response(
                ResponseStatus::ProtocolError,
                Some(format!(
                    "write_id {} chunks do not cover the declared length",
                    commit.write_id
                )),
                events,
                next_event_ns,
            )
        } else if let Some(pending) = self.pending_writes.remove(&commit.write_id) {
            if let Some(memory) = self.memory.get_mut(&pending.window) {
                for (start, data) in &pending.chunks {
                    memory.write_from(pending.offset + *start, data);
                }
            }
            Self::status_response(ResponseStatus::Ok, None, events, next_event_ns)
        } else {
            Self::status_response(
                ResponseStatus::InvalidState,
                Some(format!("unknown write_id {}", commit.write_id)),
                events,
                next_event_ns,
            )
        };
        encode_response_frame(request_id, &response)
    }

    fn handle_write_abort(
        &mut self,
        request_id: u32,
        abort: crate::message::ExternalMemWriteAbortRequest,
    ) -> RhetResult<Vec<u8>> {
        let (events, next_event_ns) = self.take_events(abort.time_ns);
        if let Some(error) = self.status_fault("mem_write_abort") {
            return encode_response_frame(
                request_id,
                &Self::error_status(&error, events, next_event_ns),
            );
        }
        let response = if self.pending_writes.remove(&abort.write_id).is_some() {
            Self::status_response(ResponseStatus::Ok, None, events, next_event_ns)
        } else {
            Self::status_response(
                ResponseStatus::InvalidState,
                Some(format!("unknown write_id {}", abort.write_id)),
                events,
                next_event_ns,
            )
        };
        encode_response_frame(request_id, &response)
    }

    fn handle_mem_atomic(
        &mut self,
        request_id: u32,
        atomic: crate::message::ExternalAtomicRequest,
    ) -> RhetResult<Vec<u8>> {
        let (events, next_event_ns) = self.take_events(atomic.time_ns);
        if let Some(error) = self.status_fault("mem_atomic") {
            let response = ExternalMemAtomicResponse {
                status: error.status,
                detail: error.detail,
                old: None,
                events,
                next_event_ns,
            };
            return encode_response_frame(request_id, &response);
        }
        let width = atomic.access_size as usize;
        let response = match self.check_host_range(atomic.window, atomic.offset, width as u64) {
            Err((status, detail)) => ExternalMemAtomicResponse {
                status,
                detail: Some(detail),
                old: None,
                events,
                next_event_ns,
            },
            Ok(()) => {
                let (old, new_value) = {
                    let memory = self.memory.get(&atomic.window);
                    let old = memory
                        .and_then(|memory| memory.read_u(atomic.offset, width))
                        .unwrap_or(0)
                        & width_mask(atomic.access_size);
                    match apply_test_double_atomic(&atomic, old) {
                        Some(new) => (old, Some(new)),
                        None => (old, None),
                    }
                };
                if let Some(new) = new_value {
                    if let Some(memory) = self.memory.get_mut(&atomic.window) {
                        memory.write_u(atomic.offset, width, new);
                    }
                    let reported_old = if self.config.dirty_atomic_old {
                        old | !width_mask(atomic.access_size)
                    } else {
                        old
                    };
                    ExternalMemAtomicResponse {
                        status: ResponseStatus::Ok,
                        detail: None,
                        old: Some(reported_old),
                        events,
                        next_event_ns,
                    }
                } else {
                    ExternalMemAtomicResponse {
                        status: ResponseStatus::NotSupported,
                        detail: Some(format!(
                            "atomic op '{}' is not supported by test_double",
                            atomic.atomic_op
                        )),
                        old: None,
                        events,
                        next_event_ns,
                    }
                }
            }
        };
        encode_response_frame(request_id, &response)
    }

    fn handle_sync(
        &mut self,
        request_id: u32,
        sync: crate::message::ExternalSyncRequest,
    ) -> RhetResult<Vec<u8>> {
        let (events, next_event_ns) = self.take_events(sync.time_ns);
        if let Some(error) = self.status_fault("sync") {
            return encode_response_frame(
                request_id,
                &Self::error_status(&error, events, next_event_ns),
            );
        }
        let response = Self::status_response(ResponseStatus::Ok, None, events, next_event_ns);
        encode_response_frame(request_id, &response)
    }

    fn handle_quiesce(
        &mut self,
        request_id: u32,
        quiesce: crate::message::ExternalQuiesceRequest,
    ) -> RhetResult<Vec<u8>> {
        let (events, next_event_ns) = self.take_events(quiesce.time_ns);
        if let Some(error) = self.status_fault("quiesce") {
            return encode_response_frame(
                request_id,
                &Self::error_status(&error, events, next_event_ns),
            );
        }
        let response = Self::status_response(ResponseStatus::Ok, None, events, next_event_ns);
        encode_response_frame(request_id, &response)
    }

    fn handle_reset(
        &mut self,
        request_id: u32,
        reset: crate::message::ExternalResetRequest,
    ) -> RhetResult<Vec<u8>> {
        let (mut events, _) = self.take_events(reset.time_ns);
        if let Some(error) = self.status_fault("reset") {
            return encode_response_frame(request_id, &Self::error_status(&error, events, None));
        }
        for event in self.config.reset_events.clone() {
            let id = self.next_event_id;
            self.next_event_id = self.next_event_id.wrapping_add(1);
            let seq = events.len() as u32;
            events.push(event.to_wire(id, seq));
        }
        self.epoch = reset.epoch;
        self.pending_writes.clear();
        self.scheduled.clear();
        self.next_scheduled = 0;
        let response = Self::status_response(ResponseStatus::Ok, None, events, None);
        encode_response_frame(request_id, &response)
    }

    fn handle_shutdown(
        &mut self,
        request_id: u32,
        shutdown: crate::message::ExternalShutdownRequest,
    ) -> RhetResult<Vec<u8>> {
        let (events, next_event_ns) = self.take_events(shutdown.time_ns);
        if let Some(error) = self.status_fault("shutdown") {
            return encode_response_frame(
                request_id,
                &Self::error_status(&error, events, next_event_ns),
            );
        }
        let response = Self::status_response(ResponseStatus::Ok, None, events, next_event_ns);
        self.handshaken = false;
        encode_response_frame(request_id, &response)
    }

    fn hello_error(detail: String) -> ExternalHelloResponse {
        ExternalHelloResponse {
            status: ResponseStatus::ProtocolError,
            detail: Some(detail),
            protocol_version: None,
            adapter_name: None,
            adapter_version: None,
            events: Vec::new(),
            next_event_ns: None,
        }
    }

    fn status_error(detail: &str) -> StatusResponse {
        StatusResponse {
            status: ResponseStatus::ProtocolError,
            detail: Some(detail.into()),
            events: Vec::new(),
            next_event_ns: None,
        }
    }
}

fn width_mask(size: u32) -> u64 {
    match size {
        1 => u8::MAX as u64,
        2 => u16::MAX as u64,
        4 => u32::MAX as u64,
        _ => u64::MAX,
    }
}

fn sign_extend(value: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((value << shift) as i64) >> shift
}

fn apply_test_double_atomic(
    request: &crate::message::ExternalAtomicRequest,
    old: u64,
) -> Option<u64> {
    let mask = width_mask(request.access_size);
    let bits = request.access_size * 8;
    let src = request.src.unwrap_or(0) & mask;
    match request.atomic_op.as_str() {
        "cas" => {
            let expected = request.expected? & mask;
            let new_value = request.new_value? & mask;
            Some(if old == expected { new_value } else { old })
        }
        "swap" => Some(src & mask),
        "add" => Some(old.wrapping_add(src) & mask),
        "xor" => Some((old ^ src) & mask),
        "and" => Some((old & src) & mask),
        "or" => Some((old | src) & mask),
        "min" => Some(
            (if sign_extend(old, bits) <= sign_extend(src, bits) {
                old
            } else {
                src
            }) & mask,
        ),
        "max" => Some(
            (if sign_extend(old, bits) >= sign_extend(src, bits) {
                old
            } else {
                src
            }) & mask,
        ),
        "minu" => Some(old.min(src) & mask),
        "maxu" => Some(old.max(src) & mask),
        _ => None,
    }
}

impl Transport for TestDoubleTransport {
    fn name(&self) -> &str {
        "test_double"
    }

    fn exchange(&mut self, request_frame: &[u8]) -> RhetResult<Vec<u8>> {
        self.request_count = self.request_count.saturating_add(1);
        if self.config.disconnect_on_request == Some(self.request_count) {
            return Err(RhetError::ProtocolError(
                "test_double: injected connection closed".into(),
            ));
        }
        let fallback_request_id = request_frame
            .get(8..12)
            .map(|bytes| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .unwrap_or(0);
        let frame = match decode_frame(request_frame) {
            Ok(frame) => frame,
            Err(error) => {
                return encode_response_frame(
                    fallback_request_id,
                    &StatusResponse {
                        status: ResponseStatus::ProtocolError,
                        detail: Some(error.to_string()),
                        events: Vec::new(),
                        next_event_ns: None,
                    },
                );
            }
        };
        if frame.header.frame_type != FrameType::Request {
            return encode_response_frame(
                frame.header.request_id,
                &StatusResponse {
                    status: ResponseStatus::ProtocolError,
                    detail: Some("test_double: expected a request frame".into()),
                    events: Vec::new(),
                    next_event_ns: None,
                },
            );
        }
        let request_id = frame.header.request_id;
        let request = match parse_request(&frame.payload) {
            Ok(request) => request,
            Err(error) => {
                return encode_response_frame(
                    request_id,
                    &StatusResponse {
                        status: ResponseStatus::ProtocolError,
                        detail: Some(error.to_string()),
                        events: Vec::new(),
                        next_event_ns: None,
                    },
                );
            }
        };
        self.observe(&request);
        self.handle_request(request_id, request)
    }

    fn shutdown(&mut self) {
        self.handshaken = false;
    }
}

fn encode_response_frame<T: Serialize>(request_id: u32, response: &T) -> RhetResult<Vec<u8>> {
    let payload = encode_json_bounded(response, MAX_FRAME_PAYLOAD)?;
    encode_frame(FrameType::Response, request_id, &payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_parsing_is_strict() {
        assert_eq!(parse_endpoint("stdio").expect("stdio"), Endpoint::Stdio);
        assert_eq!(parse_endpoint("inproc").expect("inproc"), Endpoint::Inproc);
        assert_eq!(
            parse_endpoint("unix:/tmp/ext.sock").expect("unix"),
            Endpoint::Unix(PathBuf::from("/tmp/ext.sock"))
        );
        assert!(parse_endpoint("unix:").is_err());
        assert!(parse_endpoint("tcp:localhost:1").is_err());
        assert!(parse_endpoint("").is_err());
    }

    #[test]
    fn test_double_rejects_incompatible_hello_with_protocol_error() {
        use crate::message::{encode_json, ExternalHelloRequest, WindowSide};
        let hello = ExternalHelloRequest {
            op: "hello".into(),
            time_ns: 0,
            protocol_version: 2,
            boundary_id: "ext0".into(),
            adapter: "test_double".into(),
            capabilities: vec!["sync".into()],
            windows: Vec::new(),
            irqs: Vec::new(),
            epoch: 0,
            event_results: Vec::new(),
        };
        let payload = encode_json(&hello).expect("encode");
        let request = encode_frame(FrameType::Request, 1, &payload).expect("frame");
        let mut transport = TestDoubleTransport::new();
        let response = transport.exchange(&request).expect("exchange");
        let frame = decode_frame(&response).expect("decode");
        assert_eq!(frame.header.frame_type, FrameType::Response);
        assert_eq!(frame.header.request_id, 1);
        let parsed = crate::message::parse_hello_response(&frame.payload).expect("parse");
        assert_eq!(parsed.status, ResponseStatus::ProtocolError);
        assert!(!transport.handshaken);
        let _ = WindowSide::A;
    }
}
