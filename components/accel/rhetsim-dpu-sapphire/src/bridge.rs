//! Shared bridge between the root PCIe endpoint and its child-domain units.
//!
//! The root endpoint owns PCIe configuration, DMA and the virtio functions.
//! Child-domain units (`soc0`, `service0`, `doorbell0`, `hostwin0`) publish or
//! consume the inner memory, interrupt controller, UART and virtio service
//! through this type-erased handle.

use crate::memory::DpuMemory;
use crate::regs::*;
use crate::{State, VirtioService};
use rhetsim_kit::host::{ConsoleIo, HostMemory};
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::rhetsim_core::irq::IrqSink;
use rhetsim_kit::sync::MutexExt;
use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub(crate) struct DpuBridge {
    pub(crate) os_mode: bool,
    pub(crate) inner_mem: Arc<DpuMemory>,
    pub(crate) virtio_sram: Arc<DpuMemory>,
    pub(crate) uart_log: Option<PathBuf>,
    pub(crate) uart_input: Option<PathBuf>,
    pub(crate) state: Mutex<Option<Arc<Mutex<State>>>>,
    pub(crate) guest: Mutex<Option<(Arc<dyn GuestMem>, u64)>>,
    pub(crate) plic: Mutex<Option<Arc<dyn IrqSink>>>,
    pub(crate) uart: Mutex<Option<Arc<dyn ConsoleIo>>>,
    pub(crate) time_source: Mutex<Option<Arc<dyn Fn() -> u64 + Send + Sync>>>,
    pub(crate) service: Mutex<Option<Arc<VirtioService>>>,
    pub(crate) stop: Arc<AtomicBool>,
    input_started: AtomicBool,
}

impl DpuBridge {
    pub(crate) fn new(
        os_mode: bool,
        uart_log: Option<PathBuf>,
        uart_input: Option<PathBuf>,
    ) -> Self {
        let dram_size = if os_mode {
            INNER_OS_DRAM_SIZE
        } else {
            INNER_DRAM_SIZE
        };
        Self {
            os_mode,
            inner_mem: Arc::new(DpuMemory::deferred(
                "riscv-soc-dram",
                INNER_DRAM_BASE,
                dram_size as u64,
            )),
            virtio_sram: Arc::new(DpuMemory::deferred(
                "riscv-soc-virtio-sram",
                VIRTIO_SRAM_BASE,
                VIRTIO_SRAM_SIZE as u64,
            )),
            uart_log,
            uart_input,
            state: Mutex::new(None),
            guest: Mutex::new(None),
            plic: Mutex::new(None),
            uart: Mutex::new(None),
            time_source: Mutex::new(None),
            service: Mutex::new(None),
            stop: Arc::new(AtomicBool::new(false)),
            input_started: AtomicBool::new(false),
        }
    }

    pub(crate) fn service_key(child_domain: &str) -> String {
        format!("dpu.bridge:{child_domain}")
    }

    pub(crate) fn state(&self) -> Option<Arc<Mutex<State>>> {
        self.state.lock_or_recover().clone()
    }

    pub(crate) fn set_state(&self, state: Arc<Mutex<State>>) {
        {
            let mut slot = self.state.lock_or_recover();
            *slot = Some(state);
        }
    }

    pub(crate) fn set_guest(&self, guest: Arc<dyn GuestMem>, size: u64) {
        {
            let mut slot = self.guest.lock_or_recover();
            *slot = Some((guest, size));
        }
    }

    pub(crate) fn guest(&self) -> Option<(Arc<dyn GuestMem>, u64)> {
        self.guest.lock_or_recover().clone()
    }

    pub(crate) fn set_plic(&self, plic: Arc<dyn IrqSink>) {
        {
            let mut slot = self.plic.lock_or_recover();
            *slot = Some(plic);
        }
    }

    pub(crate) fn plic(&self) -> Option<Arc<dyn IrqSink>> {
        self.plic.lock_or_recover().clone()
    }

    pub(crate) fn raise_plic(&self, source: u32) {
        if let Some(plic) = self.plic() {
            let _ = plic.raise(source);
        }
    }

    pub(crate) fn lower_plic(&self, source: u32) {
        if let Some(plic) = self.plic() {
            let _ = plic.lower(source);
        }
    }

    pub(crate) fn set_time_source(&self, source: Arc<dyn Fn() -> u64 + Send + Sync>) {
        {
            let mut slot = self.time_source.lock_or_recover();
            *slot = Some(source);
        }
    }

    pub(crate) fn inner_ticks(&self) -> Option<u64> {
        self.time_source
            .lock_or_recover()
            .clone()
            .map(|source| source())
    }

    pub(crate) fn set_uart(&self, uart: Arc<dyn ConsoleIo>) {
        {
            let mut slot = self.uart.lock_or_recover();
            *slot = Some(uart);
        }
    }

    pub(crate) fn uart(&self) -> Option<Arc<dyn ConsoleIo>> {
        self.uart.lock_or_recover().clone()
    }

    pub(crate) fn set_service(&self, service: Arc<VirtioService>) {
        {
            let mut slot = self.service.lock_or_recover();
            *slot = Some(service);
        }
    }

    pub(crate) fn service(&self) -> Option<Arc<VirtioService>> {
        self.service.lock_or_recover().clone()
    }

    pub(crate) fn host_memory_for_domain(
        services: &rhetsim_kit::service::SharedServices,
        domain: &str,
        unit: &str,
    ) -> Option<Arc<dyn HostMemory>> {
        let key = format!("host_memory:{domain}.{unit}");
        services
            .get_typed::<rhetsim_kit::service::HostMemoryService>(&key)
            .map(|handle| handle.0.clone())
    }

    pub(crate) fn start_uart_input(&self) {
        if self.input_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(path) = self.uart_input.clone() else {
            return;
        };
        let Some(uart) = self.uart() else {
            return;
        };
        let stop = Arc::clone(&self.stop);
        thread::spawn(move || uart_input_loop(uart, path, stop));
    }

    pub(crate) fn console_writer(&self) -> Box<dyn Write + Send> {
        Box::new(DpuUartSink::new(self.uart_log.clone()))
    }
}

/// Writes drained inner UART output to the configured log or stdout.
pub(crate) struct DpuUartSink {
    path: Option<PathBuf>,
    file: Mutex<Option<File>>,
}

impl DpuUartSink {
    fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            file: Mutex::new(None),
        }
    }
}

impl Write for DpuUartSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(path) = &self.path {
            let mut slot = self.file.lock_or_recover();
            if slot.is_none() {
                *slot = Some(File::create(path)?);
            }
            slot.as_mut().expect("opened above").write_all(buf)?;
            Ok(buf.len())
        } else {
            std::io::stdout().write_all(buf)?;
            Ok(buf.len())
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(_path) = &self.path {
            {
                let mut slot = self.file.lock_or_recover();
                if let Some(file) = slot.as_mut() {
                    file.flush()?;
                }
            }
        } else {
            std::io::stdout().flush()?;
        }
        Ok(())
    }
}

fn uart_input_loop(uart: Arc<dyn ConsoleIo>, path: PathBuf, stop: Arc<AtomicBool>) {
    let path_bytes = path.as_os_str().as_bytes();
    let Ok(c_path) = CString::new(path_bytes) else {
        return;
    };
    // SAFETY: `c_path` is a NUL-terminated C string valid for the call; the
    // non-blocking read-only flags match the libc `open` contract.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return;
    }
    // SAFETY: `fd` is a fresh descriptor returned by `open` and checked
    // non-negative above; ownership transfers to `File`.
    let mut file = unsafe { File::from_raw_fd(fd) };
    let mut buf = [0u8; 256];
    while !stop.load(Ordering::Relaxed) {
        match file.read(&mut buf) {
            Ok(0) => thread::sleep(Duration::from_millis(10)),
            Ok(n) => uart.push_input(&buf[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

impl Drop for DpuBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
