//! Console, serial input and raw-terminal setup for the unified boot path.

use crate::cli::args::ParsedArgs;
use crate::*;
use rhetsim_core::sync::MutexExt;
use std::path::PathBuf;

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
    pub(crate) _stdin_thread: Option<std::thread::JoinHandle<()>>,
    pub(crate) aux_uart_slot: Arc<Mutex<Option<Arc<dyn ConsoleIo>>>>,
    pub(crate) _aux_input_thread: Option<std::thread::JoinHandle<()>>,
}

#[allow(clippy::too_many_arguments)]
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
    let uart_input_at = parsed
        .num_checked("--uart-input-delay-ms", 0)?
        .saturating_mul(timebase_hz / 1000);
    let aux_input_at = parsed
        .num_checked("--aux-uart-input-delay-ms", 0)?
        .saturating_mul(timebase_hz / 1000);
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
            Some(millis.saturating_mul(timebase_hz / 1000))
        }
        None => None,
    };

    let raw_guard = if interactive_console {
        info!(target: "boot", "Booting interactive (Ctrl-A X to quit)...");
        Some(RawTermGuard::enter())
    } else {
        None
    };

    let stop_slot: Arc<Mutex<Arc<AtomicBool>>> =
        Arc::new(Mutex::new(Arc::new(AtomicBool::new(false))));
    let stdin_thread = if interactive_console {
        let uart_slot_ref = Arc::clone(&uart_slot);
        let slot_ref = stop_slot.clone();
        Some(std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 64];
            let mut ctrl_a = false;
            let push = |bytes: &[u8]| {
                let guard = uart_slot_ref.lock_or_recover();
                if let Some(uart) = guard.as_ref() {
                    uart.push_input(bytes);
                }
            };
            loop {
                match stdin.read(&mut buf) {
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
                    Err(_) => break,
                }
            }
        }))
    } else {
        None
    };

    let aux_uart_slot: Arc<Mutex<Option<Arc<dyn ConsoleIo>>>> = Arc::new(Mutex::new(None));
    let aux_input_thread = match aux_uart_input_fifo.as_deref() {
        Some(path) => {
            require_fifo(path, "--aux-uart-input-fifo")?;
            let slot = Arc::clone(&aux_uart_slot);
            let path = path.to_string();
            Some(std::thread::spawn(move || aux_uart_fifo_loop(&path, slot)))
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
        _stdin_thread: stdin_thread,
        aux_uart_slot,
        _aux_input_thread: aux_input_thread,
    })
}
