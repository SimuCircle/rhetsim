//! Unix-socket developer monitor frontend.
//!
//! Each connection speaks JSON lines:
//!
//! ```text
//! -> {"id":1,"command":"status"}
//! <- {"schema_version":1,"id":1,"request_id":0,"name":"status","result":{...}}
//! <- {"schema_version":1,"event":"command.completed","seq":1,"step":1,"audience":"dev","request_id":0,"detail":...}
//! ```
//!
//! Requests are queued for the single-threaded Session loop; responses and
//! events are written by per-client writer threads through bounded outboxes,
//! so a slow client is dropped instead of blocking the simulator.

use rhetsim_core::sync::MutexExt;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Maximum number of queued client requests.
const MAX_PENDING: usize = 256;
/// Maximum number of concurrent clients.
const MAX_CLIENTS: usize = 16;
/// Bounded per-client response outbox.
const OUTBOX: usize = 64;

/// One command submitted by a dev-workspace client.
pub(crate) struct DevRequest {
    pub(crate) client: u64,
    pub(crate) id: Option<u64>,
    pub(crate) command: String,
    pub(crate) args: Value,
}

struct DevState {
    clients: BTreeMap<u64, SyncSender<String>>,
    writers: Vec<std::thread::JoinHandle<()>>,
    readers: Vec<std::thread::JoinHandle<()>>,
    streams: BTreeMap<u64, Arc<UnixStream>>,
    accept: Option<std::thread::JoinHandle<()>>,
    closing: bool,
    next_client: u64,
    pending: Vec<DevRequest>,
}

/// Bound unix-socket monitor.
pub(crate) struct DevMonitor {
    state: Arc<Mutex<DevState>>,
    path: PathBuf,
}

impl DevMonitor {
    /// Bind `unix:<path>` with 0600 permissions.
    pub(crate) fn bind(spec: &str) -> Result<Self, String> {
        let path = spec
            .strip_prefix("unix:")
            .ok_or_else(|| format!("--dev-monitor '{spec}': expected unix:<path>"))?;
        if path.is_empty() {
            return Err("--dev-monitor unix: path is empty".to_string());
        }
        let path = PathBuf::from(path);
        if path.exists() {
            return Err(format!(
                "dev monitor socket '{}' already exists (remove it if stale)",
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
        let state = Arc::new(Mutex::new(DevState {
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
    pub(crate) fn take_requests(&self) -> Vec<DevRequest> {
        std::mem::take(&mut lock(&self.state).pending)
    }

    /// Send one response to `client`.
    pub(crate) fn respond(&self, client: u64, value: Value) {
        send(&self.state, client, value);
    }

    /// Broadcast one event to all connected clients.
    pub(crate) fn broadcast(&self, value: Value) {
        let line = value.to_string();
        let mut state = lock(&self.state);
        let failed: Vec<u64> = state
            .clients
            .iter()
            .filter_map(|(id, outbox)| match outbox.try_send(line.clone()) {
                Ok(()) => None,
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => Some(*id),
            })
            .collect();
        for id in failed {
            state.clients.remove(&id);
        }
    }

    /// Stop accepting clients, flush queued responses/events and join the
    /// accept, reader and writer threads so teardown leaves no detached
    /// threads touching monitor state.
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

impl Drop for DevMonitor {
    fn drop(&mut self) {
        self.close();
        let _ = fs::remove_file(&self.path);
    }
}

fn lock(state: &Arc<Mutex<DevState>>) -> std::sync::MutexGuard<'_, DevState> {
    state.lock_or_recover()
}

fn send(state: &Arc<Mutex<DevState>>, client: u64, value: Value) {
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

fn spawn_accept(
    listener: UnixListener,
    state: Arc<Mutex<DevState>>,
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
    let _ = writeln!(
        stream,
        "{}",
        json!({ "schema_version": 1, "error": "too many dev monitor clients" })
    );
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
    state: Arc<Mutex<DevState>>,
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
            let Ok(request) = serde_json::from_str::<Value>(&line) else {
                send(
                    &state,
                    client,
                    json!({ "schema_version": 1, "error": "invalid JSON request" }),
                );
                continue;
            };
            match parse_request(&request) {
                Ok((id, command, args)) => {
                    let mut guard = lock(&state);
                    if !guard.clients.contains_key(&client) {
                        break;
                    }
                    if guard.pending.len() >= MAX_PENDING {
                        drop(guard);
                        send(
                            &state,
                            client,
                            json!({
                                "schema_version": 1,
                                "id": id,
                                "error": "dev monitor queue is full",
                            }),
                        );
                        continue;
                    }
                    guard.pending.push(DevRequest {
                        client,
                        id,
                        command,
                        args,
                    });
                }
                Err(error) => send(
                    &state,
                    client,
                    json!({ "schema_version": 1, "error": error }),
                ),
            }
        }
        let mut guard = lock(&state);
        guard.clients.remove(&client);
        guard.streams.remove(&client);
    })
}

fn parse_request(value: &Value) -> Result<(Option<u64>, String, Value), String> {
    let object = value
        .as_object()
        .ok_or_else(|| "request must be a JSON object".to_string())?;
    let id = object.get("id").and_then(Value::as_u64);
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| "request requires a string 'command'".to_string())?;
    let args = object.get("args").cloned().unwrap_or(Value::Null);
    Ok((id, command.to_string(), args))
}
