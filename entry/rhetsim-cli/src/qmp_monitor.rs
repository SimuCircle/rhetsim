//! Local unix-socket QMP compatibility frontend.
//!
//! QMP is a compatibility frontend over the same single-threaded Session as
//! the stdio/dev monitors. Requests are queued to the Session loop and mapped
//! to the typed control commands; Session events are mapped to QMP events.

use rhetsim_core::sync::MutexExt;
use rhetsim_qemu_adapter::qmp::types::{
    QmpError, QmpErrorBody, QmpEvent, QmpRequest, QmpResponse, QmpTimestamp,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Maximum number of queued QMP client requests.
const MAX_PENDING: usize = 256;
/// Maximum number of concurrent QMP clients.
const MAX_CLIENTS: usize = 16;
/// Bounded per-client response/event outbox.
const OUTBOX: usize = 64;

/// One QMP request submitted by a client.
pub(crate) struct QmpClientRequest {
    pub(crate) client: u64,
    pub(crate) request: QmpRequest,
}

struct QmpState {
    clients: BTreeMap<u64, SyncSender<String>>,
    writers: Vec<std::thread::JoinHandle<()>>,
    readers: Vec<std::thread::JoinHandle<()>>,
    streams: BTreeMap<u64, Arc<UnixStream>>,
    accept: Option<std::thread::JoinHandle<()>>,
    closing: bool,
    next_client: u64,
    pending: Vec<QmpClientRequest>,
}

/// Bound local QMP socket.
pub(crate) struct QmpMonitor {
    state: Arc<Mutex<QmpState>>,
    path: PathBuf,
}

impl QmpMonitor {
    /// Bind `unix:<path>` with 0600 permissions.
    pub(crate) fn bind(spec: &str) -> Result<Self, String> {
        let path = spec
            .strip_prefix("unix:")
            .ok_or_else(|| format!("--qmp '{spec}': expected unix:<path>"))?;
        if path.is_empty() {
            return Err("--qmp unix: path is empty".to_string());
        }
        let path = PathBuf::from(path);
        if path.exists() {
            return Err(format!(
                "QMP socket '{}' already exists (remove it if stale)",
                path.display()
            ));
        }
        let listener = UnixListener::bind(&path)
            .map_err(|error| format!("bind '{}': {error}", path.display()))?;
        if let Err(error) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&path);
            return Err(format!("chmod '{}': {error}", path.display()));
        }
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("nonblocking '{}': {error}", path.display()))?;
        let state = Arc::new(Mutex::new(QmpState {
            clients: BTreeMap::new(),
            writers: Vec::new(),
            readers: Vec::new(),
            streams: BTreeMap::new(),
            accept: None,
            closing: false,
            next_client: 0,
            pending: Vec::new(),
        }));
        let accept = spawn_accept(listener, Arc::clone(&state));
        lock(&state).accept = Some(accept);
        Ok(Self { state, path })
    }

    /// Socket path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Drain queued client requests.
    pub(crate) fn take_requests(&self) -> Vec<QmpClientRequest> {
        std::mem::take(&mut lock(&self.state).pending)
    }

    /// Send a successful QMP response.
    pub(crate) fn respond_result(&self, client: u64, result: Value) {
        let response = QmpResponse { result };
        if let Ok(value) = serde_json::to_value(response) {
            send(&self.state, client, value);
        }
    }

    /// Send a QMP error response.
    pub(crate) fn respond_error(&self, client: u64, class: &str, desc: impl Into<String>) {
        let error = QmpError {
            error: QmpErrorBody {
                class: class.to_string(),
                desc: desc.into(),
            },
        };
        if let Ok(value) = serde_json::to_value(error) {
            send(&self.state, client, value);
        }
    }

    /// Broadcast a QMP event to all connected clients.
    pub(crate) fn broadcast_event(&self, name: &str, data: Value) {
        let event = QmpEvent {
            event: name.to_string(),
            timestamp: now_timestamp(),
            data,
        };
        if let Ok(value) = serde_json::to_value(event) {
            broadcast(&self.state, &value.to_string());
        }
    }

    /// Stop accepting clients, flush queued responses/events and join the
    /// accept, reader and writer threads.
    pub(crate) fn close(&self) {
        let (accept, writers, readers, streams) = {
            let mut state = lock(&self.state);
            state.closing = true;
            state.clients.clear();
            (
                state.accept.take(),
                std::mem::take(&mut state.writers),
                std::mem::take(&mut state.readers),
                std::mem::take(&mut state.streams),
            )
        };
        for stream in streams.values() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        if let Some(accept) = accept {
            let _ = accept.join();
        }
        for writer in writers {
            let _ = writer.join();
        }
        for reader in readers {
            let _ = reader.join();
        }
    }
}

impl Drop for QmpMonitor {
    fn drop(&mut self) {
        self.close();
        let _ = fs::remove_file(&self.path);
    }
}

/// Map a Session event kind to its QMP event name.
pub(crate) fn event_name(kind: &str) -> Option<&'static str> {
    match kind {
        "session.stopped" => Some("STOP"),
        "session.resumed" => Some("RESUME"),
        "session.destroyed" => Some("SHUTDOWN"),
        _ => None,
    }
}

fn now_timestamp() -> QmpTimestamp {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    QmpTimestamp {
        seconds: duration.as_secs(),
        microseconds: u64::from(duration.subsec_micros()),
    }
}

fn lock(state: &Arc<Mutex<QmpState>>) -> std::sync::MutexGuard<'_, QmpState> {
    state.lock_or_recover()
}

fn greeting() -> String {
    json!({
        "QMP": {
            "version": {
                "qemu": {"major": 8, "minor": 2, "micro": 0},
                "package": "rhetsim"
            },
            "capabilities": []
        }
    })
    .to_string()
}

fn send(state: &Arc<Mutex<QmpState>>, client: u64, value: Value) {
    let line = value.to_string();
    let mut state = lock(state);
    let remove = match state.clients.get(&client) {
        Some(outbox) => outbox.try_send(line).is_err(),
        None => false,
    };
    if remove {
        state.clients.remove(&client);
    }
}

fn broadcast(state: &Arc<Mutex<QmpState>>, line: &str) {
    let mut state = lock(state);
    let failed: Vec<u64> = state
        .clients
        .iter()
        .filter_map(|(id, outbox)| match outbox.try_send(line.to_string()) {
            Ok(()) => None,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => Some(*id),
        })
        .collect();
    for id in failed {
        state.clients.remove(&id);
    }
}

fn spawn_accept(
    listener: UnixListener,
    state: Arc<Mutex<QmpState>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || loop {
        if lock(&state).closing {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let mut guard = lock(&state);
                if guard.closing {
                    break;
                }
                if guard.clients.len() >= MAX_CLIENTS {
                    drop(guard);
                    reject(stream);
                    continue;
                }
                let Ok(writer) = stream.try_clone() else {
                    continue;
                };
                let Ok(reader) = stream.try_clone() else {
                    continue;
                };
                let client = guard.next_client;
                guard.next_client += 1;
                let (outbox, receiver) = sync_channel(OUTBOX);
                let _ = outbox.try_send(greeting());
                guard.clients.insert(client, outbox);
                guard.streams.insert(client, Arc::new(stream));
                guard.writers.push(spawn_writer(writer, receiver));
                guard
                    .readers
                    .push(spawn_reader(reader, client, Arc::clone(&state)));
                drop(guard);
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    })
}

fn reject(mut stream: UnixStream) {
    let error = QmpError {
        error: QmpErrorBody {
            class: "GenericError".to_string(),
            desc: "too many QMP clients".to_string(),
        },
    };
    if let Ok(text) = serde_json::to_string(&error) {
        let _ = writeln!(stream, "{text}");
    }
}

fn spawn_writer(mut stream: UnixStream, receiver: Receiver<String>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for line in receiver {
            if writeln!(stream, "{line}").is_err() || stream.flush().is_err() {
                break;
            }
        }
        let _ = stream.shutdown(std::net::Shutdown::Both);
    })
}

fn spawn_reader(
    stream: UnixStream,
    client: u64,
    state: Arc<Mutex<QmpState>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            let Ok(line) = line else {
                break;
            };
            if line.trim().is_empty() {
                continue;
            }
            let request: QmpRequest = match serde_json::from_str(&line) {
                Ok(request) => request,
                Err(error) => {
                    let guard = lock(&state);
                    if let Some(outbox) = guard.clients.get(&client) {
                        let error = QmpError {
                            error: QmpErrorBody {
                                class: "GenericError".to_string(),
                                desc: error.to_string(),
                            },
                        };
                        if let Ok(text) = serde_json::to_string(&error) {
                            let _ = outbox.try_send(text);
                        }
                    }
                    continue;
                }
            };
            let mut guard = lock(&state);
            if !guard.clients.contains_key(&client) {
                break;
            }
            if guard.pending.len() >= MAX_PENDING {
                let error = QmpError {
                    error: QmpErrorBody {
                        class: "GenericError".to_string(),
                        desc: "QMP queue is full".to_string(),
                    },
                };
                if let Some(outbox) = guard.clients.get(&client) {
                    if let Ok(text) = serde_json::to_string(&error) {
                        let _ = outbox.try_send(text);
                    }
                }
                continue;
            }
            guard.pending.push(QmpClientRequest { client, request });
        }
        let mut guard = lock(&state);
        guard.clients.remove(&client);
        guard.streams.remove(&client);
    })
}
