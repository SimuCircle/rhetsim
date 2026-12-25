//! External simulator adapter wire protocol and process transport.
//!
//! This crate owns the bounded `RHEX` frame format, strict JSON message
//! schema, Unix/stdio/in-process transports and the arm handshake client used
//! by the `external_domain` boundary runtime. It depends on foundation only.

pub mod client;
pub mod conformance;
pub mod frame;
pub mod message;
pub mod transport;

pub use client::ExternalClient;
pub use conformance::{run_conformance, ConformanceCheck, ConformanceReport};
pub use frame::{
    decode_frame, decode_header, encode_frame, Frame, FrameHeader, FrameType, HEADER_LEN, MAGIC,
    MAX_FRAME_PAYLOAD, PROTOCOL_VERSION,
};
pub use message::{
    decode_hex, encode_hex, encode_json, encode_json_bounded, event_result_wire_len,
    parse_hello_response, parse_mem_atomic_response, parse_mem_read_response, parse_request,
    parse_status_response, Event, EventResult, ExternalAtomicRequest, ExternalHelloRequest,
    ExternalHelloResponse, ExternalIrqDesc, ExternalMemAtomicResponse, ExternalMemReadRequest,
    ExternalMemReadResponse, ExternalMemWriteAbortRequest, ExternalMemWriteBeginRequest,
    ExternalMemWriteChunkRequest, ExternalMemWriteCommitRequest, ExternalMemWriteRequest,
    ExternalQuiesceRequest, ExternalResetRequest, ExternalShutdownRequest, ExternalSyncRequest,
    IrqKind, Request, ResponseStatus, StatusResponse, WindowDesc, WindowSide,
    EXTERNAL_MAX_MEM_BYTES, MAX_ADAPTER_NAME_BYTES, MAX_CAPABILITY_BYTES, MAX_DETAIL_BYTES,
    MAX_EVENTS_PER_RESPONSE, MAX_EVENT_RESULTS, MAX_EVENT_RESULTS_BYTES, MAX_EXTERNAL_WRITE_BYTES,
    MAX_HELLO_CAPABILITIES, MAX_HELLO_IRQS, MAX_HELLO_WINDOWS, MAX_IRQ_ID_BYTES,
};
pub use transport::{
    connect_transport, parse_endpoint, Endpoint, ExternalConnectConfig, TestDoubleConfig,
    TestDoubleEvent, TestDoubleLocalMemOp, TestDoubleObservation, TestDoubleStatusError,
    TestDoubleTransport, Transport,
};
