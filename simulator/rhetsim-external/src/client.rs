//! Strict half-duplex request/response client for external adapters.

use crate::frame::{decode_frame, encode_frame, FrameType};
use crate::message::{
    encode_json, parse_hello_response, parse_status_response, Event, ExternalHelloRequest,
    ExternalHelloResponse, ExternalQuiesceRequest, ExternalResetRequest, ExternalShutdownRequest,
    ResponseStatus, MAX_EVENTS_PER_RESPONSE,
};
use crate::transport::Transport;
use rhetsim_core::error::{RhetError, RhetResult};
use serde::Serialize;

/// Client side of one external-adapter connection.
pub struct ExternalClient {
    transport: Box<dyn Transport>,
    next_request_id: u32,
    roundtrips: u64,
}

impl ExternalClient {
    /// Wrap `transport` in a client; the first handshake starts at request id 1.
    pub fn new(transport: Box<dyn Transport>) -> Self {
        Self {
            transport,
            next_request_id: 1,
            roundtrips: 0,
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

    /// Perform the `hello` handshake and validate the negotiated response.
    pub fn handshake(&mut self, hello: &ExternalHelloRequest) -> RhetResult<ExternalHelloResponse> {
        // Every handshake epoch starts request ids at 1.
        self.next_request_id = 1;
        let payload = self.exchange(hello)?;
        let response = parse_hello_response(&payload)?;
        validate_event_times(&response.events, hello.time_ns)?;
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

    /// Send `quiesce` and require an `ok` status.
    pub fn quiesce(&mut self) -> RhetResult<()> {
        let request = ExternalQuiesceRequest {
            op: "quiesce".into(),
            time_ns: 0,
            event_results: Vec::new(),
        };
        self.control(&request, "quiesce")
    }

    /// Send `reset` with the new epoch and require an `ok` status.
    pub fn reset(&mut self, epoch: u32) -> RhetResult<()> {
        let request = ExternalResetRequest {
            op: "reset".into(),
            time_ns: 0,
            epoch,
            event_results: Vec::new(),
        };
        self.control(&request, "reset")
    }

    /// Send `shutdown` (best effort) and close the underlying transport.
    pub fn shutdown(&mut self) -> RhetResult<()> {
        let request = ExternalShutdownRequest {
            op: "shutdown".into(),
            time_ns: 0,
            event_results: Vec::new(),
        };
        let result = self.control(&request, "shutdown");
        self.transport.shutdown();
        result
    }

    fn control<T: Serialize>(&mut self, request: &T, what: &str) -> RhetResult<()> {
        let payload = self.exchange(request)?;
        let response = parse_status_response(&payload)?;
        validate_event_times(&response.events, 0)?;
        if response.status != ResponseStatus::Ok {
            return Err(protocol_error(format!(
                "external {what} failed: {}{}",
                response.status.name(),
                detail_suffix(&response.detail)
            )));
        }
        Ok(())
    }

    fn exchange<T: Serialize>(&mut self, request: &T) -> RhetResult<Vec<u8>> {
        let payload = encode_json(request)?;
        let request_id = self.next_request_id;
        self.next_request_id = request_id
            .checked_add(1)
            .ok_or_else(|| protocol_error("request_id overflow"))?;
        let frame = encode_frame(FrameType::Request, request_id, &payload)?;
        let response_frame = self.transport.exchange(&frame)?;
        self.roundtrips += 1;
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
}

fn validate_event_times(events: &[Event], request_time: u64) -> RhetResult<()> {
    if events.len() > MAX_EVENTS_PER_RESPONSE {
        return Err(protocol_error(format!(
            "events count {} exceeds limit {MAX_EVENTS_PER_RESPONSE}",
            events.len()
        )));
    }
    let mut last_time = None;
    for event in events {
        if event.time_ns() > request_time {
            return Err(protocol_error(format!(
                "event time {} exceeds request time {request_time}",
                event.time_ns()
            )));
        }
        if let Some(previous) = last_time {
            if event.time_ns() < previous {
                return Err(protocol_error(
                    "events must be ordered by non-decreasing time_ns",
                ));
            }
        }
        last_time = Some(event.time_ns());
    }
    Ok(())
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
