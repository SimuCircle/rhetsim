//! External transport endpoint and in-process test-double seam tests.

use rhetsim_external::{
    decode_frame, encode_frame, encode_json, parse_endpoint, parse_hello_response, Endpoint,
    ExternalHelloRequest, FrameType, ResponseStatus, TestDoubleTransport, Transport,
};
use std::path::PathBuf;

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
    let parsed = parse_hello_response(&frame.payload).expect("parse");
    assert_eq!(parsed.status, ResponseStatus::ProtocolError);
}

#[test]
fn saturating_deadline_handles_absurd_timeouts_without_panic() {
    let now = std::time::Instant::now();
    let deadline = rhetsim_external::transport::saturating_deadline(std::time::Duration::MAX);
    assert!(deadline >= now);
    let later =
        rhetsim_external::transport::saturating_deadline(std::time::Duration::from_millis(50));
    assert!(later >= now);
}
