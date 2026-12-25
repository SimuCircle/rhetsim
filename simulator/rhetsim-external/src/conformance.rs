//! Reusable external-adapter protocol conformance suite.
//!
//! Runs the same wire-contract checks against any `Transport` factory
//! (in-process test double, stdio process or Unix socket bridge).

use crate::client::ExternalClient;
use crate::frame::{
    decode_frame, encode_frame, Frame, FrameHeader, FrameType, MAX_FRAME_PAYLOAD, PROTOCOL_VERSION,
};
use crate::message::{
    decode_hex, encode_json, parse_hello_response, parse_status_response, Event, EventResult,
    ExternalHelloRequest, IrqKind, ResponseStatus, WindowSide,
};
use crate::transport::Transport;
use rhetsim_core::error::{RhetError, RhetResult};
use serde::Serialize;
use serde_json::json;

/// Result of one conformance check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConformanceCheck {
    /// Stable check name.
    pub name: String,
    /// Whether the check passed.
    pub passed: bool,
    /// Failure detail, when the check failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Aggregate conformance report for one adapter configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConformanceReport {
    /// Adapter kind from the hello request.
    pub adapter: String,
    /// Protocol version requested.
    pub protocol_version: u32,
    /// Individual check results in execution order.
    pub checks: Vec<ConformanceCheck>,
}

impl ConformanceReport {
    /// Whether every check passed.
    pub fn passed(&self) -> bool {
        self.checks.iter().all(|check| check.passed)
    }

    /// Failed checks.
    pub fn failed_checks(&self) -> Vec<&ConformanceCheck> {
        self.checks.iter().filter(|check| !check.passed).collect()
    }

    /// Human-readable summary used by gates and tests.
    pub fn summary(&self) -> String {
        let passed = self.checks.iter().filter(|check| check.passed).count();
        let mut out = format!(
            "adapter={} protocol_version={} {passed}/{} checks passed",
            self.adapter,
            self.protocol_version,
            self.checks.len()
        );
        for check in &self.checks {
            out.push('\n');
            out.push_str(&format!(
                "  {}: {}{}",
                check.name,
                if check.passed { "ok" } else { "FAILED" },
                check
                    .detail
                    .as_deref()
                    .map(|detail| format!(" ({detail})"))
                    .unwrap_or_default()
            ));
        }
        out
    }
}

/// Run the full conformance suite against fresh transports from `open`.
pub fn run_conformance<F>(mut open: F, hello: &ExternalHelloRequest) -> ConformanceReport
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut checks = Vec::new();
    push_check(&mut checks, "handshake", check_handshake(&mut open, hello));
    push_check(
        &mut checks,
        "request_id_echo",
        check_request_id_echo(&mut open, hello),
    );
    push_check(
        &mut checks,
        "unsupported_protocol_version",
        check_unsupported_version(&mut open, hello),
    );
    push_check(
        &mut checks,
        "unknown_fields_rejected",
        check_unknown_fields(&mut open, hello),
    );
    push_check(
        &mut checks,
        "bad_frame_rejected",
        check_bad_frame(&mut open),
    );
    push_check(
        &mut checks,
        "malformed_json_rejected",
        check_malformed_json(&mut open, hello),
    );
    push_check(
        &mut checks,
        "oversized_payload_len_rejected",
        check_oversized_payload_len(&mut open),
    );
    push_check(
        &mut checks,
        "duplicate_keys_rejected",
        check_duplicate_keys(&mut open, hello),
    );
    push_check(
        &mut checks,
        "memory_roundtrip",
        check_memory_roundtrip(&mut open, hello),
    );
    push_check(
        &mut checks,
        "atomic_ops",
        check_atomic_ops(&mut open, hello),
    );
    push_check(
        &mut checks,
        "two_phase_write",
        check_two_phase_write(&mut open, hello),
    );
    push_check(
        &mut checks,
        "sync_and_event_results",
        check_sync(&mut open, hello),
    );
    push_check(
        &mut checks,
        "chunk_gap_overlap_unknown_rejected",
        check_chunk_validation(&mut open, hello),
    );
    push_check(
        &mut checks,
        "irq_events_and_next_event_timing",
        check_irq_events_and_next_event_timing(&mut open, hello),
    );
    push_check(&mut checks, "lifecycle", check_lifecycle(&mut open, hello));
    push_check(
        &mut checks,
        "reset_cleanup",
        check_reset_cleanup(&mut open, hello),
    );
    ConformanceReport {
        adapter: hello.adapter.clone(),
        protocol_version: hello.protocol_version,
        checks,
    }
}

fn push_check(checks: &mut Vec<ConformanceCheck>, name: &str, result: RhetResult<()>) {
    let (passed, detail) = match result {
        Ok(()) => (true, None),
        Err(error) => (false, Some(error.to_string())),
    };
    checks.push(ConformanceCheck {
        name: name.to_string(),
        passed,
        detail,
    });
}

fn conformance_error(message: impl Into<String>) -> RhetError {
    RhetError::ProtocolError(message.into())
}

fn expect_ok_status(response: &crate::message::StatusResponse, what: &str) -> RhetResult<()> {
    if response.status == ResponseStatus::Ok {
        Ok(())
    } else {
        Err(conformance_error(format!(
            "{what}: expected ok, got {} ({:?})",
            response.status.name(),
            response.detail
        )))
    }
}

fn side_a_window(hello: &ExternalHelloRequest) -> RhetResult<&crate::message::WindowDesc> {
    hello
        .windows
        .iter()
        .find(|window| window.side == crate::message::WindowSide::A)
        .ok_or_else(|| conformance_error("hello declares no side-A window"))
}

fn check_handshake<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut client = ExternalClient::new(open()?);
    let response = client.handshake(hello)?;
    if response.protocol_version != Some(1) {
        return Err(conformance_error(format!(
            "handshake protocol_version {:?} != 1",
            response.protocol_version
        )));
    }
    if response
        .adapter_name
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        return Err(conformance_error("handshake adapter_name is empty"));
    }
    if response
        .adapter_version
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        return Err(conformance_error("handshake adapter_version is empty"));
    }
    Ok(())
}

fn send_raw<T: Serialize>(
    transport: &mut dyn Transport,
    request_id: u32,
    payload: &T,
) -> RhetResult<crate::frame::Frame> {
    let payload = encode_json(payload)?;
    send_raw_payload(transport, request_id, &payload)
}

fn send_raw_payload(
    transport: &mut dyn Transport,
    request_id: u32,
    payload: &[u8],
) -> RhetResult<Frame> {
    let frame = encode_frame(FrameType::Request, request_id, payload)?;
    let response = transport.exchange(&frame)?;
    decode_frame(&response)
}

fn expect_protocol_error_frame(
    frame: &Frame,
    expected_request_id: u32,
    what: &str,
) -> RhetResult<()> {
    if frame.header.frame_type != FrameType::Response {
        return Err(conformance_error(format!(
            "{what}: response frame has wrong type"
        )));
    }
    if frame.header.request_id != expected_request_id {
        return Err(conformance_error(format!(
            "{what}: response request_id {} does not echo {expected_request_id}",
            frame.header.request_id
        )));
    }
    let response = parse_status_response(&frame.payload)?;
    if response.status != ResponseStatus::ProtocolError {
        return Err(conformance_error(format!(
            "{what}: returned status {} instead of protocol_error",
            response.status.name()
        )));
    }
    Ok(())
}

fn send_handshake_raw(
    transport: &mut dyn Transport,
    request_id: u32,
    hello: &ExternalHelloRequest,
) -> RhetResult<()> {
    let frame = send_raw(transport, request_id, hello)?;
    let response = parse_hello_response(&frame.payload)?;
    if response.status != ResponseStatus::Ok {
        return Err(conformance_error(format!(
            "handshake failed before negative check: {}",
            response.status.name()
        )));
    }
    Ok(())
}

fn check_request_id_echo<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut transport = open()?;
    let request_id = 0x1234_5678;
    let frame = send_raw(&mut *transport, request_id, hello)?;
    if frame.header.frame_type != FrameType::Response {
        return Err(conformance_error("response frame has wrong type"));
    }
    if frame.header.request_id != request_id {
        return Err(conformance_error(format!(
            "response request_id {} does not echo {request_id}",
            frame.header.request_id
        )));
    }
    let response = parse_hello_response(&frame.payload)?;
    if response.status != ResponseStatus::Ok {
        return Err(conformance_error(format!(
            "raw hello status is {}",
            response.status.name()
        )));
    }
    Ok(())
}

fn check_unsupported_version<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut transport = open()?;
    let mut unsupported = hello.clone();
    unsupported.protocol_version = 2;
    match send_raw(&mut *transport, 1, &unsupported) {
        Ok(frame) => {
            let response = parse_hello_response(&frame.payload)?;
            if response.status == ResponseStatus::Ok {
                return Err(conformance_error(
                    "adapter accepted unsupported protocol_version 2",
                ));
            }
            Ok(())
        }
        Err(error) => Err(conformance_error(format!(
            "unsupported protocol version closed connection instead of returning protocol_error: {error}"
        ))),
    }
}

fn check_unknown_fields<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut transport = open()?;
    send_handshake_raw(&mut *transport, 1, hello)?;
    let payload = json!({"op": "sync", "time_ns": 1, "extra": true});
    let frame = send_raw(&mut *transport, 2, &payload)?;
    expect_protocol_error_frame(&frame, 2, "unknown request field")
}

fn check_bad_frame<F>(open: &mut F) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut transport = open()?;
    let mut frame = encode_frame(FrameType::Request, 1, b"{}")?;
    frame[0] = b'X';
    let response = transport.exchange(&frame).map_err(|error| {
        conformance_error(format!(
            "bad frame closed connection instead of returning protocol_error: {error}"
        ))
    })?;
    let frame = decode_frame(&response)?;
    expect_protocol_error_frame(&frame, 1, "bad frame")
}

fn check_malformed_json<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut transport = open()?;
    send_handshake_raw(&mut *transport, 1, hello)?;
    let frame = send_raw_payload(&mut *transport, 2, b"{not-json")?;
    expect_protocol_error_frame(&frame, 2, "malformed JSON request")
}

fn check_oversized_payload_len<F>(open: &mut F) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut transport = open()?;
    let header = FrameHeader {
        version: PROTOCOL_VERSION,
        frame_type: FrameType::Request,
        flags: 0,
        request_id: 7,
        payload_len: (MAX_FRAME_PAYLOAD + 1) as u32,
    };
    let response = transport.exchange(&header.encode()).map_err(|error| {
        conformance_error(format!(
            "oversized payload_len header closed connection instead of returning protocol_error: {error}"
        ))
    })?;
    let frame = decode_frame(&response)?;
    expect_protocol_error_frame(&frame, 7, "oversized payload_len header")
}

fn check_duplicate_keys<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut transport = open()?;
    send_handshake_raw(&mut *transport, 1, hello)?;
    let frame = send_raw_payload(
        &mut *transport,
        2,
        br#"{"op":"sync","time_ns":0,"time_ns":1}"#,
    )?;
    expect_protocol_error_frame(&frame, 2, "duplicate JSON key")
}

fn check_memory_roundtrip<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let window = side_a_window(hello)?;
    if window.size < 8 {
        return Err(conformance_error("side-A window is smaller than 8 bytes"));
    }
    let mut client = ExternalClient::new(open()?);
    client.handshake(hello)?;
    let data = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
    let write = client.mem_write(1, window.id, 0, &data, Vec::new())?;
    expect_ok_status(&write, "mem_write")?;
    let read = client.mem_read(2, window.id, 0, 8, Vec::new())?;
    if read.status != ResponseStatus::Ok {
        return Err(conformance_error(format!(
            "mem_read status {}",
            read.status.name()
        )));
    }
    let decoded = decode_hex(read.data.as_deref().unwrap_or(""))?;
    if decoded != data {
        return Err(conformance_error("mem_read returned different bytes"));
    }
    let out = client.mem_write(3, window.id, window.size, &[1], Vec::new())?;
    if out.status != ResponseStatus::Unmapped {
        return Err(conformance_error(format!(
            "out-of-range write returned {} instead of unmapped",
            out.status.name()
        )));
    }
    Ok(())
}

fn check_atomic_ops<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let window = side_a_window(hello)?;
    if window.size < 8 {
        return Err(conformance_error("side-A window is smaller than 8 bytes"));
    }
    let mut client = ExternalClient::new(open()?);
    client.handshake(hello)?;
    let write = client.mem_write(1, window.id, 0, &5u64.to_le_bytes(), Vec::new())?;
    expect_ok_status(&write, "atomic init write")?;
    let add = client.mem_atomic(2, window.id, 0, 8, "add", Some(3), None, None, Vec::new())?;
    if add.status == ResponseStatus::NotSupported {
        return Ok(());
    }
    if add.status != ResponseStatus::Ok || add.old != Some(5) {
        return Err(conformance_error(format!(
            "mem_atomic add returned status {} old {:?}",
            add.status.name(),
            add.old
        )));
    }
    let read = client.mem_read(3, window.id, 0, 8, Vec::new())?;
    let value = decode_hex(read.data.as_deref().unwrap_or(""))?;
    if value != 8u64.to_le_bytes() {
        return Err(conformance_error("mem_atomic add did not update memory"));
    }
    let cas = client.mem_atomic(
        4,
        window.id,
        0,
        8,
        "cas",
        None,
        Some(8),
        Some(9),
        Vec::new(),
    )?;
    if cas.status == ResponseStatus::NotSupported {
        return Ok(());
    }
    if cas.status != ResponseStatus::Ok || cas.old != Some(8) {
        return Err(conformance_error(format!(
            "mem_atomic cas returned status {} old {:?}",
            cas.status.name(),
            cas.old
        )));
    }
    let read = client.mem_read(5, window.id, 0, 8, Vec::new())?;
    let value = decode_hex(read.data.as_deref().unwrap_or(""))?;
    if value != 9u64.to_le_bytes() {
        return Err(conformance_error("mem_atomic cas did not update memory"));
    }
    Ok(())
}

fn check_two_phase_write<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let window = side_a_window(hello)?;
    if window.size < 8 {
        return Err(conformance_error("side-A window is smaller than 8 bytes"));
    }
    let mut client = ExternalClient::new(open()?);
    client.handshake(hello)?;
    let write = client.mem_write(1, window.id, 0, &[1, 2, 3, 4], Vec::new())?;
    expect_ok_status(&write, "initial write")?;
    let begin = client.mem_write_begin(2, window.id, 0, 4, 0x41, Vec::new())?;
    expect_ok_status(&begin, "mem_write_begin")?;
    let chunk = client.mem_write_chunk(3, 0x41, 0, &[9, 9], Vec::new())?;
    expect_ok_status(&chunk, "mem_write_chunk")?;
    let abort = client.mem_write_abort(4, 0x41, Vec::new())?;
    expect_ok_status(&abort, "mem_write_abort")?;
    let read = client.mem_read(5, window.id, 0, 4, Vec::new())?;
    if decode_hex(read.data.as_deref().unwrap_or(""))? != vec![1, 2, 3, 4] {
        return Err(conformance_error("aborted two-phase write modified memory"));
    }
    let begin = client.mem_write_begin(6, window.id, 0, 4, 0x42, Vec::new())?;
    expect_ok_status(&begin, "mem_write_begin commit")?;
    let chunk = client.mem_write_chunk(7, 0x42, 0, &[0xa, 0xb], Vec::new())?;
    expect_ok_status(&chunk, "mem_write_chunk 1")?;
    let chunk = client.mem_write_chunk(8, 0x42, 2, &[0xc, 0xd], Vec::new())?;
    expect_ok_status(&chunk, "mem_write_chunk 2")?;
    let commit = client.mem_write_commit(9, 0x42, Vec::new())?;
    expect_ok_status(&commit, "mem_write_commit")?;
    let read = client.mem_read(10, window.id, 0, 4, Vec::new())?;
    if decode_hex(read.data.as_deref().unwrap_or(""))? != vec![0xa, 0xb, 0xc, 0xd] {
        return Err(conformance_error("committed write not visible"));
    }
    Ok(())
}

fn check_sync<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut client = ExternalClient::new(open()?);
    client.handshake(hello)?;
    let results = vec![EventResult {
        event_id: 1,
        status: ResponseStatus::Ok,
        detail: None,
        data: None,
        old: None,
    }];
    let response = client.sync(100, results)?;
    expect_ok_status(&response, "sync")?;
    if response.next_event_ns.is_some_and(|next| next <= 100) {
        return Err(conformance_error("sync next_event_ns is not in the future"));
    }
    let repeat = client.sync(100, Vec::new())?;
    expect_ok_status(&repeat, "idempotent sync")?;
    Ok(())
}

fn check_lifecycle<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut client = ExternalClient::new(open()?);
    client.handshake(hello)?;
    client.quiesce()?;
    client.handshake(hello)?;
    client.reset(1)?;
    let mut next = hello.clone();
    next.epoch = 1;
    client.handshake(&next)?;
    client.shutdown()?;
    Ok(())
}

fn check_chunk_validation<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let window = side_a_window(hello)?;
    let mut client = ExternalClient::new(open()?);
    client.handshake(hello)?;

    let unknown_chunk = client.mem_write_chunk(1, 0x55, 0, &[1, 2], Vec::new())?;
    if unknown_chunk.status != ResponseStatus::InvalidState {
        return Err(conformance_error(format!(
            "chunk with unknown write_id returned {} instead of invalid_state",
            unknown_chunk.status.name()
        )));
    }
    let unknown_commit = client.mem_write_commit(2, 0x55, Vec::new())?;
    if unknown_commit.status != ResponseStatus::InvalidState {
        return Err(conformance_error(format!(
            "commit with unknown write_id returned {} instead of invalid_state",
            unknown_commit.status.name()
        )));
    }
    let unknown_abort = client.mem_write_abort(3, 0x55, Vec::new())?;
    if unknown_abort.status != ResponseStatus::InvalidState {
        return Err(conformance_error(format!(
            "abort with unknown write_id returned {} instead of invalid_state",
            unknown_abort.status.name()
        )));
    }

    let begin = client.mem_write_begin(4, window.id, 0, 4, 0x56, Vec::new())?;
    expect_ok_status(&begin, "overlap begin")?;
    let chunk = client.mem_write_chunk(5, 0x56, 0, &[1, 2], Vec::new())?;
    expect_ok_status(&chunk, "overlap staged chunk")?;
    let overlap = client.mem_write_chunk(6, 0x56, 1, &[9, 9], Vec::new())?;
    if overlap.status != ResponseStatus::ProtocolError {
        return Err(conformance_error(format!(
            "overlapping chunk returned {} instead of protocol_error",
            overlap.status.name()
        )));
    }
    let abort = client.mem_write_abort(7, 0x56, Vec::new())?;
    expect_ok_status(&abort, "overlap abort")?;

    let begin = client.mem_write_begin(8, window.id, 0, 4, 0x57, Vec::new())?;
    expect_ok_status(&begin, "gap begin")?;
    let chunk = client.mem_write_chunk(9, 0x57, 0, &[1, 2], Vec::new())?;
    expect_ok_status(&chunk, "gap staged chunk")?;
    let gap = client.mem_write_commit(10, 0x57, Vec::new())?;
    if gap.status != ResponseStatus::ProtocolError {
        return Err(conformance_error(format!(
            "commit with a chunk gap returned {} instead of protocol_error",
            gap.status.name()
        )));
    }
    let abort = client.mem_write_abort(11, 0x57, Vec::new())?;
    expect_ok_status(&abort, "gap abort")?;
    Ok(())
}

fn check_irq_events_and_next_event_timing<F>(
    open: &mut F,
    hello: &ExternalHelloRequest,
) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let mut client = ExternalClient::new(open()?);
    client.handshake(hello)?;
    let mut now = 100u64;
    for _ in 0..4 {
        let response = client.sync(now, Vec::new())?;
        expect_ok_status(&response, "event timing sync")?;
        for event in &response.events {
            match event {
                Event::Irq { irq_id, action, .. } => {
                    let Some(declared) = hello.irqs.iter().find(|irq| irq.id == *irq_id) else {
                        return Err(conformance_error(format!(
                            "irq event references undeclared irq '{irq_id}'"
                        )));
                    };
                    let valid = match declared.kind {
                        IrqKind::Level => matches!(action.as_str(), "raise" | "lower"),
                        IrqKind::Edge => action == "pulse",
                    };
                    if !valid {
                        return Err(conformance_error(format!(
                            "irq event action '{action}' is invalid for {} irq '{irq_id}'",
                            declared.kind.name()
                        )));
                    }
                }
                Event::LocalMem {
                    window,
                    offset,
                    len,
                    ..
                } => {
                    let Some(desc) = hello.windows.iter().find(|candidate| {
                        candidate.id == *window && candidate.side == WindowSide::B
                    }) else {
                        return Err(conformance_error(format!(
                            "local_mem event references undeclared side-b window {window}"
                        )));
                    };
                    match offset.checked_add(u64::from(*len)) {
                        Some(end) if end <= desc.size => {}
                        _ => {
                            return Err(conformance_error(format!(
                                "local_mem event range {offset:#x}+{len} exceeds window {:#x}",
                                desc.size
                            )));
                        }
                    }
                }
            }
        }
        match response.next_event_ns {
            Some(next) => {
                if next <= now {
                    return Err(conformance_error(format!(
                        "next_event_ns {next} is not after sync time {now}"
                    )));
                }
                now = next;
            }
            None => break,
        }
    }
    Ok(())
}

fn check_reset_cleanup<F>(open: &mut F, hello: &ExternalHelloRequest) -> RhetResult<()>
where
    F: FnMut() -> RhetResult<Box<dyn Transport>>,
{
    let window = side_a_window(hello)?;
    let mut client = ExternalClient::new(open()?);
    client.handshake(hello)?;
    let before = client.sync(100, Vec::new())?;
    expect_ok_status(&before, "pre-reset sync")?;
    let begin = client.mem_write_begin(101, window.id, 0, 4, 0x77, Vec::new())?;
    expect_ok_status(&begin, "pre-reset begin")?;
    let chunk = client.mem_write_chunk(102, 0x77, 0, &[1, 2], Vec::new())?;
    expect_ok_status(&chunk, "pre-reset chunk")?;

    let reset = client.reset(1)?;
    expect_ok_status(&reset, "reset")?;
    let mut next = hello.clone();
    next.epoch = 1;
    next.time_ns = client.current_time_ns();
    client.handshake(&next)?;
    let commit = client.mem_write_commit(103, 0x77, Vec::new())?;
    if commit.status != ResponseStatus::InvalidState {
        return Err(conformance_error(format!(
            "staged write survived reset: commit returned {} instead of invalid_state",
            commit.status.name()
        )));
    }
    let after = client.sync(200, Vec::new())?;
    expect_ok_status(&after, "post-reset sync")?;
    if (!before.events.is_empty() || before.next_event_ns.is_some())
        && (!after.events.is_empty() || after.next_event_ns.is_some())
    {
        return Err(conformance_error(
            "events or deadlines survived reset into the next epoch",
        ));
    }
    Ok(())
}
