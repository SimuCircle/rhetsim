//! Console, serial input and raw-terminal setup for the unified boot path.

use crate::cli;
use crate::cli::args::ParsedArgs;
use rhetsim_control::stdin_raw::read_stdin_raw;
use rhetsim_core::host::ConsoleIo;
use rhetsim_core::sync::MutexExt;
use std::io::{Read as IoRead, Write as IoWrite};
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{error, info, warn};

/// Shared host-side UART sink slot (file, stdout or child log).
pub(crate) type SharedSink = Arc<Mutex<Option<Box<dyn IoWrite + Send>>>>;

/// Serial/console state prepared once per run and reused across boots.
pub(crate) struct ConsoleState {
    /// Per-boot primary console handle installed by the realized UART.
    pub(crate) uart_slot: Arc<Mutex<Option<Arc<dyn ConsoleIo>>>>,
    pub(crate) uart_log_path: Option<String>,
    /// Batch-mode primary output destination (stdout or `--uart-log`).
    pub(crate) root_sink: SharedSink,
    pub(crate) aux_uart_id: String,
    /// Auxiliary UART output destination (`--aux-uart-log`).
    pub(crate) aux_sink: SharedSink,
    /// Per-active-child UART log destinations (`--child-uart-log`).
    pub(crate) child_sinks: Vec<SharedSink>,
    pub(crate) uart_input: Option<Vec<u8>>,
    pub(crate) aux_uart_input: Option<Vec<u8>>,
    pub(crate) uart_input_at: u64,
    pub(crate) aux_input_at: u64,
    pub(crate) timed_uart_inputs: Vec<(u64, Vec<u8>)>,
    pub(crate) timed_aux_inputs: Vec<(u64, Vec<u8>)>,
    pub(crate) child_uart_inputs: Vec<(usize, u64, Vec<u8>)>,
    pub(crate) child_stop_markers: Vec<(usize, Vec<u8>)>,
    pub(crate) dump_at_ticks: Option<u64>,
    /// Kept alive for the run so raw mode is restored on drop.
    pub(crate) _raw_guard: Option<RawTermGuard>,
    pub(crate) stop_slot: Arc<Mutex<Arc<AtomicBool>>>,
    pub(crate) stdin_stop: Arc<AtomicBool>,
    pub(crate) stdin_thread: Option<std::thread::JoinHandle<()>>,
    pub(crate) aux_uart_slot: Arc<Mutex<Option<Arc<dyn ConsoleIo>>>>,
    pub(crate) aux_input_stop: Arc<AtomicBool>,
    pub(crate) aux_input_thread: Option<std::thread::JoinHandle<()>>,
}

pub(crate) fn prepare_console(
    parsed: &ParsedArgs,
    interactive_console: bool,
    root_capture: bool,
    timebase_hz: u64,
    active_children: &[rhetsim_kit::DomainPath],
    aux_uart_default: Option<&str>,
) -> Result<ConsoleState, cli::CliError> {
    let uart_slot: Arc<Mutex<Option<Arc<dyn ConsoleIo>>>> = Arc::new(Mutex::new(None));

    let uart_log_path = parsed.str("--uart-log");
    let root_sink: SharedSink = if !root_capture {
        Arc::new(Mutex::new(None))
    } else if let Some(path) = uart_log_path.as_deref() {
        let file = std::fs::File::create(path).map_err(|e| {
            cli::CliError::runtime(format!("Failed to create UART log '{path}': {e}"))
        })?;
        Arc::new(Mutex::new(Some(Box::new(file))))
    } else {
        Arc::new(Mutex::new(Some(Box::new(std::io::stdout()))))
    };

    let aux_uart_id = match parsed.str("--aux-uart") {
        Some(id) => id,
        None => match aux_uart_default {
            Some(id) => id.to_string(),
            None => {
                if parsed.str("--aux-uart-log").is_some() {
                    return Err(cli::CliError::usage(
                        "this machine profile has no auxiliary UART; \
                         pass --aux-uart <unit> or select a profile that defines one",
                    ));
                }
                String::new()
            }
        },
    };
    let aux_uart_log_path = parsed.str("--aux-uart-log");
    let aux_sink: SharedSink = match aux_uart_log_path.as_deref() {
        Some(path) => {
            let file = std::fs::File::create(path).map_err(|e| {
                cli::CliError::runtime(format!("Failed to create aux UART log '{path}': {e}"))
            })?;
            Arc::new(Mutex::new(Some(Box::new(file))))
        }
        None => Arc::new(Mutex::new(None)),
    };

    // Child UART logs (`--child-uart-log DIR`).
    let child_uart_log_dir = parsed.str("--child-uart-log").map(PathBuf::from);
    if let Some(dir) = &child_uart_log_dir {
        std::fs::create_dir_all(dir).map_err(|error| {
            cli::CliError::runtime(format!(
                "cannot create --child-uart-log dir '{}': {error}",
                dir.display()
            ))
        })?;
    }
    let mut child_sinks = Vec::with_capacity(active_children.len());
    for path in active_children {
        if let Some(dir) = &child_uart_log_dir {
            let name = path.as_str().replace('.', "_");
            let log_path = dir.join(format!("{name}.log"));
            match std::fs::File::create(&log_path) {
                Ok(file) => {
                    info!(
                        target: "boot",
                        "child {} UART log: {}",
                        path.as_str(),
                        log_path.display()
                    );
                    child_sinks.push(Arc::new(Mutex::new(Some(
                        Box::new(file) as Box<dyn IoWrite + Send>
                    ))));
                }
                Err(error) => {
                    return Err(cli::CliError::runtime(format!(
                        "cannot create child UART log '{}': {error}",
                        log_path.display()
                    )));
                }
            }
        } else {
            child_sinks.push(Arc::new(Mutex::new(None)));
        }
    }

    let read_input = |path: &str| -> Result<Vec<u8>, cli::CliError> {
        std::fs::read(path)
            .map_err(|e| cli::CliError::runtime(format!("Failed to read UART input '{path}': {e}")))
    };
    let uart_input = match parsed.str("--uart-input") {
        Some(path) => Some(read_input(&path)?),
        None => None,
    };
    let aux_uart_input = match parsed.str("--aux-uart-input") {
        Some(path) => Some(read_input(&path)?),
        None => None,
    };
    let aux_uart_input_fifo = parsed.str("--aux-uart-input-fifo");
    if aux_uart_input_fifo.is_some() && parsed.str("--aux-uart-log").is_none() {
        return Err(cli::CliError::usage(
            "--aux-uart-input-fifo requires --aux-uart-log (the aux UART is only \
             instantiated when its output is captured)",
        ));
    }
    let uart_input_at = crate::timebase::millis_to_ticks(
        parsed.num_checked("--uart-input-delay-ms", 0)?,
        timebase_hz,
    );
    let aux_input_at = crate::timebase::millis_to_ticks(
        parsed.num_checked("--aux-uart-input-delay-ms", 0)?,
        timebase_hz,
    );
    let timed_uart_inputs = parse_timed_uart_inputs(parsed, "--uart-input-at", timebase_hz)?;
    let timed_aux_inputs = parse_timed_uart_inputs(parsed, "--aux-uart-input-at", timebase_hz)?;
    let child_uart_inputs = parse_child_uart_inputs(parsed, timebase_hz, active_children)
        .map_err(cli::CliError::usage)?
        .into_iter()
        .map(|spec| {
            let data = read_input(&spec.path.to_string_lossy())?;
            Ok((spec.child, spec.at_ticks, data))
        })
        .collect::<Result<Vec<_>, cli::CliError>>()?;
    let child_stop_markers =
        parse_child_stop_markers(parsed, active_children).map_err(cli::CliError::usage)?;
    let dump_at_ticks = match parsed.str("--dump-mem-at-ms") {
        Some(value) => {
            let millis: u64 = value
                .trim()
                .parse()
                .map_err(|_| cli::CliError::usage(format!("invalid --dump-mem-at-ms '{value}'")))?;
            Some(crate::timebase::millis_to_ticks(millis, timebase_hz))
        }
        None => None,
    };

    let raw_guard = if interactive_console {
        info!(target: "boot", "Booting interactive (Ctrl-A X to quit)...");
        RawTermGuard::enter()
    } else {
        None
    };

    let stop_slot: Arc<Mutex<Arc<AtomicBool>>> =
        Arc::new(Mutex::new(Arc::new(AtomicBool::new(false))));
    let stdin_stop = Arc::new(AtomicBool::new(false));
    let stdin_thread = if interactive_console {
        let uart_slot_ref = Arc::clone(&uart_slot);
        let slot_ref = stop_slot.clone();
        let stdin_stop_ref = Arc::clone(&stdin_stop);
        Some(std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let mut ctrl_a = false;
            let push = |bytes: &[u8]| {
                let guard = uart_slot_ref.lock_or_recover();
                if let Some(uart) = guard.as_ref() {
                    uart.push_input(bytes);
                }
            };
            loop {
                if stdin_stop_ref.load(Ordering::Relaxed) {
                    break;
                }
                let mut fd = libc::pollfd {
                    fd: libc::STDIN_FILENO,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one valid pollfd; 50 ms timeout lets Drop observe
                // the stop latch without blocking shutdown.
                let ready = unsafe { libc::poll(&mut fd, 1, 50) };
                if ready < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if ready == 0 {
                    continue;
                }
                if stdin_stop_ref.load(Ordering::Relaxed) {
                    break;
                }
                match read_stdin_raw(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        for &b in &buf[..n] {
                            if ctrl_a {
                                ctrl_a = false;
                                if b == b'x' || b == b'X' {
                                    {
                                        let stop = slot_ref.lock_or_recover();
                                        stop.store(true, Ordering::Relaxed);
                                    }
                                    return;
                                }
                                push(&[0x01, b]);
                                continue;
                            }
                            if b == 0x01 {
                                ctrl_a = true;
                                continue;
                            }
                            push(&[b]);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }))
    } else {
        None
    };

    let aux_uart_slot: Arc<Mutex<Option<Arc<dyn ConsoleIo>>>> = Arc::new(Mutex::new(None));
    let aux_input_stop = Arc::new(AtomicBool::new(false));
    let aux_input_thread = match aux_uart_input_fifo.as_deref() {
        Some(path) => {
            require_fifo(path, "--aux-uart-input-fifo")?;
            let slot = Arc::clone(&aux_uart_slot);
            let stop = Arc::clone(&aux_input_stop);
            let path = path.to_string();
            Some(std::thread::spawn(move || {
                aux_uart_fifo_loop(&path, slot, stop)
            }))
        }
        None => None,
    };

    Ok(ConsoleState {
        uart_slot,
        uart_log_path,
        root_sink,
        aux_uart_id,
        aux_sink,
        child_sinks,
        uart_input,
        aux_uart_input,
        uart_input_at,
        aux_input_at,
        timed_uart_inputs,
        timed_aux_inputs,
        child_uart_inputs,
        child_stop_markers,
        dump_at_ticks,
        _raw_guard: raw_guard,
        stop_slot,
        stdin_stop,
        stdin_thread,
        aux_uart_slot,
        aux_input_stop,
        aux_input_thread,
    })
}

impl Drop for ConsoleState {
    fn drop(&mut self) {
        self.stdin_stop.store(true, Ordering::Relaxed);
        self.aux_input_stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.stdin_thread.take() {
            if handle.join().is_err() {
                warn!(target: "console", "interactive stdin reader thread panicked");
            }
        }
        if let Some(handle) = self.aux_input_thread.take() {
            if handle.join().is_err() {
                warn!(target: "console", "aux UART FIFO reader thread panicked");
            }
        }
    }
}

/// One `--child-uart-input-at` chunk resolved to an active child index.
#[derive(Debug)]
pub struct ChildUartInputSpec {
    pub child: usize,
    pub at_ticks: u64,
    pub path: std::path::PathBuf,
}

/// Resolve a child domain name to its active-child index.
fn child_index(children: &[rhetsim_kit::DomainPath], domain: &str) -> Option<usize> {
    children.iter().position(|path| path.as_str() == domain)
}

/// Parse repeatable `--child-uart-input-at DOMAIN:MS:PATH` chunks. Input files
/// are read by the caller so parse errors stay separate from read errors.
pub fn parse_child_uart_inputs(
    parsed: &ParsedArgs,
    timebase_hz: u64,
    children: &[rhetsim_kit::DomainPath],
) -> Result<Vec<ChildUartInputSpec>, String> {
    let mut specs = Vec::new();
    for spec in parsed.str_all("--child-uart-input-at") {
        let mut parts = spec.splitn(3, ':');
        let (Some(domain), Some(millis), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(format!(
                "invalid --child-uart-input-at '{spec}' (want DOMAIN:MS:PATH)"
            ));
        };
        let child = child_index(children, domain).ok_or_else(|| {
            format!("--child-uart-input-at: '{domain}' is not an active child domain")
        })?;
        let millis: u64 = millis.trim().parse().map_err(|_| {
            format!("invalid child input delay '{millis}' in --child-uart-input-at")
        })?;
        specs.push(ChildUartInputSpec {
            child,
            at_ticks: crate::timebase::millis_to_ticks(millis, timebase_hz),
            path: std::path::PathBuf::from(path),
        });
    }
    Ok(specs)
}

/// Parse repeatable `--child-stop-marker DOMAIN:MARKER` options. A marker must
/// match a complete child UART output line.
pub fn parse_child_stop_markers(
    parsed: &ParsedArgs,
    children: &[rhetsim_kit::DomainPath],
) -> Result<Vec<(usize, Vec<u8>)>, String> {
    let mut markers = Vec::new();
    for spec in parsed.str_all("--child-stop-marker") {
        let Some((domain, marker)) = spec.split_once(':') else {
            return Err(format!(
                "invalid --child-stop-marker '{spec}' (want DOMAIN:MARKER)"
            ));
        };
        if marker.is_empty() {
            return Err(format!("--child-stop-marker '{spec}' has an empty marker"));
        }
        let child = child_index(children, domain).ok_or_else(|| {
            format!("--child-stop-marker: '{domain}' is not an active child domain")
        })?;
        markers.push((child, marker.as_bytes().to_vec()));
    }
    Ok(markers)
}

/// Parse repeatable `--uart-input-at MS:PATH` chunks; `MS` is guest time in
/// milliseconds.
fn parse_timed_uart_inputs(
    parsed: &ParsedArgs,
    flag: &str,
    timebase_hz: u64,
) -> Result<Vec<(u64, Vec<u8>)>, cli::CliError> {
    parsed
        .str_all(flag)
        .into_iter()
        .map(|spec| {
            let Some((delay, path)) = spec.split_once(':') else {
                return Err(cli::CliError::usage(format!(
                    "invalid {flag} '{spec}' (want MS:PATH)"
                )));
            };
            let millis: u64 = delay
                .trim()
                .parse()
                .map_err(|_| cli::CliError::usage(format!("invalid delay '{delay}' in {flag}")))?;
            let data = std::fs::read(path).map_err(|e| {
                cli::CliError::runtime(format!("Failed to read UART input '{path}': {e}"))
            })?;
            Ok((crate::timebase::millis_to_ticks(millis, timebase_hz), data))
        })
        .collect()
}

/// Require `path` to be an existing FIFO; print a clear error otherwise.
fn require_fifo(path: &str, flag: &str) -> Result<(), cli::CliError> {
    use std::os::unix::fs::FileTypeExt;
    match std::fs::metadata(path) {
        Ok(meta) if meta.file_type().is_fifo() => Ok(()),
        Ok(_) => Err(cli::CliError::usage(format!(
            "{flag} '{path}' is not a FIFO (create it with mkfifo)"
        ))),
        Err(error) => Err(cli::CliError::usage(format!("{flag} '{path}': {error}"))),
    }
}

/// Push host bytes from an auxiliary-UART FIFO into the current boot's UART.
/// The FIFO is opened non-blocking so startup does not wait for a writer.
fn aux_uart_fifo_loop(
    path: &str,
    slot: Arc<Mutex<Option<Arc<dyn ConsoleIo>>>>,
    stop: Arc<AtomicBool>,
) {
    let Ok(c_path) = std::ffi::CString::new(path) else {
        error!(target: "console", "aux UART FIFO path contains a NUL byte");
        return;
    };
    // SAFETY: `c_path` is a NUL-terminated C string that stays alive for the
    // call; the flags follow the libc `open` contract.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        error!(
            target: "console",
            "Failed to open aux UART FIFO '{path}': {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    // SAFETY: `fd` is a fresh descriptor returned by `open` above; ownership
    // transfers exclusively to `File`.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut buf = [0u8; 256];
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match file.read(&mut buf) {
            Ok(0) => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Ok(n) => {
                let uart = slot.lock_or_recover().clone();
                if let Some(uart) = uart {
                    uart.push_input(&buf[..n]);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                warn!(target: "console", "aux UART FIFO '{path}' read failed: {error}");
                break;
            }
        }
    }
}

pub(crate) struct RawTermGuard {
    orig: libc::termios,
}

impl RawTermGuard {
    fn enter() -> Option<Self> {
        // SAFETY: `orig` is a writable termios buffer and stdin is a valid
        // descriptor; tcgetattr/tcsetattr operate on the calling terminal.
        unsafe {
            let mut orig: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut orig) != 0 {
                warn!(
                    target: "console",
                    "interactive console: tcgetattr(stdin) failed: {}",
                    std::io::Error::last_os_error()
                );
                return None;
            }
            let mut raw = orig;
            libc::cfmakeraw(&mut raw);
            // Keep output newline translation: cfmakeraw() clears OPOST, which
            // would make every simulator log and guest "\n" continue at the
            // previous column instead of returning to the left margin.
            raw.c_oflag |= libc::OPOST | libc::ONLCR;
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) != 0 {
                warn!(
                    target: "console",
                    "interactive console: tcsetattr(stdin) failed: {}",
                    std::io::Error::last_os_error()
                );
                return None;
            }
            Some(Self { orig })
        }
    }
}

impl Drop for RawTermGuard {
    fn drop(&mut self) {
        // SAFETY: `self.orig` was filled by tcgetattr and remains a valid
        // termios record for stdin.
        unsafe {
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.orig) != 0 {
                warn!(
                    target: "console",
                    "interactive console: restoring termios failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
    }
}
