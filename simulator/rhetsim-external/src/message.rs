//! Strict JSON payload schema for the external-adapter wire protocol.
//!
//! Every request carries `op`, `time_ns` and optional `event_results`.
//! Unknown fields, wrong types and out-of-range values are rejected.

use rhetsim_core::error::{RhetError, RhetResult};
use serde::de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::fmt;

/// Maximum bytes in one memory read/write frame.
pub const EXTERNAL_MAX_MEM_BYTES: usize = 256 * 1024;
/// Maximum logical write size across chunked writes.
pub const MAX_EXTERNAL_WRITE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum events carried in one response.
pub const MAX_EVENTS_PER_RESPONSE: usize = 1024;
/// Maximum event results carried in one request.
pub const MAX_EVENT_RESULTS: usize = 1024;
/// Maximum serialized size of all `event_results` in one request. Kept well
/// below `MAX_FRAME_PAYLOAD` so a request still fits alongside its envelope.
pub const MAX_EVENT_RESULTS_BYTES: usize = 384 * 1024;
/// Maximum bytes in one diagnostic `detail` string.
pub const MAX_DETAIL_BYTES: usize = 4 * 1024;
/// Maximum bytes in adapter/identifier strings.
pub const MAX_ADAPTER_NAME_BYTES: usize = 256;
/// Maximum bytes in an external `irq_id` string.
pub const MAX_IRQ_ID_BYTES: usize = 256;
/// Maximum entries in `hello.capabilities`.
pub const MAX_HELLO_CAPABILITIES: usize = 64;
/// Maximum bytes in one `hello.capabilities` entry.
pub const MAX_CAPABILITY_BYTES: usize = 256;
/// Maximum declared windows in one `hello` request.
pub const MAX_HELLO_WINDOWS: usize = 256;
/// Maximum declared IRQs in one `hello` request.
pub const MAX_HELLO_IRQS: usize = 256;

/// Response status codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseStatus {
    /// Operation completed.
    Ok,
    /// Window/offset is not mapped in the adapter.
    Unmapped,
    /// Access was denied by adapter-side permissions.
    PermissionDenied,
    /// Target domain is powered off or suspended.
    TargetOff,
    /// Adapter or target state rejects the operation.
    InvalidState,
    /// Operation or atomic variant is unsupported.
    NotSupported,
    /// Frame or schema violation.
    ProtocolError,
    /// Adapter internal failure.
    InternalError,
}

impl ResponseStatus {
    /// Stable status name used in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Unmapped => "unmapped",
            Self::PermissionDenied => "permission_denied",
            Self::TargetOff => "target_off",
            Self::InvalidState => "invalid_state",
            Self::NotSupported => "not_supported",
            Self::ProtocolError => "protocol_error",
            Self::InternalError => "internal_error",
        }
    }
}

/// Side of a window declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowSide {
    /// Side A (local RhetSim domain).
    A,
    /// Side B (external placeholder domain).
    B,
}

impl WindowSide {
    /// Stable side name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }
}

/// One negotiated address window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowDesc {
    /// Window id (index in manifest declaration order).
    pub id: u32,
    /// Side that exposes the window.
    pub side: WindowSide,
    /// Window base on the exposing side.
    pub base: u64,
    /// Window size in bytes.
    pub size: u64,
    /// Target base on the peer side.
    pub target_base: u64,
}

/// IRQ line kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IrqKind {
    /// Level-triggered line (raise/lower).
    Level,
    /// Edge-triggered line (pulse).
    Edge,
}

impl IrqKind {
    /// Stable kind name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Level => "level",
            Self::Edge => "edge",
        }
    }
}

/// One declared external-to-local IRQ route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalIrqDesc {
    /// Wire-visible IRQ id.
    pub id: String,
    /// Local IRQ line number.
    pub line: u32,
    /// Line kind.
    pub kind: IrqKind,
}

/// Result of an inbound event applied by RhetSim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventResult {
    /// Event id being acknowledged.
    pub event_id: u64,
    /// Application status.
    pub status: ResponseStatus,
    /// Optional diagnostic detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Read data (local_mem read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// Old value (local_mem atomic).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<u64>,
}

/// Inbound event emitted by an adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    /// External-originated access through a side-B window.
    LocalMem {
        /// Event id.
        id: u64,
        /// Virtual time of the event.
        time_ns: u64,
        /// Per-response sequence number.
        seq: u32,
        /// Window id.
        window: u32,
        /// Offset inside the window.
        offset: u64,
        /// `read`, `write` or `atomic`.
        op: String,
        /// Access byte count.
        len: u32,
        /// Hex-encoded write data.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<String>,
        /// Atomic access size.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access_size: Option<u32>,
        /// Atomic operation name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        atomic_op: Option<String>,
        /// Atomic source operand.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        src: Option<u64>,
        /// Atomic CAS expected value.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected: Option<u64>,
        /// Atomic CAS replacement value.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_value: Option<u64>,
    },
    /// External IRQ line change.
    Irq {
        /// Event id.
        id: u64,
        /// Virtual time of the event.
        time_ns: u64,
        /// Per-response sequence number.
        seq: u32,
        /// Declared IRQ id.
        irq_id: String,
        /// `raise`, `lower` or `pulse`.
        action: String,
    },
}

impl Event {
    /// Event id.
    pub fn id(&self) -> u64 {
        match self {
            Self::LocalMem { id, .. } | Self::Irq { id, .. } => *id,
        }
    }

    /// Event virtual time.
    pub fn time_ns(&self) -> u64 {
        match self {
            Self::LocalMem { time_ns, .. } | Self::Irq { time_ns, .. } => *time_ns,
        }
    }

    /// Per-response sequence number.
    pub fn seq(&self) -> u32 {
        match self {
            Self::LocalMem { seq, .. } | Self::Irq { seq, .. } => *seq,
        }
    }
}

/// `hello` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalHelloRequest {
    /// Operation name (`hello`).
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Requested protocol version.
    pub protocol_version: u32,
    /// Boundary id.
    pub boundary_id: String,
    /// Adapter kind.
    pub adapter: String,
    /// Effective capability names.
    pub capabilities: Vec<String>,
    /// Declared address windows.
    #[serde(default)]
    pub windows: Vec<WindowDesc>,
    /// Declared external-to-local IRQs.
    #[serde(default)]
    pub irqs: Vec<ExternalIrqDesc>,
    /// Handshake epoch.
    pub epoch: u32,
    /// Results of previously applied inbound events.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `mem_read` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMemReadRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Window id.
    pub window: u32,
    /// Offset inside the window.
    pub offset: u64,
    /// Byte count.
    pub len: u32,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `mem_write` request (single-frame atomic write).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMemWriteRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Window id.
    pub window: u32,
    /// Offset inside the window.
    pub offset: u64,
    /// Byte count.
    pub len: u32,
    /// Lowercase hex-encoded data.
    pub data: String,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `mem_write_begin` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMemWriteBeginRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Window id.
    pub window: u32,
    /// Offset inside the window.
    pub offset: u64,
    /// Total byte count.
    pub len: u64,
    /// Write transaction id.
    pub write_id: u64,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `mem_write_chunk` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMemWriteChunkRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Write transaction id.
    pub write_id: u64,
    /// Offset inside the write transaction.
    pub chunk_offset: u64,
    /// Lowercase hex-encoded chunk data.
    pub data: String,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `mem_write_commit` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMemWriteCommitRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Write transaction id.
    pub write_id: u64,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `mem_write_abort` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMemWriteAbortRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Write transaction id.
    pub write_id: u64,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `mem_atomic` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalAtomicRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Window id.
    pub window: u32,
    /// Offset inside the window.
    pub offset: u64,
    /// Access size (1/2/4/8).
    pub access_size: u32,
    /// Atomic operation name.
    pub atomic_op: String,
    /// Source operand for non-CAS operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src: Option<u64>,
    /// Expected value for CAS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<u64>,
    /// Replacement value for CAS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_value: Option<u64>,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `sync` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalSyncRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `quiesce` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalQuiesceRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `reset` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalResetRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// New handshake epoch.
    pub epoch: u32,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// `shutdown` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalShutdownRequest {
    /// Operation name.
    pub op: String,
    /// Boundary virtual time.
    pub time_ns: u64,
    /// Event results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_results: Vec<EventResult>,
}

/// Parsed request message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Handshake.
    Hello(ExternalHelloRequest),
    /// Window read.
    MemRead(ExternalMemReadRequest),
    /// Single-frame write.
    MemWrite(ExternalMemWriteRequest),
    /// Chunked write begin.
    MemWriteBegin(ExternalMemWriteBeginRequest),
    /// Chunked write chunk.
    MemWriteChunk(ExternalMemWriteChunkRequest),
    /// Chunked write commit.
    MemWriteCommit(ExternalMemWriteCommitRequest),
    /// Chunked write abort.
    MemWriteAbort(ExternalMemWriteAbortRequest),
    /// Atomic operation.
    MemAtomic(ExternalAtomicRequest),
    /// Time synchronization.
    Sync(ExternalSyncRequest),
    /// Quiesce.
    Quiesce(ExternalQuiesceRequest),
    /// Reset.
    Reset(ExternalResetRequest),
    /// Shutdown.
    Shutdown(ExternalShutdownRequest),
}

impl Request {
    /// Operation name.
    pub fn op(&self) -> &'static str {
        match self {
            Self::Hello(_) => "hello",
            Self::MemRead(_) => "mem_read",
            Self::MemWrite(_) => "mem_write",
            Self::MemWriteBegin(_) => "mem_write_begin",
            Self::MemWriteChunk(_) => "mem_write_chunk",
            Self::MemWriteCommit(_) => "mem_write_commit",
            Self::MemWriteAbort(_) => "mem_write_abort",
            Self::MemAtomic(_) => "mem_atomic",
            Self::Sync(_) => "sync",
            Self::Quiesce(_) => "quiesce",
            Self::Reset(_) => "reset",
            Self::Shutdown(_) => "shutdown",
        }
    }

    /// Request virtual time.
    pub fn time_ns(&self) -> u64 {
        match self {
            Self::Hello(r) => r.time_ns,
            Self::MemRead(r) => r.time_ns,
            Self::MemWrite(r) => r.time_ns,
            Self::MemWriteBegin(r) => r.time_ns,
            Self::MemWriteChunk(r) => r.time_ns,
            Self::MemWriteCommit(r) => r.time_ns,
            Self::MemWriteAbort(r) => r.time_ns,
            Self::MemAtomic(r) => r.time_ns,
            Self::Sync(r) => r.time_ns,
            Self::Quiesce(r) => r.time_ns,
            Self::Reset(r) => r.time_ns,
            Self::Shutdown(r) => r.time_ns,
        }
    }

    /// Results of previously applied inbound events carried by this request.
    pub fn event_results(&self) -> &[EventResult] {
        match self {
            Self::Hello(r) => &r.event_results,
            Self::MemRead(r) => &r.event_results,
            Self::MemWrite(r) => &r.event_results,
            Self::MemWriteBegin(r) => &r.event_results,
            Self::MemWriteChunk(r) => &r.event_results,
            Self::MemWriteCommit(r) => &r.event_results,
            Self::MemWriteAbort(r) => &r.event_results,
            Self::MemAtomic(r) => &r.event_results,
            Self::Sync(r) => &r.event_results,
            Self::Quiesce(r) => &r.event_results,
            Self::Reset(r) => &r.event_results,
            Self::Shutdown(r) => &r.event_results,
        }
    }
}

/// `hello` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalHelloResponse {
    /// Response status.
    pub status: ResponseStatus,
    /// Optional diagnostic detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Negotiated protocol version (required on `ok`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    /// Adapter implementation name (required on `ok`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_name: Option<String>,
    /// Adapter implementation version (required on `ok`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_version: Option<String>,
    /// Events emitted up to the request time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Event>,
    /// Earliest pending adapter event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_event_ns: Option<u64>,
}

/// Generic status response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusResponse {
    /// Response status.
    pub status: ResponseStatus,
    /// Optional diagnostic detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Events emitted up to the request time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Event>,
    /// Earliest pending adapter event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_event_ns: Option<u64>,
}

/// `mem_read` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMemReadResponse {
    /// Response status.
    pub status: ResponseStatus,
    /// Optional diagnostic detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Lowercase hex-encoded read data (required on `ok`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// Events emitted up to the request time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Event>,
    /// Earliest pending adapter event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_event_ns: Option<u64>,
}

/// `mem_atomic` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalMemReadAtomicResponse {
    /// Response status.
    pub status: ResponseStatus,
    /// Optional diagnostic detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Old value (required on `ok`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<u64>,
    /// Events emitted up to the request time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Event>,
    /// Earliest pending adapter event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_event_ns: Option<u64>,
}

/// Alias matching the exported atomic response name.
pub type ExternalMemAtomicResponse = ExternalMemReadAtomicResponse;

/// Encode a serializable value as compact JSON bytes.
pub fn encode_json<T: Serialize>(value: &T) -> RhetResult<Vec<u8>> {
    serde_json::to_vec(value)
        .map_err(|error| protocol_error(format!("JSON encode failed: {error}")))
}

struct SizeCounter(usize);

impl std::io::Write for SizeCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn serialized_json_len<T: Serialize>(value: &T) -> RhetResult<usize> {
    let mut counter = SizeCounter(0);
    serde_json::to_writer(&mut counter, value)
        .map_err(|error| protocol_error(format!("JSON size check failed: {error}")))?;
    Ok(counter.0)
}

/// Serialized wire size of one `event_results` entry, including its comma
/// separator inside the JSON array.
pub fn event_result_wire_len(result: &EventResult) -> RhetResult<usize> {
    serialized_json_len(result).map(|len| len.saturating_add(1))
}

/// Encode compact JSON after checking its size without allocating the output.
pub fn encode_json_bounded<T: Serialize>(value: &T, max_bytes: usize) -> RhetResult<Vec<u8>> {
    let length = serialized_json_len(value)?;
    if length > max_bytes {
        return Err(protocol_error(format!(
            "JSON payload {length} bytes exceeds limit {max_bytes}"
        )));
    }
    encode_json(value)
}

/// Strict JSON value parser that rejects duplicate object keys at every depth.
struct StrictValue(Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictValueVisitor)
    }
}

struct StrictValueVisitor;

impl<'de> Visitor<'de> for StrictValueVisitor {
    type Value = StrictValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Number(Number::from(value))))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Number(Number::from(value))))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Number::from_f64(value)
            .map(|number| StrictValue(Value::Number(number)))
            .ok_or_else(|| E::custom("invalid JSON number"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::String(value.to_string())))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::String(value)))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Null))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Null))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(StrictValue(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(StrictValue(Value::Array(values)))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate key '{key}'")));
            }
            let StrictValue(value) = map.next_value()?;
            object.insert(key, value);
        }
        Ok(StrictValue(Value::Object(object)))
    }
}

fn parse_struct<T: DeserializeOwned>(value: Value, what: &str) -> RhetResult<T> {
    serde_json::from_value(value)
        .map_err(|error| protocol_error(format!("{what}: invalid schema: {error}")))
}

fn parse_value(payload: &[u8], what: &str) -> RhetResult<Value> {
    let StrictValue(value) = serde_json::from_slice::<StrictValue>(payload)
        .map_err(|error| protocol_error(format!("{what}: invalid JSON: {error}")))?;
    if !value.is_object() {
        return Err(protocol_error(format!(
            "{what}: payload must be a JSON object"
        )));
    }
    Ok(value)
}

/// Parse and validate one request payload.
pub fn parse_request(payload: &[u8]) -> RhetResult<Request> {
    let value = parse_value(payload, "request")?;
    let op = value
        .as_object()
        .and_then(|object| object.get("op"))
        .and_then(Value::as_str)
        .ok_or_else(|| protocol_error("request: missing string field 'op'"))?
        .to_string();
    let request = match op.as_str() {
        "hello" => Request::Hello(parse_struct(value, "hello")?),
        "mem_read" => Request::MemRead(parse_struct(value, "mem_read")?),
        "mem_write" => Request::MemWrite(parse_struct(value, "mem_write")?),
        "mem_write_begin" => Request::MemWriteBegin(parse_struct(value, "mem_write_begin")?),
        "mem_write_chunk" => Request::MemWriteChunk(parse_struct(value, "mem_write_chunk")?),
        "mem_write_commit" => Request::MemWriteCommit(parse_struct(value, "mem_write_commit")?),
        "mem_write_abort" => Request::MemWriteAbort(parse_struct(value, "mem_write_abort")?),
        "mem_atomic" => Request::MemAtomic(parse_struct(value, "mem_atomic")?),
        "sync" => Request::Sync(parse_struct(value, "sync")?),
        "quiesce" => Request::Quiesce(parse_struct(value, "quiesce")?),
        "reset" => Request::Reset(parse_struct(value, "reset")?),
        "shutdown" => Request::Shutdown(parse_struct(value, "shutdown")?),
        other => return Err(protocol_error(format!("unknown request op '{other}'"))),
    };
    validate_request(&request)?;
    Ok(request)
}

fn validate_request(request: &Request) -> RhetResult<()> {
    let event_results = match request {
        Request::Hello(r) => &r.event_results,
        Request::MemRead(r) => &r.event_results,
        Request::MemWrite(r) => &r.event_results,
        Request::MemWriteBegin(r) => &r.event_results,
        Request::MemWriteChunk(r) => &r.event_results,
        Request::MemWriteCommit(r) => &r.event_results,
        Request::MemWriteAbort(r) => &r.event_results,
        Request::MemAtomic(r) => &r.event_results,
        Request::Sync(r) => &r.event_results,
        Request::Quiesce(r) => &r.event_results,
        Request::Reset(r) => &r.event_results,
        Request::Shutdown(r) => &r.event_results,
    };
    if event_results.len() > MAX_EVENT_RESULTS {
        return Err(protocol_error(format!(
            "event_results count {} exceeds limit {MAX_EVENT_RESULTS}",
            event_results.len()
        )));
    }
    validate_event_results_size(event_results)?;
    validate_event_results(event_results)?;
    match request {
        Request::Hello(r) => {
            if r.boundary_id.is_empty() {
                return Err(protocol_error("hello: boundary_id must not be empty"));
            }
            if r.adapter.trim().is_empty() {
                return Err(protocol_error("hello: adapter must not be empty"));
            }
            validate_text_len(&r.boundary_id, MAX_ADAPTER_NAME_BYTES, "hello.boundary_id")?;
            validate_text_len(&r.adapter, MAX_ADAPTER_NAME_BYTES, "hello.adapter")?;
            validate_len(
                r.capabilities.len(),
                MAX_HELLO_CAPABILITIES,
                "hello.capabilities",
            )?;
            for (index, capability) in r.capabilities.iter().enumerate() {
                validate_text_len(
                    capability,
                    MAX_CAPABILITY_BYTES,
                    &format!("hello.capabilities[{index}]"),
                )?;
            }
            validate_len(r.windows.len(), MAX_HELLO_WINDOWS, "hello.windows")?;
            validate_len(r.irqs.len(), MAX_HELLO_IRQS, "hello.irqs")?;
            for (index, irq) in r.irqs.iter().enumerate() {
                if irq.id.trim().is_empty() {
                    return Err(protocol_error(format!(
                        "hello.irqs[{index}].id must not be empty"
                    )));
                }
                validate_text_len(
                    &irq.id,
                    MAX_IRQ_ID_BYTES,
                    &format!("hello.irqs[{index}].id"),
                )?;
            }
        }
        Request::MemRead(r) => {
            if r.len as usize > EXTERNAL_MAX_MEM_BYTES {
                return Err(protocol_error(format!(
                    "mem_read: len {} exceeds limit {EXTERNAL_MAX_MEM_BYTES}",
                    r.len
                )));
            }
            if r.offset.checked_add(u64::from(r.len)).is_none() {
                return Err(protocol_error("mem_read: offset + len overflows u64"));
            }
        }
        Request::MemWrite(r) => {
            if r.len as usize > EXTERNAL_MAX_MEM_BYTES {
                return Err(protocol_error(format!(
                    "mem_write: len {} exceeds limit {EXTERNAL_MAX_MEM_BYTES}",
                    r.len
                )));
            }
            if r.offset.checked_add(u64::from(r.len)).is_none() {
                return Err(protocol_error("mem_write: offset + len overflows u64"));
            }
            validate_hex_field(&r.data, "mem_write.data", Some(r.len as usize))?;
        }
        Request::MemWriteBegin(r) => {
            if r.len > MAX_EXTERNAL_WRITE_BYTES as u64 {
                return Err(protocol_error(format!(
                    "mem_write_begin: len {} exceeds limit {MAX_EXTERNAL_WRITE_BYTES}",
                    r.len
                )));
            }
            if r.offset.checked_add(r.len).is_none() {
                return Err(protocol_error(
                    "mem_write_begin: offset + len overflows u64",
                ));
            }
        }
        Request::MemWriteChunk(r) => {
            let data = decode_hex(&r.data)?;
            if data.len() > EXTERNAL_MAX_MEM_BYTES {
                return Err(protocol_error(format!(
                    "mem_write_chunk: data length {} exceeds limit {EXTERNAL_MAX_MEM_BYTES}",
                    data.len()
                )));
            }
            if r.chunk_offset.checked_add(data.len() as u64).is_none() {
                return Err(protocol_error(
                    "mem_write_chunk: chunk_offset + len overflows u64",
                ));
            }
        }
        Request::MemAtomic(r) => {
            if !matches!(r.access_size, 1 | 2 | 4 | 8) {
                return Err(protocol_error(format!(
                    "mem_atomic: access_size {} must be 1, 2, 4 or 8",
                    r.access_size
                )));
            }
            const ATOMIC_OPS: [&str; 10] = [
                "swap", "add", "xor", "and", "or", "min", "max", "minu", "maxu", "cas",
            ];
            if !ATOMIC_OPS.contains(&r.atomic_op.as_str()) {
                return Err(protocol_error(format!(
                    "mem_atomic: unsupported op '{}'",
                    r.atomic_op
                )));
            }
            if r.atomic_op == "cas" {
                if r.expected.is_none() || r.new_value.is_none() {
                    return Err(protocol_error(
                        "mem_atomic: cas requires expected and new_value",
                    ));
                }
                if r.src.is_some() {
                    return Err(protocol_error("mem_atomic: cas must not set src"));
                }
            } else {
                if r.src.is_none() {
                    return Err(protocol_error(format!(
                        "mem_atomic: {} requires src",
                        r.atomic_op
                    )));
                }
                if r.expected.is_some() || r.new_value.is_some() {
                    return Err(protocol_error(format!(
                        "mem_atomic: {} must not set expected/new_value",
                        r.atomic_op
                    )));
                }
            }
            if r.offset.checked_add(u64::from(r.access_size)).is_none() {
                return Err(protocol_error("mem_atomic: offset + size overflows u64"));
            }
        }
        Request::MemWriteCommit(_)
        | Request::MemWriteAbort(_)
        | Request::Sync(_)
        | Request::Quiesce(_)
        | Request::Reset(_)
        | Request::Shutdown(_) => {}
    }
    Ok(())
}

/// Parse and validate a `hello` response payload.
pub fn parse_hello_response(payload: &[u8]) -> RhetResult<ExternalHelloResponse> {
    let response: ExternalHelloResponse =
        parse_struct(parse_value(payload, "hello response")?, "hello response")?;
    validate_detail(&response.detail, "hello response.detail")?;
    if let Some(name) = &response.adapter_name {
        validate_text_len(name, MAX_ADAPTER_NAME_BYTES, "hello response.adapter_name")?;
    }
    if let Some(version) = &response.adapter_version {
        validate_text_len(
            version,
            MAX_ADAPTER_NAME_BYTES,
            "hello response.adapter_version",
        )?;
    }
    validate_event_list(&response.events)?;
    Ok(response)
}

/// Parse and validate a generic status response payload.
pub fn parse_status_response(payload: &[u8]) -> RhetResult<StatusResponse> {
    let response: StatusResponse = parse_struct(parse_value(payload, "response")?, "response")?;
    validate_detail(&response.detail, "response.detail")?;
    validate_event_list(&response.events)?;
    Ok(response)
}

/// Parse and validate a `mem_read` response payload.
pub fn parse_mem_read_response(payload: &[u8]) -> RhetResult<ExternalMemReadResponse> {
    let response: ExternalMemReadResponse = parse_struct(
        parse_value(payload, "mem_read response")?,
        "mem_read response",
    )?;
    validate_detail(&response.detail, "mem_read response.detail")?;
    validate_event_list(&response.events)?;
    if response.status == ResponseStatus::Ok {
        let data = response
            .data
            .as_deref()
            .ok_or_else(|| protocol_error("mem_read response: ok requires data"))?;
        let decoded = decode_hex(data)?;
        if decoded.len() > EXTERNAL_MAX_MEM_BYTES {
            return Err(protocol_error(format!(
                "mem_read response data length {} exceeds limit {EXTERNAL_MAX_MEM_BYTES}",
                decoded.len()
            )));
        }
    }
    Ok(response)
}

/// Parse and validate a `mem_atomic` response payload.
pub fn parse_mem_atomic_response(payload: &[u8]) -> RhetResult<ExternalMemAtomicResponse> {
    let response: ExternalMemAtomicResponse = parse_struct(
        parse_value(payload, "mem_atomic response")?,
        "mem_atomic response",
    )?;
    validate_detail(&response.detail, "mem_atomic response.detail")?;
    validate_event_list(&response.events)?;
    if response.status == ResponseStatus::Ok && response.old.is_none() {
        return Err(protocol_error("mem_atomic response: ok requires old"));
    }
    Ok(response)
}

fn validate_len(len: usize, limit: usize, what: &str) -> RhetResult<()> {
    if len > limit {
        return Err(protocol_error(format!(
            "{what}: count {len} exceeds limit {limit}"
        )));
    }
    Ok(())
}

fn validate_text_len(text: &str, limit: usize, what: &str) -> RhetResult<()> {
    if text.len() > limit {
        return Err(protocol_error(format!(
            "{what}: length {} bytes exceeds limit {limit}",
            text.len()
        )));
    }
    Ok(())
}

fn validate_detail(detail: &Option<String>, what: &str) -> RhetResult<()> {
    if let Some(text) = detail {
        validate_text_len(text, MAX_DETAIL_BYTES, what)?;
    }
    Ok(())
}

pub(crate) fn validate_event_results_size(event_results: &[EventResult]) -> RhetResult<()> {
    if event_results.len() > MAX_EVENT_RESULTS {
        return Err(protocol_error(format!(
            "event_results count {} exceeds limit {MAX_EVENT_RESULTS}",
            event_results.len()
        )));
    }
    let mut total = 0usize;
    for result in event_results {
        let len = event_result_wire_len(result)?;
        total = total.checked_add(len).ok_or_else(|| {
            protocol_error(format!(
                "event_results serialized size exceeds limit {MAX_EVENT_RESULTS_BYTES}"
            ))
        })?;
        if total > MAX_EVENT_RESULTS_BYTES {
            return Err(protocol_error(format!(
                "event_results serialized size {total} exceeds limit {MAX_EVENT_RESULTS_BYTES}"
            )));
        }
    }
    Ok(())
}

fn validate_event_results(event_results: &[EventResult]) -> RhetResult<()> {
    for result in event_results {
        validate_detail(&result.detail, "event_results.detail")?;
        if let Some(data) = &result.data {
            decode_hex(data)
                .map_err(|error| protocol_error(format!("event_results.data: {error}")))?;
        }
    }
    Ok(())
}

fn validate_event_list(events: &[Event]) -> RhetResult<()> {
    if events.len() > MAX_EVENTS_PER_RESPONSE {
        return Err(protocol_error(format!(
            "events count {} exceeds limit {MAX_EVENTS_PER_RESPONSE}",
            events.len()
        )));
    }
    let mut last_time = None;
    for event in events {
        validate_event(event)?;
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

fn validate_event(event: &Event) -> RhetResult<()> {
    match event {
        Event::Irq { irq_id, action, .. } => {
            if irq_id.trim().is_empty() {
                return Err(protocol_error("irq event: irq_id must not be empty"));
            }
            validate_text_len(irq_id, MAX_IRQ_ID_BYTES, "irq event.irq_id")?;
            if !matches!(action.as_str(), "raise" | "lower" | "pulse") {
                return Err(protocol_error(format!(
                    "irq event: unsupported action '{action}'"
                )));
            }
        }
        Event::LocalMem {
            op,
            len,
            data,
            access_size,
            atomic_op,
            src,
            expected,
            new_value,
            ..
        } => {
            if *len as usize > EXTERNAL_MAX_MEM_BYTES {
                return Err(protocol_error(format!(
                    "local_mem event: len {len} exceeds limit {EXTERNAL_MAX_MEM_BYTES}"
                )));
            }
            match op.as_str() {
                "read" => {
                    if data.is_some()
                        || access_size.is_some()
                        || atomic_op.is_some()
                        || src.is_some()
                        || expected.is_some()
                        || new_value.is_some()
                    {
                        return Err(protocol_error(
                            "local_mem event read must not carry write/atomic fields",
                        ));
                    }
                }
                "write" => {
                    let Some(data) = data else {
                        return Err(protocol_error("local_mem event write requires data"));
                    };
                    validate_hex_field(data, "local_mem.data", Some(*len as usize))?;
                    if access_size.is_some()
                        || atomic_op.is_some()
                        || src.is_some()
                        || expected.is_some()
                        || new_value.is_some()
                    {
                        return Err(protocol_error(
                            "local_mem event write must not carry atomic fields",
                        ));
                    }
                }
                "atomic" => {
                    if data.is_some() {
                        return Err(protocol_error("local_mem event atomic must not carry data"));
                    }
                    let Some(access_size) = access_size else {
                        return Err(protocol_error(
                            "local_mem event atomic requires access_size",
                        ));
                    };
                    if !matches!(*access_size, 1 | 2 | 4 | 8) {
                        return Err(protocol_error(format!(
                            "local_mem event atomic access_size {access_size} must be 1, 2, 4 or 8"
                        )));
                    }
                    let Some(atomic_op) = atomic_op.as_deref() else {
                        return Err(protocol_error("local_mem event atomic requires atomic_op"));
                    };
                    const ATOMIC_OPS: [&str; 10] = [
                        "swap", "add", "xor", "and", "or", "min", "max", "minu", "maxu", "cas",
                    ];
                    if !ATOMIC_OPS.contains(&atomic_op) {
                        return Err(protocol_error(format!(
                            "local_mem event atomic op '{atomic_op}' is unsupported"
                        )));
                    }
                    if atomic_op == "cas" {
                        if expected.is_none() || new_value.is_none() || src.is_some() {
                            return Err(protocol_error(
                                "local_mem event atomic cas requires expected/new_value and no src",
                            ));
                        }
                    } else if src.is_none() || expected.is_some() || new_value.is_some() {
                        return Err(protocol_error(format!(
                            "local_mem event atomic {atomic_op} requires src only"
                        )));
                    }
                }
                other => {
                    return Err(protocol_error(format!(
                        "local_mem event: unsupported op '{other}'"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn validate_hex_field(text: &str, field: &str, expected_len: Option<usize>) -> RhetResult<()> {
    let data = decode_hex(text).map_err(|error| protocol_error(format!("{field}: {error}")))?;
    if let Some(expected) = expected_len {
        if data.len() != expected {
            return Err(protocol_error(format!(
                "{field}: decoded length {} does not match len {expected}",
                data.len()
            )));
        }
    }
    Ok(())
}

/// Encode bytes as lowercase hexadecimal.
pub fn encode_hex(data: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(data.len() * 2);
    for byte in data {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Decode a lowercase hexadecimal string.
pub fn decode_hex(text: &str) -> RhetResult<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return Err(protocol_error("hex string has odd length"));
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_digit(pair[0])?;
        let lo = hex_digit(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_digit(byte: u8) -> RhetResult<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(protocol_error(format!(
            "invalid lowercase hex digit '{}'",
            byte as char
        ))),
    }
}

fn protocol_error(message: impl Into<String>) -> RhetError {
    RhetError::ProtocolError(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_request_round_trips_strictly() {
        let hello = ExternalHelloRequest {
            op: "hello".into(),
            time_ns: 0,
            protocol_version: 1,
            boundary_id: "ext0".into(),
            adapter: "test_double".into(),
            capabilities: vec!["sync".into()],
            windows: vec![WindowDesc {
                id: 0,
                side: WindowSide::A,
                base: 0x1000,
                size: 0x1000,
                target_base: 0,
            }],
            irqs: vec![ExternalIrqDesc {
                id: "irq0".into(),
                line: 5,
                kind: IrqKind::Level,
            }],
            epoch: 0,
            event_results: Vec::new(),
        };
        let payload = encode_json(&hello).expect("encode");
        let parsed = parse_request(&payload).expect("parse");
        assert_eq!(parsed, Request::Hello(hello));
    }

    #[test]
    fn rejects_unknown_fields_bad_types_and_limits() {
        let missing_op = br#"{"time_ns":0}"#;
        assert!(parse_request(missing_op).is_err());

        let unknown_field = br#"{"op":"quiesce","time_ns":0,"extra":1}"#;
        assert!(parse_request(unknown_field).is_err());

        let unknown_op = br#"{"op":"bogus","time_ns":0}"#;
        assert!(parse_request(unknown_op).is_err());

        let non_object = br#"[1,2,3]"#;
        assert!(parse_request(non_object).is_err());

        let float_time = br#"{"op":"quiesce","time_ns":1.5}"#;
        assert!(parse_request(float_time).is_err());

        let too_many_results = {
            let results: Vec<String> = (0..=MAX_EVENT_RESULTS)
                .map(|id| format!(r#"{{"event_id":{id},"status":"ok"}}"#))
                .collect();
            format!(
                r#"{{"op":"quiesce","time_ns":0,"event_results":[{}]}}"#,
                results.join(",")
            )
        };
        assert!(parse_request(too_many_results.as_bytes()).is_err());

        let oversized_read = format!(
            r#"{{"op":"mem_read","time_ns":0,"window":0,"offset":0,"len":{}}}"#,
            EXTERNAL_MAX_MEM_BYTES + 1
        );
        assert!(parse_request(oversized_read.as_bytes()).is_err());

        let bad_hex =
            br#"{"op":"mem_write","time_ns":0,"window":0,"offset":0,"len":1,"data":"zz"}"#;
        assert!(parse_request(bad_hex).is_err());

        let uppercase_hex =
            br#"{"op":"mem_write","time_ns":0,"window":0,"offset":0,"len":1,"data":"AA"}"#;
        assert!(parse_request(uppercase_hex).is_err());

        let length_mismatch =
            br#"{"op":"mem_write","time_ns":0,"window":0,"offset":0,"len":2,"data":"aa"}"#;
        assert!(parse_request(length_mismatch).is_err());

        let bad_atomic =
            br#"{"op":"mem_atomic","time_ns":0,"window":0,"offset":0,"access_size":3,"atomic_op":"add","src":1}"#;
        assert!(parse_request(bad_atomic).is_err());
        let missing_cas = br#"{"op":"mem_atomic","time_ns":0,"window":0,"offset":0,"access_size":8,"atomic_op":"cas","src":1}"#;
        assert!(parse_request(missing_cas).is_err());
    }

    #[test]
    fn rejects_bad_responses_and_event_ordering() {
        let unknown = br#"{"status":"ok","adapter_name":"x","adapter_version":"1","bogus":1}"#;
        assert!(parse_hello_response(unknown).is_err());

        let bad_status = br#"{"status":"weird"}"#;
        assert!(parse_status_response(bad_status).is_err());

        let missing_data = br#"{"status":"ok"}"#;
        assert!(parse_mem_read_response(missing_data).is_err());

        let missing_old = br#"{"status":"ok"}"#;
        assert!(parse_mem_atomic_response(missing_old).is_err());

        let unordered = br#"{"status":"ok","events":[{"kind":"irq","id":1,"time_ns":5,"seq":0,"irq_id":"a","action":"pulse"},{"kind":"irq","id":2,"time_ns":4,"seq":1,"irq_id":"a","action":"pulse"}]}"#;
        assert!(parse_status_response(unordered).is_err());

        let too_many_events = {
            let events: Vec<String> = (0..=MAX_EVENTS_PER_RESPONSE)
                .map(|seq| {
                    format!(
                        r#"{{"kind":"irq","id":{seq},"time_ns":0,"seq":{seq},"irq_id":"a","action":"pulse"}}"#
                    )
                })
                .collect();
            format!(r#"{{"status":"ok","events":[{}]}}"#, events.join(","))
        };
        assert!(parse_status_response(too_many_events.as_bytes()).is_err());
    }

    #[test]
    fn hex_helpers_are_lowercase_and_strict() {
        assert_eq!(encode_hex(&[0, 0xab, 0xff]), "00abff");
        assert_eq!(decode_hex("00abff").expect("decode"), vec![0, 0xab, 0xff]);
        assert!(decode_hex("0").is_err());
        assert!(decode_hex("0A").is_err());
        assert!(decode_hex("gg").is_err());
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    fn read_result(data_hex_bytes: usize) -> EventResult {
        EventResult {
            event_id: 1,
            status: ResponseStatus::Ok,
            detail: None,
            data: Some("00".repeat(data_hex_bytes)),
            old: None,
        }
    }

    #[test]
    fn event_results_wire_budget_is_enforced() {
        // A single 256 KiB read result (512 KiB hex) exceeds the queue budget.
        let oversized = ExternalSyncRequest {
            op: "sync".into(),
            time_ns: 0,
            event_results: vec![read_result(EXTERNAL_MAX_MEM_BYTES)],
        };
        let payload = encode_json(&oversized).expect("encode oversized");
        let error = parse_request(&payload).expect_err("oversized result must fail");
        assert!(
            error.to_string().contains("event_results serialized size"),
            "{error}"
        );

        // One mid-sized result fits; two of them exceed the cumulative budget.
        let one = ExternalSyncRequest {
            op: "sync".into(),
            time_ns: 0,
            event_results: vec![read_result(140 * 1024)],
        };
        let payload = encode_json(&one).expect("encode one");
        assert!(parse_request(&payload).is_ok());

        let two = ExternalSyncRequest {
            op: "sync".into(),
            time_ns: 0,
            event_results: vec![read_result(140 * 1024), read_result(140 * 1024)],
        };
        let payload = encode_json(&two).expect("encode two");
        let error = parse_request(&payload).expect_err("cumulative budget must fail");
        assert!(
            error.to_string().contains("event_results serialized size"),
            "{error}"
        );
    }

    #[test]
    fn encode_json_bounded_rejects_before_allocation() {
        let limit = 1024 * 1024;
        let small = "x".repeat(64);
        assert!(encode_json_bounded(&small, limit).is_ok());
        let large = "x".repeat(limit + 1);
        let error = encode_json_bounded(&large, limit).expect_err("oversized payload");
        assert!(error.to_string().contains("exceeds limit"), "{error}");
    }
}

#[cfg(test)]
mod strict_tests {
    use super::*;

    fn hello_request() -> ExternalHelloRequest {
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
    fn duplicate_json_keys_are_rejected_at_every_depth() {
        let request = br#"{"op":"sync","op":"quiesce","time_ns":0}"#;
        let error = parse_request(request).expect_err("duplicate request key");
        assert!(error.to_string().contains("duplicate key"), "{error}");

        let response = br#"{"status":"ok","status":"internal_error"}"#;
        let error = parse_status_response(response).expect_err("duplicate response key");
        assert!(error.to_string().contains("duplicate key"), "{error}");

        let nested = br#"{"op":"hello","time_ns":0,"protocol_version":1,"boundary_id":"ext0","adapter":"test_double","capabilities":[],"windows":[{"id":0,"id":1,"side":"a","base":0,"size":0,"target_base":0}],"irqs":[],"epoch":0}"#;
        let error = parse_request(nested).expect_err("duplicate nested key");
        assert!(error.to_string().contains("duplicate key"), "{error}");

        let nested_response = br#"{"status":"ok","events":[{"kind":"irq","id":1,"time_ns":0,"seq":0,"irq_id":"irq0","action":"pulse","action":"raise"}]}"#;
        let error = parse_status_response(nested_response).expect_err("duplicate event key");
        assert!(error.to_string().contains("duplicate key"), "{error}");
    }

    #[test]
    fn protocol_string_and_array_limits_are_enforced() {
        let long_detail = "d".repeat(MAX_DETAIL_BYTES + 1);
        let request = ExternalSyncRequest {
            op: "sync".into(),
            time_ns: 0,
            event_results: vec![EventResult {
                event_id: 1,
                status: ResponseStatus::Ok,
                detail: Some(long_detail.clone()),
                data: None,
                old: None,
            }],
        };
        let error = parse_request(&encode_json(&request).expect("encode"))
            .expect_err("oversized event detail");
        assert!(
            error.to_string().contains("event_results.detail"),
            "{error}"
        );

        let response = serde_json::json!({"status": "protocol_error", "detail": long_detail});
        let error = parse_status_response(&encode_json(&response).expect("encode"))
            .expect_err("oversized response detail");
        assert!(error.to_string().contains("response.detail"), "{error}");

        let hello_response = serde_json::json!({
            "status": "ok",
            "protocol_version": 1,
            "adapter_name": "a".repeat(MAX_ADAPTER_NAME_BYTES + 1),
            "adapter_version": "1.0",
        });
        let error = parse_hello_response(&encode_json(&hello_response).expect("encode"))
            .expect_err("oversized adapter_name");
        assert!(
            error.to_string().contains("hello response.adapter_name"),
            "{error}"
        );

        let irq_event = serde_json::json!({
            "status": "ok",
            "events": [{
                "kind": "irq",
                "id": 1,
                "time_ns": 0,
                "seq": 0,
                "irq_id": "i".repeat(MAX_IRQ_ID_BYTES + 1),
                "action": "pulse",
            }],
        });
        let error = parse_status_response(&encode_json(&irq_event).expect("encode"))
            .expect_err("oversized irq_id");
        assert!(error.to_string().contains("irq event.irq_id"), "{error}");

        let mut hello = hello_request();
        hello.capabilities = vec!["sync".into(); MAX_HELLO_CAPABILITIES + 1];
        let error = parse_request(&encode_json(&hello).expect("encode"))
            .expect_err("too many capabilities");
        assert!(error.to_string().contains("hello.capabilities"), "{error}");

        let mut hello = hello_request();
        hello.windows = (0..=MAX_HELLO_WINDOWS as u32)
            .map(|id| WindowDesc {
                id,
                side: WindowSide::A,
                base: 0,
                size: 0,
                target_base: 0,
            })
            .collect();
        let error =
            parse_request(&encode_json(&hello).expect("encode")).expect_err("too many windows");
        assert!(error.to_string().contains("hello.windows"), "{error}");

        let mut hello = hello_request();
        hello.irqs = (0..=MAX_HELLO_IRQS)
            .map(|index| ExternalIrqDesc {
                id: format!("irq{index}"),
                line: 0,
                kind: IrqKind::Level,
            })
            .collect();
        let error =
            parse_request(&encode_json(&hello).expect("encode")).expect_err("too many irqs");
        assert!(error.to_string().contains("hello.irqs"), "{error}");

        let mut hello = hello_request();
        hello.irqs = vec![ExternalIrqDesc {
            id: "i".repeat(MAX_IRQ_ID_BYTES + 1),
            line: 0,
            kind: IrqKind::Level,
        }];
        let error = parse_request(&encode_json(&hello).expect("encode"))
            .expect_err("oversized hello irq id");
        assert!(error.to_string().contains("hello.irqs[0].id"), "{error}");
    }
}
