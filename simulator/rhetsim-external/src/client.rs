//! Strict half-duplex request/response client for external adapters.

use crate::frame::{decode_frame, encode_frame, FrameType, MAX_FRAME_PAYLOAD};
use crate::message::{
    encode_hex, encode_json_bounded, parse_hello_response, parse_mem_atomic_response,
    parse_mem_read_response, parse_status_response, validate_event_results_size, Event,
    EventResult, ExternalAtomicRequest, ExternalHelloRequest, ExternalHelloResponse,
    ExternalMemReadRequest, ExternalMemReadResponse, ExternalMemWriteAbortRequest,
    ExternalMemWriteBeginRequest, ExternalMemWriteChunkRequest, ExternalMemWriteCommitRequest,
    ExternalMemWriteRequest, ExternalQuiesceRequest, ExternalResetRequest, ExternalShutdownRequest,
    ExternalSyncRequest, ResponseStatus, StatusResponse, EXTERNAL_MAX_MEM_BYTES,
    MAX_EVENTS_PER_RESPONSE, MAX_EXTERNAL_WRITE_BYTES,
};
use crate::transport::Transport;
use rhetsim_core::error::{RhetError, RhetResult};
use serde::Serialize;

/// Client side of one external-adapter connection.
pub struct ExternalClient {
    transport: Box<dyn Transport>,
    next_request_id: u32,
    roundtrips: u64,
    last_request_time: Option<u64>,
    last_event_time: Option<u64>,
    last_event_id: Option<u64>,
}

impl ExternalClient {
    /// Wrap `transport` in a client; the first handshake starts at request id 1.
    pub fn new(transport: Box<dyn Transport>) -> Self {
        Self {
            transport,
            next_request_id: 1,
            roundtrips: 0,
            last_request_time: None,
            last_event_time: None,
            last_event_id: None,
        }
    }

    /// Transport/adapter name.
    pub fn transport_name(&self) -> &str {
        self.transport.name()
    }

    /// Completed request/response exchanges.
    pub fn roundtrips(&self) -> u64 {
        self.roundtrips
    }

    /// Last virtual time sent on this connection.
    pub fn current_time_ns(&self) -> u64 {
        self.last_request_time.unwrap_or(0)
    }

    /// Perform the `hello` handshake and validate the negotiated response.
    pub fn handshake(&mut self, hello: &ExternalHelloRequest) -> RhetResult<ExternalHelloResponse> {
        // Every handshake epoch starts request ids at 1 and event identity
        // tracking for the new connection/epoch.
        self.next_request_id = 1;
        self.last_event_time = None;
        self.last_event_id = None;
        let payload = self.exchange(hello, hello.time_ns, &hello.event_results)?;
        let response = parse_hello_response(&payload)?;
        self.validate_response_meta(&response.events, response.next_event_ns, hello.time_ns)?;
        if response.status != ResponseStatus::Ok {
            return Err(protocol_error(format!(
                "external handshake rejected: {}{}",
                response.status.name(),
                detail_suffix(&response.detail)
            )));
        }
        if response.protocol_version != Some(1) {
            return Err(protocol_error(format!(
                "external handshake protocol_version {:?} != 1",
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
            return Err(protocol_error(
                "external handshake response is missing adapter_name",
            ));
        }
        if response
            .adapter_version
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
        {
            return Err(protocol_error(
                "external handshake response is missing adapter_version",
            ));
        }
        Ok(response)
    }

    /// Send `quiesce` at the current virtual time and require an `ok` status.
    pub fn quiesce(&mut self) -> RhetResult<StatusResponse> {
        let time_ns = self.current_time_ns();
        let request = ExternalQuiesceRequest {
            op: "quiesce".into(),
            time_ns,
            event_results: Vec::new(),
        };
        self.control(&request, time_ns, &[], "quiesce")
    }

    /// Send `reset` with the new epoch at the current virtual time.
    pub fn reset(&mut self, epoch: u32) -> RhetResult<StatusResponse> {
        let time_ns = self.current_time_ns();
        let request = ExternalResetRequest {
            op: "reset".into(),
            time_ns,
            epoch,
            event_results: Vec::new(),
        };
        let response = self.control(&request, time_ns, &[], "reset")?;
        // A reset clears adapter event state for the new epoch.
        self.last_event_time = None;
        self.last_event_id = None;
        Ok(response)
    }

    /// Send `shutdown` (best effort) and close the underlying transport.
    pub fn shutdown(&mut self) -> RhetResult<StatusResponse> {
        self.shutdown_with_results(Vec::new())
    }

    /// Send `shutdown` carrying pending event receipts, then close the
    /// underlying transport.
    pub fn shutdown_with_results(
        &mut self,
        event_results: Vec<EventResult>,
    ) -> RhetResult<StatusResponse> {
        let time_ns = self.current_time_ns();
        let request = ExternalShutdownRequest {
            op: "shutdown".into(),
            time_ns,
            event_results,
        };
        let result = self.control(&request, time_ns, &request.event_results, "shutdown");
        self.transport.shutdown();
        result
    }

    /// Send a `mem_read` request and return the validated response.
    pub fn mem_read(
        &mut self,
        time_ns: u64,
        window: u32,
        offset: u64,
        len: u32,
        event_results: Vec<EventResult>,
    ) -> RhetResult<ExternalMemReadResponse> {
        if len as usize > EXTERNAL_MAX_MEM_BYTES {
            return Err(RhetError::InvalidConfig(format!(
                "mem_read len {len} exceeds limit {EXTERNAL_MAX_MEM_BYTES}"
            )));
        }
        let request = ExternalMemReadRequest {
            op: "mem_read".into(),
            time_ns,
            window,
            offset,
            len,
            event_results,
        };
        let payload = self.exchange(&request, time_ns, &request.event_results)?;
        let response = parse_mem_read_response(&payload)?;
        self.validate_response_meta(&response.events, response.next_event_ns, time_ns)?;
        if response.status == ResponseStatus::Ok {
            let data = response
                .data
                .as_deref()
                .ok_or_else(|| protocol_error("mem_read response: ok requires data"))?;
            let decoded = crate::message::decode_hex(data)?;
            if decoded.len() != len as usize {
                return Err(protocol_error(format!(
                    "mem_read response data length {} does not match len {len}",
                    decoded.len()
                )));
            }
        }
        Ok(response)
    }

    /// Send a single-frame `mem_write` request.
    pub fn mem_write(
        &mut self,
        time_ns: u64,
        window: u32,
        offset: u64,
        data: &[u8],
        event_results: Vec<EventResult>,
    ) -> RhetResult<StatusResponse> {
        if data.len() > EXTERNAL_MAX_MEM_BYTES {
            return Err(RhetError::InvalidConfig(format!(
                "mem_write len {} exceeds limit {EXTERNAL_MAX_MEM_BYTES}",
                data.len()
            )));
        }
        let len = u32::try_from(data.len())
            .map_err(|_| RhetError::InvalidConfig("mem_write len overflows u32".into()))?;
        let request = ExternalMemWriteRequest {
            op: "mem_write".into(),
            time_ns,
            window,
            offset,
            len,
            data: encode_hex(data),
            event_results,
        };
        let payload = self.exchange(&request, time_ns, &request.event_results)?;
        let response = parse_status_response(&payload)?;
        self.validate_response_meta(&response.events, response.next_event_ns, time_ns)?;
        Ok(response)
    }

    /// Begin a two-phase `mem_write_begin` transaction.
    pub fn mem_write_begin(
        &mut self,
        time_ns: u64,
        window: u32,
        offset: u64,
        len: u64,
        write_id: u64,
        event_results: Vec<EventResult>,
    ) -> RhetResult<StatusResponse> {
        if len > MAX_EXTERNAL_WRITE_BYTES as u64 {
            return Err(RhetError::InvalidConfig(format!(
                "mem_write_begin len {len} exceeds limit {MAX_EXTERNAL_WRITE_BYTES}"
            )));
        }
        let request = ExternalMemWriteBeginRequest {
            op: "mem_write_begin".into(),
            time_ns,
            window,
            offset,
            len,
            write_id,
            event_results,
        };
        self.status_call(&request, time_ns, &request.event_results)
    }

    /// Send one chunk of a two-phase write transaction.
    pub fn mem_write_chunk(
        &mut self,
        time_ns: u64,
        write_id: u64,
        chunk_offset: u64,
        data: &[u8],
        event_results: Vec<EventResult>,
    ) -> RhetResult<StatusResponse> {
        if data.len() > EXTERNAL_MAX_MEM_BYTES {
            return Err(RhetError::InvalidConfig(format!(
                "mem_write_chunk len {} exceeds limit {EXTERNAL_MAX_MEM_BYTES}",
                data.len()
            )));
        }
        let request = ExternalMemWriteChunkRequest {
            op: "mem_write_chunk".into(),
            time_ns,
            write_id,
            chunk_offset,
            data: encode_hex(data),
            event_results,
        };
        self.status_call(&request, time_ns, &request.event_results)
    }

    /// Commit a two-phase write transaction atomically.
    pub fn mem_write_commit(
        &mut self,
        time_ns: u64,
        write_id: u64,
        event_results: Vec<EventResult>,
    ) -> RhetResult<StatusResponse> {
        let request = ExternalMemWriteCommitRequest {
            op: "mem_write_commit".into(),
            time_ns,
            write_id,
            event_results,
        };
        self.status_call(&request, time_ns, &request.event_results)
    }

    /// Abort a two-phase write transaction and discard staged data.
    pub fn mem_write_abort(
        &mut self,
        time_ns: u64,
        write_id: u64,
        event_results: Vec<EventResult>,
    ) -> RhetResult<StatusResponse> {
        let request = ExternalMemWriteAbortRequest {
            op: "mem_write_abort".into(),
            time_ns,
            write_id,
            event_results,
        };
        self.status_call(&request, time_ns, &request.event_results)
    }

    /// Send a `mem_atomic` request and return the validated response.
    #[allow(clippy::too_many_arguments)]
    pub fn mem_atomic(
        &mut self,
        time_ns: u64,
        window: u32,
        offset: u64,
        access_size: u32,
        atomic_op: &str,
        src: Option<u64>,
        expected: Option<u64>,
        new_value: Option<u64>,
        event_results: Vec<EventResult>,
    ) -> RhetResult<crate::message::ExternalMemAtomicResponse> {
        if !matches!(access_size, 1 | 2 | 4 | 8) {
            return Err(RhetError::InvalidConfig(format!(
                "mem_atomic access_size {access_size} must be 1, 2, 4 or 8"
            )));
        }
        let request = ExternalAtomicRequest {
            op: "mem_atomic".into(),
            time_ns,
            window,
            offset,
            access_size,
            atomic_op: atomic_op.to_string(),
            src,
            expected,
            new_value,
            event_results,
        };
        let payload = self.exchange(&request, time_ns, &request.event_results)?;
        let response = parse_mem_atomic_response(&payload)?;
        self.validate_response_meta(&response.events, response.next_event_ns, time_ns)?;
        Ok(response)
    }

    /// Send a `sync` request at `time_ns` and return the validated response.
    pub fn sync(
        &mut self,
        time_ns: u64,
        event_results: Vec<EventResult>,
    ) -> RhetResult<StatusResponse> {
        let request = ExternalSyncRequest {
            op: "sync".into(),
            time_ns,
            event_results,
        };
        self.status_call(&request, time_ns, &request.event_results)
    }

    fn status_call<T: Serialize>(
        &mut self,
        request: &T,
        time_ns: u64,
        event_results: &[EventResult],
    ) -> RhetResult<StatusResponse> {
        let payload = self.exchange(request, time_ns, event_results)?;
        let response = parse_status_response(&payload)?;
        self.validate_response_meta(&response.events, response.next_event_ns, time_ns)?;
        Ok(response)
    }

    fn control<T: Serialize>(
        &mut self,
        request: &T,
        time_ns: u64,
        event_results: &[EventResult],
        what: &str,
    ) -> RhetResult<StatusResponse> {
        let response = self.status_call(request, time_ns, event_results)?;
        if response.status != ResponseStatus::Ok {
            return Err(protocol_error(format!(
                "external {what} failed: {}{}",
                response.status.name(),
                detail_suffix(&response.detail)
            )));
        }
        Ok(response)
    }

    fn exchange<T: Serialize>(
        &mut self,
        request: &T,
        time_ns: u64,
        event_results: &[EventResult],
    ) -> RhetResult<Vec<u8>> {
        if let Some(last) = self.last_request_time {
            if time_ns < last {
                return Err(protocol_error(format!(
                    "request time_ns {time_ns} went backwards from {last}"
                )));
            }
        }
        validate_event_results_size(event_results)?;
        let payload = encode_json_bounded(request, MAX_FRAME_PAYLOAD)?;
        let request_id = self.next_request_id;
        self.next_request_id = request_id
            .checked_add(1)
            .ok_or_else(|| protocol_error("request_id overflow"))?;
        let frame = encode_frame(FrameType::Request, request_id, &payload)?;
        let response_frame = self.transport.exchange(&frame)?;
        self.roundtrips += 1;
        self.last_request_time = Some(time_ns);
        let response = decode_frame(&response_frame)?;
        if response.header.frame_type != FrameType::Response {
            return Err(protocol_error(
                "external response frame has request type instead of response",
            ));
        }
        if response.header.request_id != request_id {
            return Err(protocol_error(format!(
                "external response request_id {} does not match request {request_id}",
                response.header.request_id
            )));
        }
        Ok(response.payload)
    }

    fn validate_response_meta(
        &mut self,
        events: &[Event],
        next_event_ns: Option<u64>,
        request_time: u64,
    ) -> RhetResult<()> {
        if events.len() > MAX_EVENTS_PER_RESPONSE {
            return Err(protocol_error(format!(
                "events count {} exceeds limit {MAX_EVENTS_PER_RESPONSE}",
                events.len()
            )));
        }
        let mut last_event_time = self.last_event_time;
        let mut last_event_id = self.last_event_id;
        for (index, event) in events.iter().enumerate() {
            if let Some(previous) = last_event_id {
                if event.id() <= previous {
                    return Err(protocol_error(format!(
                        "event id {} is not greater than previous {previous}",
                        event.id()
                    )));
                }
            }
            last_event_id = Some(event.id());
            let expected_seq = u32::try_from(index)
                .map_err(|_| protocol_error("event sequence index overflows u32"))?;
            if event.seq() != expected_seq {
                return Err(protocol_error(format!(
                    "event seq {} is out of order (expected {expected_seq})",
                    event.seq()
                )));
            }
            if event.time_ns() > request_time {
                return Err(protocol_error(format!(
                    "event time {} exceeds request time {request_time}",
                    event.time_ns()
                )));
            }
            if let Some(previous) = last_event_time {
                if event.time_ns() < previous {
                    return Err(protocol_error(format!(
                        "event time {} goes backwards from previous {previous}",
                        event.time_ns()
                    )));
                }
            }
            last_event_time = Some(event.time_ns());
        }
        if let Some(next) = next_event_ns {
            if next <= request_time {
                return Err(protocol_error(format!(
                    "next_event_ns {next} must be greater than request time {request_time}"
                )));
            }
        }
        self.last_event_time = last_event_time;
        self.last_event_id = last_event_id;
        Ok(())
    }
}

fn detail_suffix(detail: &Option<String>) -> String {
    match detail {
        Some(value) if !value.trim().is_empty() => format!(" ({value})"),
        _ => String::new(),
    }
}

fn protocol_error(message: impl Into<String>) -> RhetError {
    RhetError::ProtocolError(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::decode_frame;
    use crate::message::{encode_json, parse_request, ExternalHelloResponse};
    use crate::transport::TestDoubleTransport;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    fn hello() -> ExternalHelloRequest {
        ExternalHelloRequest {
            op: "hello".into(),
            time_ns: 0,
            protocol_version: 1,
            boundary_id: "ext0".into(),
            adapter: "test_double".into(),
            capabilities: vec!["sync".into()],
            windows: Vec::new(),
            irqs: Vec::new(),
            epoch: 0,
            event_results: Vec::new(),
        }
    }

    #[test]
    fn handshake_and_controls_round_trip_with_test_double() {
        let mut client = ExternalClient::new(Box::new(TestDoubleTransport::new()));
        let response = client.handshake(&hello()).expect("handshake");
        assert_eq!(response.adapter_name.as_deref(), Some("test_double"));
        assert_eq!(response.protocol_version, Some(1));
        assert_eq!(client.roundtrips(), 1);
        client.quiesce().expect("quiesce");
        client.reset(1).expect("reset");
        client.shutdown().expect("shutdown");
        assert_eq!(client.roundtrips(), 4);
    }

    #[test]
    fn handshake_rejects_adapter_mismatch() {
        let mut hello = hello();
        hello.adapter = "qemu".into();
        let mut client = ExternalClient::new(Box::new(TestDoubleTransport::new()));
        assert!(matches!(
            client.handshake(&hello),
            Err(RhetError::ProtocolError(_))
        ));
    }

    struct BadTransport {
        mode: &'static str,
        calls: Arc<AtomicU32>,
        seen: Arc<Mutex<Vec<u32>>>,
    }

    impl Transport for BadTransport {
        fn name(&self) -> &str {
            "bad"
        }

        fn exchange(&mut self, request_frame: &[u8]) -> RhetResult<Vec<u8>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let frame = decode_frame(request_frame)?;
            self.seen.lock().unwrap().push(frame.header.request_id);
            let _ = parse_request(&frame.payload)?;
            match self.mode {
                "wrong_id" => encode_frame(
                    FrameType::Response,
                    frame.header.request_id + 1,
                    br#"{"status":"ok"}"#,
                ),
                "wrong_type" => encode_frame(
                    FrameType::Request,
                    frame.header.request_id,
                    br#"{"status":"ok"}"#,
                ),
                "bad_json" => encode_frame(
                    FrameType::Response,
                    frame.header.request_id,
                    b"not json",
                ),
                "missing_fields" => encode_frame(
                    FrameType::Response,
                    frame.header.request_id,
                    &encode_json(&ExternalHelloResponse {
                        status: ResponseStatus::Ok,
                        detail: None,
                        protocol_version: None,
                        adapter_name: None,
                        adapter_version: None,
                        events: Vec::new(),
                        next_event_ns: None,
                    })?,
                ),
                "event_too_late" => encode_frame(
                    FrameType::Response,
                    frame.header.request_id,
                    &encode_json(&ExternalHelloResponse {
                        status: ResponseStatus::Ok,
                        detail: None,
                        protocol_version: Some(1),
                        adapter_name: Some("bad".into()),
                        adapter_version: Some("1".into()),
                        events: vec![crate::message::Event::Irq {
                            id: 1,
                            time_ns: 5,
                            seq: 0,
                            irq_id: "irq0".into(),
                            action: "pulse".into(),
                        }],
                        next_event_ns: None,
                    })?,
                ),
                "next_not_future" => encode_frame(
                    FrameType::Response,
                    frame.header.request_id,
                    &encode_json(&ExternalHelloResponse {
                        status: ResponseStatus::Ok,
                        detail: None,
                        protocol_version: Some(1),
                        adapter_name: Some("bad".into()),
                        adapter_version: Some("1".into()),
                        events: Vec::new(),
                        next_event_ns: Some(0),
                    })?,
                ),
                "duplicate_event_id" | "backward_event_id" | "out_of_order_seq" => {
                    let event = |id: u64, seq: u32| crate::message::Event::Irq {
                        id,
                        time_ns: 0,
                        seq,
                        irq_id: "irq0".into(),
                        action: "pulse".into(),
                    };
                    let events = match self.mode {
                        "duplicate_event_id" => vec![event(1, 0), event(1, 1)],
                        "backward_event_id" => vec![event(2, 0), event(1, 1)],
                        _ => vec![event(1, 0), event(2, 2)],
                    };
                    encode_frame(
                        FrameType::Response,
                        frame.header.request_id,
                        &encode_json(&ExternalHelloResponse {
                            status: ResponseStatus::Ok,
                            detail: None,
                            protocol_version: Some(1),
                            adapter_name: Some("bad".into()),
                            adapter_version: Some("1".into()),
                            events,
                            next_event_ns: None,
                        })?,
                    )
                }
                _ => encode_frame(
                    FrameType::Response,
                    frame.header.request_id,
                    br#"{"status":"ok","adapter_name":"bad","adapter_version":"1","protocol_version":1}"#,
                ),
            }
        }

        fn shutdown(&mut self) {}
    }

    #[test]
    fn rejects_bad_response_frames_schema_and_events() {
        for mode in [
            "wrong_id",
            "wrong_type",
            "bad_json",
            "missing_fields",
            "event_too_late",
            "next_not_future",
            "duplicate_event_id",
            "backward_event_id",
            "out_of_order_seq",
        ] {
            let calls = Arc::new(AtomicU32::new(0));
            let seen = Arc::new(Mutex::new(Vec::new()));
            let transport = BadTransport {
                mode,
                calls: Arc::clone(&calls),
                seen: Arc::clone(&seen),
            };
            let mut client = ExternalClient::new(Box::new(transport));
            assert!(
                client.handshake(&hello()).is_err(),
                "mode {mode} was accepted"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1, "mode {mode}");
            assert_eq!(&*seen.lock().unwrap(), &[1], "mode {mode}");
        }
    }
}
