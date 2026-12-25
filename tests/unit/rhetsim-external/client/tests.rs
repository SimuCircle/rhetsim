//! External adapter client protocol seam tests.

use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_external::{
    decode_frame, encode_frame, encode_json, parse_request, Event, ExternalClient,
    ExternalHelloRequest, ExternalHelloResponse, FrameType, ResponseStatus, TestDoubleTransport,
    Transport,
};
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
                        events: vec![Event::Irq {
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
                    let event = |id: u64, seq: u32| Event::Irq {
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
