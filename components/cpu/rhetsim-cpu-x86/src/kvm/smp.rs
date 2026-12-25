//! SMP vCPU threads and shared run state.

use super::services::WAKE_SIGNAL_RETRY;
use super::*;
use rhetsim_kit::sync::MutexExt;

/// State shared by the per-vCPU threads of an SMP VM.
struct SmpShared {
    host: Arc<KvmHostServices>,
    rx: Arc<RxKickerState>,
    bus: Option<Arc<MemBus>>,
    io_exit_port: Option<u16>,
    stop: WakeLatch,
    halted: AtomicBool,
    error: Mutex<Option<String>>,
    /// `pthread_t` of every vCPU thread, used to interrupt blocked KVM_RUNs.
    threads: Mutex<Vec<libc::pthread_t>>,
    /// Set by each vCPU thread after it leaves its run loop.
    done: Vec<AtomicBool>,
}

struct StopSignalState {
    refs: usize,
    previous: libc::sigaction,
}

/// Process-wide SIGUSR1 handler is shared by all running VMs and restored when
/// the last VM/guard releases it. Signal delivery itself is thread-directed
/// (`pthread_kill` to each VM's own vCPU tids), so VMs do not wake each other.
static STOP_SIGNAL_STATE: Mutex<Option<StopSignalState>> = Mutex::new(None);

extern "C" fn stop_signal_handler(_signal: libc::c_int) {}

/// RAII registration for one VM's use of the SIGUSR1 stop handler.
pub(super) struct StopSignalGuard {
    _private: (),
}

impl Drop for StopSignalGuard {
    fn drop(&mut self) {
        let mut state = STOP_SIGNAL_STATE.lock_or_recover();
        match state.as_mut() {
            Some(current) if current.refs > 1 => {
                current.refs -= 1;
            }
            Some(_) => {
                // Keep the state lock across restoration so a concurrent
                // installation cannot save our no-op handler as its previous
                // disposition before we restore the original one.
                if let Some(current) = state.take() {
                    // SAFETY: restore the handler that was installed before
                    // this process-wide registration took ownership of
                    // SIGUSR1.
                    unsafe {
                        libc::sigaction(libc::SIGUSR1, &current.previous, std::ptr::null_mut());
                    }
                }
            }
            None => {}
        }
    }
}

pub(super) fn install_stop_signal() -> Result<StopSignalGuard, String> {
    let mut state = STOP_SIGNAL_STATE.lock_or_recover();
    if let Some(current) = state.as_mut() {
        current.refs += 1;
        return Ok(StopSignalGuard { _private: () });
    }
    // SAFETY: install a no-op handler with no SA_RESTART so KVM_RUN returns
    // EINTR when this VM's vCPU threads are asked to stop, saving the previous
    // disposition for restoration when the guard drops.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = stop_signal_handler as *const () as usize;
        action.sa_flags = 0;
        if libc::sigemptyset(&mut action.sa_mask) != 0 {
            return Err(format!(
                "sigemptyset for SIGUSR1 failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut previous: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(libc::SIGUSR1, &action, &mut previous) != 0 {
            return Err(format!(
                "sigaction for SIGUSR1 failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        *state = Some(StopSignalState { refs: 1, previous });
    }
    Ok(StopSignalGuard { _private: () })
}

fn smp_poll_rx(shared: &SmpShared) -> RhetResult<()> {
    shared.host.poll_pci_rx()
}

fn set_smp_error(shared: &SmpShared, message: String) {
    {
        let mut slot = shared.error.lock_or_recover();
        if slot.is_none() {
            *slot = Some(message);
        }
    }
    shared.stop.request();
}

/// Emit a vCPU's architectural state at debug level under `rhetsim::x86`.
fn dump_vcpu_state(vcpu: &VcpuFd, index: usize) {
    if let Ok(regs) = vcpu.get_regs() {
        tracing::debug!(
            target: "rhetsim::x86",
            index,
            rip = regs.rip,
            rsp = regs.rsp,
            rflags = regs.rflags,
            rax = regs.rax,
            rbx = regs.rbx,
            rcx = regs.rcx,
            rdx = regs.rdx,
            "x86 vCPU registers"
        );
    }
    if let Ok(sregs) = vcpu.get_sregs() {
        tracing::debug!(
            target: "rhetsim::x86",
            index,
            cr0 = sregs.cr0,
            cr3 = sregs.cr3,
            cr4 = sregs.cr4,
            efer = sregs.efer,
            "x86 vCPU control registers"
        );
    }
    if let Ok(mp) = vcpu.get_mp_state() {
        tracing::debug!(target: "rhetsim::x86", index, state = ?mp.mp_state, "x86 vCPU MP state");
    }
    if let Ok(lapic) = vcpu.get_lapic() {
        let pending = |range: std::ops::Range<usize>| {
            lapic.regs[range].iter().filter(|&&byte| byte != 0).count()
        };
        tracing::debug!(
            target: "rhetsim::x86",
            index,
            isr_bytes = pending(0x100..0x110),
            irr_bytes = pending(0x200..0x210),
            "x86 vCPU LAPIC pending bytes"
        );
    }
}

struct DoneGuard<'a> {
    done: &'a AtomicBool,
}

impl Drop for DoneGuard<'_> {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
    }
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

fn run_vcpu_loop(shared: &SmpShared, vcpu: &mut VcpuFd, index: usize) {
    loop {
        if shared.stop.is_requested() {
            dump_vcpu_state(vcpu, index);
            break;
        }
        if shared.rx.take_pending() {
            if let Err(error) = smp_poll_rx(shared) {
                set_smp_error(shared, error.to_string());
                break;
            }
        }
        vcpu.set_kvm_immediate_exit(0);
        match vcpu.run() {
            Ok(VcpuExit::IoOut(port, data)) => {
                let handled = shared.host.pio.write(port, data);
                if !handled && port == 0x402 {
                    for &byte in data {
                        eprint!("{}", byte as char);
                    }
                }
                if shared.host.take_power_request().is_some() {
                    tracing::debug!(
                        target: "rhetsim::x86",
                        index,
                        port,
                        "x86 vCPU shutdown requested"
                    );
                    shared.halted.store(true, Ordering::Relaxed);
                    shared.stop.request();
                    break;
                }
                if shared.io_exit_port == Some(port) {
                    shared.halted.store(true, Ordering::Relaxed);
                    shared.stop.request();
                    break;
                }
            }
            Ok(VcpuExit::IoIn(port, data)) => {
                if !shared.host.pio.read(port, data) {
                    data.fill(0);
                }
            }
            Ok(VcpuExit::MmioRead(addr, data)) => {
                if let Err(error) = mmio_read(&shared.host, &shared.bus, addr, data) {
                    set_smp_error(shared, error.to_string());
                    break;
                }
            }
            Ok(VcpuExit::MmioWrite(addr, data)) => {
                if let Err(error) = mmio_write(&shared.host, &shared.bus, addr, data) {
                    set_smp_error(shared, error.to_string());
                    break;
                }
            }
            Ok(VcpuExit::Hlt) => {
                if !shared.host.irqchip() {
                    shared.halted.store(true, Ordering::Relaxed);
                    shared.stop.request();
                    break;
                }
            }
            Ok(VcpuExit::Shutdown) => {
                shared.halted.store(true, Ordering::Relaxed);
                set_smp_error(shared, "x86 vCPU shutdown (triple fault?)".into());
                break;
            }
            Ok(VcpuExit::FailEntry(reason, cpu)) => {
                set_smp_error(
                    shared,
                    format!("x86 vCPU entry failed: reason={reason:#x} cpu={cpu}"),
                );
                break;
            }
            Ok(VcpuExit::Intr) => {
                if shared.stop.is_requested() {
                    break;
                }
            }
            Ok(other) => {
                set_smp_error(shared, format!("unhandled x86 KVM exit: {other:?}"));
                break;
            }
            Err(error) => {
                if shared.stop.is_requested() {
                    break;
                }
                // KVM_RUN on a vCPU still in wait-for-SIPI (or one that got a
                // host signal) can return EAGAIN/EINTR; both mean "retry".
                if matches!(error.errno(), libc::EAGAIN | libc::EINTR) {
                    if shared.rx.take_pending() {
                        if let Err(error) = smp_poll_rx(shared) {
                            set_smp_error(shared, error.to_string());
                            break;
                        }
                    }
                    std::thread::yield_now();
                    continue;
                }
                set_smp_error(shared, kvm_err("KVM_RUN", error).to_string());
                break;
            }
        }
    }
}

fn run_vcpu_thread(
    shared: Arc<SmpShared>,
    mut vcpu: VcpuFd,
    index: usize,
) -> (usize, VcpuFd, Option<String>) {
    let _done = DoneGuard {
        done: &shared.done[index],
    };
    // SAFETY: pthread_self has no preconditions.
    let tid = unsafe { libc::pthread_self() };
    {
        let mut threads = shared.threads.lock_or_recover();
        threads[index] = tid;
    }
    let _rx_guard = shared.rx.register();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_vcpu_loop(&shared, &mut vcpu, index);
    }));
    let panic_error = outcome.err().map(|payload| {
        let message = format!(
            "x86 vCPU{index} thread panicked: {}",
            panic_payload_message(payload.as_ref())
        );
        set_smp_error(&shared, message.clone());
        message
    });
    (index, vcpu, panic_error)
}

impl KvmCpu {
    /// Run an SMP VM with one host thread per vCPU until it halts, stops,
    /// errors, or `timeout` elapses.
    ///
    /// `on_output` receives UART output as it is produced; output already
    /// delivered by an earlier call is not repeated (the cursor is kept in
    /// `console_written`). Returning `false` stops the VM. The vCPU threads
    /// are joined before this returns, so the `KvmCpu` remains usable (for
    /// example to inspect `output()`).
    pub fn run_smp(
        &mut self,
        timeout: Duration,
        on_output: &mut dyn FnMut(&[u8]) -> bool,
    ) -> RhetResult<()> {
        if self.paused {
            return Ok(());
        }
        if self.vcpus.is_empty() {
            return Err(RhetError::Internal("x86 VM has no vCPUs".into()));
        }
        self.host
            .ensure_stop_signal()
            .map_err(RhetError::Internal)?;
        let shared = Arc::new(SmpShared {
            host: Arc::clone(&self.host),
            rx: Arc::clone(&self.rx),
            bus: self.bus.clone(),
            io_exit_port: self.io_exit_port,
            stop: WakeLatch::new(),
            halted: AtomicBool::new(false),
            error: Mutex::new(None),
            threads: Mutex::new(vec![0; self.vcpus.len()]),
            done: (0..self.vcpus.len())
                .map(|_| AtomicBool::new(false))
                .collect(),
        });

        let vcpus = std::mem::take(&mut self.vcpus);
        let threads: Vec<_> = vcpus
            .into_iter()
            .enumerate()
            .map(|(index, vcpu)| {
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || run_vcpu_thread(shared, vcpu, index))
            })
            .collect();

        let now = Instant::now();
        let deadline = now
            .checked_add(timeout.min(Duration::from_secs(24 * 3600)))
            .unwrap_or(now);
        // Drain soon enough that short scheduler quanta are not stretched.
        let poll = Duration::from_millis(5)
            .min(timeout / 8)
            .max(Duration::from_micros(100));
        let mut written = self.console_written;
        let mut result = Ok(());
        loop {
            std::thread::sleep(poll);
            let output = shared.host.console_output();
            let chunk = (output.len() > written).then(|| output[written..].to_vec());
            if let Some(chunk) = chunk {
                written += chunk.len();
                if !on_output(&chunk) {
                    break;
                }
            }
            {
                let error = shared.error.lock_or_recover();
                if let Some(message) = error.as_ref() {
                    result = Err(RhetError::Internal(message.clone()));
                    break;
                }
            }
            if shared.stop.is_requested() || shared.halted.load(Ordering::Relaxed) {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
        }

        shared.stop.request();
        // A signal can be consumed by the no-op handler after a vCPU checks
        // the stop latch but before it enters KVM_RUN. Keep re-delivering
        // SIGUSR1 to every worker that has not exited its run loop yet; each
        // worker's pthread_t stays valid until the join below.
        loop {
            let mut waiting = false;
            {
                let threads = shared.threads.lock_or_recover();
                for (index, &tid) in threads.iter().enumerate() {
                    if shared.done[index].load(Ordering::SeqCst) {
                        continue;
                    }
                    waiting = true;
                    if tid != 0 {
                        // SAFETY: `tid` is the vCPU worker thread id recorded
                        // at spawn; pthread_kill has no further preconditions.
                        // SIGUSR1 makes a blocked KVM_RUN return EINTR.
                        unsafe { libc::pthread_kill(tid, libc::SIGUSR1) };
                    }
                }
            }
            if !waiting {
                break;
            }
            std::thread::sleep(WAKE_SIGNAL_RETRY);
        }

        let expected = threads.len();
        let mut restored: Vec<Option<VcpuFd>> = (0..expected).map(|_| None).collect();
        for (expected_index, thread) in threads.into_iter().enumerate() {
            match thread.join() {
                Ok((index, vcpu, panic_error)) => {
                    if let Some(slot) = restored.get_mut(index) {
                        *slot = Some(vcpu);
                    }
                    if let Some(message) = panic_error {
                        if result.is_ok() {
                            result = Err(RhetError::Internal(message));
                        }
                    }
                }
                Err(payload) => {
                    let message = format!(
                        "x86 vCPU{expected_index} thread panicked: {}",
                        panic_payload_message(payload.as_ref())
                    );
                    if result.is_ok() {
                        result = Err(RhetError::Internal(message));
                    }
                }
            }
        }
        self.vcpus = restored.into_iter().flatten().collect();
        if self.vcpus.len() != expected && result.is_ok() {
            result = Err(RhetError::Internal(format!(
                "x86 vCPU threads returned {} of {expected} vCPUs",
                self.vcpus.len()
            )));
        }
        self.halted = shared.halted.load(Ordering::Relaxed);

        let output = shared.host.console_output();
        let final_chunk = (output.len() > written).then(|| output[written..].to_vec());
        if let Some(chunk) = final_chunk {
            written += chunk.len();
            on_output(&chunk);
        }
        self.console_written = written;
        result
    }
}
