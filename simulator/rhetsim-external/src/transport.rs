//! Process and in-process transports for the external-adapter protocol.

use crate::frame::{decode_frame, decode_header, encode_frame, FrameType, HEADER_LEN};
use crate::message::{
    encode_json, parse_request, ExternalHelloResponse, Request, ResponseStatus, StatusResponse,
};
use rhetsim_core::error::{RhetError, RhetResult};
use serde::Serialize;
use std::io::ErrorKind;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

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
            Endpoint::Inproc => Ok(Box::new(TestDoubleTransport::new())),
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
                let mut child = spawn_process(command, false)?;
                match connect_unix_retry(&path, config.timeout) {
                    Ok(stream) => Ok(Box::new(UnixTransport::new(
                        adapter,
                        stream,
                        Some(child),
                        config.timeout,
                    ))),
                    Err(error) => {
                        terminate_child(&mut child, Duration::from_millis(0));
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
                Ok(Box::new(UnixTransport::new(
                    adapter,
                    stream,
                    None,
                    config.timeout,
                )))
            }
        }
        Endpoint::Stdio => {
            let command = config.command.as_ref().ok_or_else(|| {
                RhetError::InvalidConfig("stdio endpoint requires a command".into())
            })?;
            let mut child = spawn_process(command, true)?;
            let stdin = child.stdin.take().ok_or_else(|| {
                RhetError::RealizeFailed("stdio adapter has no stdin pipe".into())
            })?;
            let stdout = child.stdout.take().ok_or_else(|| {
                RhetError::RealizeFailed("stdio adapter has no stdout pipe".into())
            })?;
            Ok(Box::new(StdioTransport::new(
                adapter,
                stdin,
                stdout,
                child,
                config.timeout,
            )))
        }
    }
}

fn spawn_process(command: &[String], pipe_stdio: bool) -> RhetResult<Child> {
    let program = command
        .first()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| RhetError::InvalidConfig("external command argv is empty".into()))?;
    let mut cmd = Command::new(program);
    cmd.args(&command[1..]).stderr(Stdio::inherit());
    if pipe_stdio {
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null()).stdout(Stdio::null());
    }
    cmd.spawn().map_err(|error| {
        RhetError::RealizeFailed(format!("spawn external adapter '{program}': {error}"))
    })
}

fn connect_unix_retry(path: &PathBuf, timeout: Duration) -> RhetResult<UnixStream> {
    let deadline = Instant::now() + timeout;
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(error) => {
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
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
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
}

impl UnixTransport {
    fn new(
        name: impl Into<String>,
        stream: UnixStream,
        child: Option<Child>,
        timeout: Duration,
    ) -> Self {
        Self {
            name: name.into(),
            stream: Some(stream),
            child,
            timeout,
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
        write_all_fd(fd, request_frame, deadline)?;
        read_frame_bytes_fd(fd, deadline)
    }

    fn shutdown(&mut self) {
        self.stream.take();
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child, self.timeout.min(Duration::from_secs(2)));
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
}

impl StdioTransport {
    fn new(
        name: impl Into<String>,
        stdin: ChildStdin,
        stdout: ChildStdout,
        child: Child,
        timeout: Duration,
    ) -> Self {
        Self {
            name: name.into(),
            stdin: Some(stdin),
            stdout: Some(stdout),
            child: Some(child),
            timeout,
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
        write_all_fd(in_fd, request_frame, deadline)?;
        read_frame_bytes_fd(out_fd, deadline)
    }

    fn shutdown(&mut self) {
        self.stdin.take();
        self.stdout.take();
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child, self.timeout.min(Duration::from_secs(2)));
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

/// Deterministic in-process adapter transport (test double).
///
/// Implements the handshake and control messages; data-plane operations answer
/// `not_supported` until they are wired up in the data-plane phase.
pub struct TestDoubleTransport {
    adapter_name: String,
    adapter_version: String,
    handshaken: bool,
    epoch: u32,
}

impl Default for TestDoubleTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl TestDoubleTransport {
    /// Create a fresh in-process test double adapter.
    pub fn new() -> Self {
        Self {
            adapter_name: "test_double".into(),
            adapter_version: env!("CARGO_PKG_VERSION").into(),
            handshaken: false,
            epoch: 0,
        }
    }

    /// Current handshake epoch observed by the test double.
    pub fn epoch(&self) -> u32 {
        self.epoch
    }
}

impl Transport for TestDoubleTransport {
    fn name(&self) -> &str {
        "test_double"
    }

    fn exchange(&mut self, request_frame: &[u8]) -> RhetResult<Vec<u8>> {
        let frame = decode_frame(request_frame)?;
        if frame.header.frame_type != FrameType::Request {
            return Err(RhetError::ProtocolError(
                "test_double: expected a request frame".into(),
            ));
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
        match request {
            Request::Hello(hello) => {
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
                    ExternalHelloResponse {
                        status: ResponseStatus::Ok,
                        detail: None,
                        protocol_version: Some(1),
                        adapter_name: Some(self.adapter_name.clone()),
                        adapter_version: Some(self.adapter_version.clone()),
                        events: Vec::new(),
                        next_event_ns: None,
                    }
                };
                encode_response_frame(request_id, &response)
            }
            Request::Quiesce(_) | Request::Shutdown(_) | Request::Sync(_) => {
                if !self.handshaken {
                    return encode_response_frame(
                        request_id,
                        &Self::status_error("adapter is not handshaken"),
                    );
                }
                encode_response_frame(
                    request_id,
                    &StatusResponse {
                        status: ResponseStatus::Ok,
                        detail: None,
                        events: Vec::new(),
                        next_event_ns: None,
                    },
                )
            }
            Request::Reset(reset) => {
                if !self.handshaken {
                    return encode_response_frame(
                        request_id,
                        &Self::status_error("adapter is not handshaken"),
                    );
                }
                self.epoch = reset.epoch;
                encode_response_frame(
                    request_id,
                    &StatusResponse {
                        status: ResponseStatus::Ok,
                        detail: None,
                        events: Vec::new(),
                        next_event_ns: None,
                    },
                )
            }
            Request::MemRead(_)
            | Request::MemWrite(_)
            | Request::MemWriteBegin(_)
            | Request::MemWriteChunk(_)
            | Request::MemWriteCommit(_)
            | Request::MemWriteAbort(_)
            | Request::MemAtomic(_) => encode_response_frame(
                request_id,
                &StatusResponse {
                    status: ResponseStatus::NotSupported,
                    detail: Some("test_double data plane is not implemented in EXT-1".into()),
                    events: Vec::new(),
                    next_event_ns: None,
                },
            ),
        }
    }

    fn shutdown(&mut self) {
        self.handshaken = false;
    }
}

impl TestDoubleTransport {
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

fn encode_response_frame<T: Serialize>(request_id: u32, response: &T) -> RhetResult<Vec<u8>> {
    let payload = encode_json(response)?;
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
        use crate::message::{ExternalHelloRequest, WindowSide};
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
