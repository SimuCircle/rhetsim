//! Host attach services, IRQ sink, RX kick and deadlines for KVM.

use super::smp::{install_stop_signal, StopSignalGuard};
use super::*;
use rhetsim_kit::pio::PioPowerAction;
use rhetsim_kit::sync::{CondvarExt, MutexExt};

/// Host-side RX kick state shared with socket/TAP readers.
pub(crate) struct RxKickerState {
    pending: AtomicBool,
    tids: Mutex<Vec<libc::pthread_t>>,
}

impl RxKickerState {
    pub(super) fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
            tids: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn register(self: &Arc<Self>) -> RxKickGuard {
        // SAFETY: pthread_self has no preconditions.
        let tid = unsafe { libc::pthread_self() };
        {
            let mut tids = self.tids.lock_or_recover();
            tids.push(tid);
        }
        RxKickGuard {
            state: Arc::clone(self),
            tid,
        }
    }

    pub(super) fn take_pending(&self) -> bool {
        self.pending.swap(false, Ordering::SeqCst)
    }
}

impl RxKicker for RxKickerState {
    fn kick(&self) {
        self.pending.store(true, Ordering::SeqCst);
        {
            let tids = self.tids.lock_or_recover();
            for &tid in tids.iter() {
                if tid != 0 {
                    // SAFETY: tid was registered by a live vCPU thread. The
                    // SIGUSR1 handler is a no-op; KVM_RUN returns EINTR.
                    // SAFETY: `tid` is the thread id recorded at register
                    // time; pthread_kill has no further preconditions.
                    unsafe { libc::pthread_kill(tid, libc::SIGUSR1) };
                }
            }
        }
    }
}

pub(super) struct RxKickGuard {
    state: Arc<RxKickerState>,
    tid: libc::pthread_t,
}

impl Drop for RxKickGuard {
    fn drop(&mut self) {
        {
            let mut tids = self.state.tids.lock_or_recover();
            if let Some(position) = tids.iter().position(|&tid| tid == self.tid) {
                tids.swap_remove(position);
            }
        }
    }
}

/// Interval between repeated `SIGUSR1` deliveries while a latched wake request
/// has not yet been acknowledged by the vCPU thread.
pub(super) const WAKE_SIGNAL_RETRY: Duration = Duration::from_micros(100);

/// Latched wake request shared between a vCPU run loop and an asynchronous
/// kick source (a slice deadline checker or the SMP stop path).
///
/// A signal sent by [`request`](Self::request) can be delivered and consumed
/// by the no-op handler after the worker checks the latch but before it enters
/// the `KVM_RUN` ioctl. The request therefore stays level-triggered:
/// [`needs_kick`](Self::needs_kick) remains true until the worker calls
/// [`acknowledge`](Self::acknowledge) after observing the request and leaving
/// the run loop, so the kick source keeps re-delivering `SIGUSR1` until then.
#[derive(Debug, Default)]
pub struct WakeLatch {
    requested: AtomicBool,
    acknowledged: AtomicBool,
}

impl WakeLatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Latch the wake request. Safe to call more than once.
    pub fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
    }

    /// Whether a wake request has been latched.
    pub fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// Mark the worker as having observed the request and left the run loop.
    pub fn acknowledge(&self) {
        self.acknowledged.store(true, Ordering::SeqCst);
    }

    /// Whether the kick source still needs to deliver `SIGUSR1`.
    pub fn needs_kick(&self) -> bool {
        self.is_requested() && !self.acknowledged.load(Ordering::SeqCst)
    }
}

/// Cancels a slice deadline checker before it fires.
pub(super) struct DeadlineChecker {
    cancel: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl DeadlineChecker {
    pub(super) fn arm(deadline: Instant, wake: Arc<WakeLatch>) -> RhetResult<Self> {
        let cancel = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_cancel = Arc::clone(&cancel);
        // SAFETY: pthread_self has no preconditions and identifies the live
        // caller thread that will enter KVM_RUN.
        let target_tid = unsafe { libc::pthread_self() };
        let handle = std::thread::spawn(move || {
            let (lock, condvar) = &*thread_cancel;
            {
                let mut cancelled = lock.lock_or_recover();
                loop {
                    if *cancelled {
                        return;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let remaining = deadline.saturating_duration_since(now);
                    let (next, result) = condvar.wait_timeout_or_recover(cancelled, remaining);
                    cancelled = next;
                    if *cancelled {
                        return;
                    }
                    if result.timed_out() && Instant::now() >= deadline {
                        break;
                    }
                }
            }
            wake.request();
            loop {
                {
                    let cancelled = lock.lock_or_recover();
                    if *cancelled || !wake.needs_kick() {
                        return;
                    }
                }
                // SAFETY: target_tid is the caller thread's live pthread_t;
                // the installed SIGUSR1 handler is a no-op and makes a blocked
                // KVM_RUN return EINTR. Re-delivery closes the race where the
                // signal arrives after the worker's pre-run latch check but
                // before KVM_RUN actually enters the guest.
                // SAFETY: `target_tid` is a registered worker thread id;
                // pthread_kill has no further preconditions.
                unsafe { libc::pthread_kill(target_tid, libc::SIGUSR1) };
                let cancelled = lock.lock_or_recover();
                if *cancelled || !wake.needs_kick() {
                    return;
                }
                let (next, _) = condvar.wait_timeout_or_recover(cancelled, WAKE_SIGNAL_RETRY);
                if *next || !wake.needs_kick() {
                    return;
                }
            }
        });
        Ok(Self {
            cancel,
            handle: Some(handle),
        })
    }
}

impl Drop for DeadlineChecker {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.cancel;
        {
            let mut cancelled = lock.lock_or_recover();
            *cancelled = true;
            condvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub(super) fn slice_expired(deadline: Option<Instant>, wake: Option<&WakeLatch>) -> bool {
    wake.is_some_and(WakeLatch::is_requested)
        || deadline.is_some_and(|deadline| Instant::now() >= deadline)
}

/// MSI-X message injection through `KVM_SIGNAL_MSI`.
struct KvmMsiSender {
    vm: Arc<VmFd>,
}

impl MsiSender for KvmMsiSender {
    fn send_msi(&self, desc: &MsiDesc) -> RhetResult<()> {
        let msi = kvm_msi {
            address_lo: desc.addr as u32,
            address_hi: (desc.addr >> 32) as u32,
            data: desc.data,
            flags: 0,
            devid: 0,
            pad: [0; 12],
        };
        let _ret = self
            .vm
            .signal_msi(msi)
            .map_err(|e| kvm_err("signal MSI-X", e))?;
        Ok(())
    }

    fn set_irq_line(&self, gsi: u32, level: bool) -> RhetResult<()> {
        self.vm
            .set_irq_line(gsi, level)
            .map_err(|e| kvm_err("set IRQ line", e))
    }
}

/// Named virtio-iommu route registered with the host.
#[derive(Clone)]
struct HostIommuRoute {
    program: Arc<dyn IommuProgram>,
    start_bus: u8,
}

/// Shared host attach state exposed to device component units.
pub(crate) struct KvmHostServices {
    pub(crate) vm: Arc<VmFd>,
    pub(crate) mem: Arc<GuestMemory>,
    pub(crate) pci: Arc<Mutex<PciHost>>,
    pub(super) rx: Arc<RxKickerState>,
    pub(crate) irq_sink: Arc<KvmIrqSink>,
    pub(super) stdin_claimed: AtomicBool,
    pub(super) iommu: Mutex<IommuHostRouting>,
    /// Port-mapped I/O bus dispatched by KVM I/O exits.
    pub(super) pio: Arc<PioBus>,
    pub(super) irqchip: bool,
    /// State shared with PM timer / SMI / S5 / reset devices.
    pub(super) shared: Arc<KvmSharedState>,
    /// Primary serial console UART registered by a COM1 unit.
    pub(super) console_uart: Mutex<Option<Arc<Mutex<Serial8250>>>>,
    /// fw_cfg device registered by a FwCfg unit.
    pub(super) fw_cfg: Mutex<Option<Arc<Mutex<FwCfg>>>>,
    /// VM-lifetime ownership of the shared SIGUSR1 stop-handler registration;
    /// dropping the last VM restores the handler that was present before.
    stop_signal: Mutex<Option<StopSignalGuard>>,
}

#[derive(Default)]
pub(super) struct IommuHostRouting {
    /// Named maps keyed by the virtio-iommu unit id.
    named: std::collections::BTreeMap<String, HostIommuRoute>,
    /// BDF of the first attached IOMMU, reported to ACPI VIOT.
    first_iommu_bdf: Option<u16>,
}

/// Interrupt sink view of the in-kernel irqchip.
pub(crate) struct KvmIrqSink {
    vm: Arc<VmFd>,
}

impl IrqSink for KvmIrqSink {
    fn raise(&self, irq_num: u32) -> RhetResult<()> {
        self.vm
            .set_irq_line(irq_num, true)
            .map_err(|e| kvm_err("set IRQ line", e))
    }

    fn lower(&self, irq_num: u32) -> RhetResult<()> {
        self.vm
            .set_irq_line(irq_num, false)
            .map_err(|e| kvm_err("set IRQ line", e))
    }

    fn irq_count(&self) -> u32 {
        256
    }
}

impl KvmHostServices {
    pub(super) fn new(
        vm: Arc<VmFd>,
        mem: Arc<GuestMemory>,
        pci: Arc<Mutex<PciHost>>,
        rx: Arc<RxKickerState>,
        irqchip: bool,
    ) -> Self {
        Self {
            irq_sink: Arc::new(KvmIrqSink {
                vm: Arc::clone(&vm),
            }),
            vm,
            mem,
            pci,
            rx,
            stdin_claimed: AtomicBool::new(false),
            iommu: Mutex::new(IommuHostRouting::default()),
            pio: Arc::new(PioBus::new()),
            irqchip,
            shared: Arc::new(KvmSharedState::new()),
            console_uart: Mutex::new(None),
            fw_cfg: Mutex::new(None),
            stop_signal: Mutex::new(None),
        }
    }

    /// Install (or retain) this VM's SIGUSR1 stop-handler registration.
    pub(super) fn ensure_stop_signal(&self) -> Result<(), String> {
        let mut slot = self.stop_signal.lock_or_recover();
        if slot.is_some() {
            return Ok(());
        }
        *slot = Some(install_stop_signal()?);
        Ok(())
    }

    pub(crate) fn irqchip(&self) -> bool {
        self.irqchip
    }

    pub(crate) fn shared_state(&self) -> Arc<KvmSharedState> {
        Arc::clone(&self.shared)
    }

    pub(crate) fn take_power_request(&self) -> Option<PioPowerAction> {
        self.shared.take_power_request()
    }

    pub(crate) fn set_console_uart(&self, uart: Arc<Mutex<Serial8250>>) {
        {
            let mut slot = self.console_uart.lock_or_recover();
            *slot = Some(uart);
        }
    }

    pub(super) fn console_uart(&self) -> Option<Arc<Mutex<Serial8250>>> {
        self.console_uart.lock_or_recover().as_ref().cloned()
    }

    pub(super) fn console_output(&self) -> Vec<u8> {
        self.console_uart()
            .map(|uart| uart.lock_or_recover().output().to_vec())
            .unwrap_or_default()
    }

    pub(super) fn reset_console(&self) {
        if let Some(uart) = self.console_uart() {
            {
                let mut uart = uart.lock_or_recover();
                uart.reset();
            }
        }
    }

    pub(crate) fn set_fw_cfg(&self, fw_cfg: Arc<Mutex<FwCfg>>) {
        {
            let mut slot = self.fw_cfg.lock_or_recover();
            *slot = Some(fw_cfg);
        }
    }

    pub(super) fn fw_cfg(&self) -> Option<Arc<Mutex<FwCfg>>> {
        self.fw_cfg.lock_or_recover().as_ref().cloned()
    }

    pub(super) fn reset_shared(&self) {
        self.shared.reset();
    }

    pub(super) fn poll_pci_rx(&self) -> RhetResult<()> {
        let mut pci = self.pci.lock_or_recover();
        pci.poll_rx();
        Ok(())
    }

    pub(super) fn viot_iommu_bdf(&self) -> Option<u16> {
        self.iommu.lock_or_recover().first_iommu_bdf
    }

    fn allocate_virtio_slot(
        &self,
        id: &str,
        attach: &VirtioPciAttach,
        require_gsi: bool,
    ) -> RhetResult<((u8, u8, u8), u32)> {
        let bdf = {
            let mut bus = self.pci.lock_or_recover();
            bus.next_bdf().ok_or_else(|| {
                RhetError::InvalidConfig(format!("no free PCIe root port for virtio device '{id}'"))
            })?
        };
        let root_gsi = u32::from(ROOT_PORT_GSI_BASE.wrapping_add(bdf.0.wrapping_sub(1)));
        let gsi = match attach.gsi {
            Some(gsi) => {
                if gsi != root_gsi {
                    return Err(RhetError::InvalidConfig(format!(
                        "virtio device '{id}': IRQ route GSI {gsi} does not match PCIe root port GSI {root_gsi} for bus {}",
                        bdf.0
                    )));
                }
                gsi
            }
            None if !require_gsi => root_gsi,
            None => {
                return Err(RhetError::InvalidConfig(format!(
                    "virtio device '{id}': missing manifest IRQ route to the machine core"
                )))
            }
        };
        u8::try_from(gsi).map_err(|_| {
            RhetError::InvalidConfig(format!("virtio device '{id}': GSI {gsi} exceeds 255"))
        })?;
        Ok((bdf, gsi))
    }

    fn attach_backend(
        &self,
        id: &str,
        backend: Box<dyn VirtioBackend>,
        attach: &VirtioPciAttach,
        require_gsi: bool,
    ) -> RhetResult<VirtioPciAttached> {
        let mut backend = backend;
        let (bdf, gsi) = self.allocate_virtio_slot(id, attach, require_gsi)?;
        let msi: Arc<dyn MsiSender> = Arc::new(KvmMsiSender {
            vm: Arc::clone(&self.vm),
        });
        let routing = self.iommu.lock_or_recover();
        let mem: Arc<dyn GuestMem> = if let Some(iommu_id) = attach.iommu.as_deref() {
            let route = routing.named.get(iommu_id).cloned().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "virtio device '{id}': unknown virtio-iommu unit '{iommu_id}'"
                ))
            })?;
            if bdf.0 < route.start_bus {
                return Err(RhetError::InvalidConfig(format!(
                    "virtio device '{id}': bus {} is outside the VIOT range of virtio-iommu '{iommu_id}' (starting at bus {}); declare the iommu before dependent devices",
                    bdf.0, route.start_bus
                )));
            }
            let identity: Arc<dyn GuestMem> = Arc::new(DmaPortGuestMem::from_host_memory(
                self.mem.clone() as Arc<dyn HostMemory>,
            ));
            backend = Box::new(AccessPlatformBackend::with_identity(backend, identity));
            let endpoint = viot_endpoint(bdf, route.start_bus);
            let dma_port = attach.dma_port.clone().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "virtio device '{id}': iommu '{iommu_id}' requires a boundary DmaPort binding"
                ))
            })?;
            dma_port.set_stream(endpoint).map_err(|fault| {
                RhetError::InvalidConfig(format!(
                    "virtio device '{id}': DMA port '{}': {fault}",
                    dma_port.port_id()
                ))
            })?;
            Arc::new(dma_port)
        } else {
            let memory: Arc<dyn HostMemory> = self.mem.clone();
            Arc::new(DmaPortGuestMem::from_host_memory(memory))
        };
        drop(routing);
        let function = rhetsim_virtio_api::pci_function(bdf, gsi, backend, mem, msi)?;
        let mut bus = self.pci.lock_or_recover();
        bus.add_device(function)?;
        Ok(VirtioPciAttached {
            bus: bdf.0,
            device: bdf.1,
            function: bdf.2,
            gsi,
        })
    }
}

impl PioHost for KvmHostServices {
    fn attach_pio(
        &self,
        base: u16,
        size: u16,
        device: Arc<dyn rhetsim_kit::pio::IoPortDevice>,
    ) -> RhetResult<()> {
        self.pio.attach(base, size, device)
    }

    fn set_irq_line(&self, line: u32, level: bool) -> RhetResult<()> {
        if !self.irqchip {
            return Ok(());
        }
        self.vm
            .set_irq_line(line, level)
            .map_err(|e| kvm_err("set IRQ line", e))
    }

    fn request_power(&self, action: PioPowerAction) -> RhetResult<()> {
        self.shared.request_power(action);
        Ok(())
    }
}

impl VirtioPciHost for KvmHostServices {
    fn prepare_host_io(&self) {
        if let Err(error) = self.ensure_stop_signal() {
            tracing::warn!("x86 KVM: cannot install stop signal handler: {error}");
        }
    }

    fn rx_kicker(&self) -> Arc<dyn RxKicker> {
        Arc::clone(&self.rx) as Arc<dyn RxKicker>
    }

    fn claim_host_stdin(&self) {
        self.stdin_claimed.store(true, Ordering::SeqCst);
    }

    fn attach_virtio_pci(
        &self,
        id: &str,
        backend: Box<dyn VirtioBackend>,
        attach: &VirtioPciAttach,
    ) -> RhetResult<VirtioPciAttached> {
        self.attach_backend(id, backend, attach, true)
    }

    fn attach_virtio_iommu(
        &self,
        id: &str,
        program: Arc<dyn IommuProgram>,
        attach: &VirtioPciAttach,
    ) -> RhetResult<VirtioPciAttached> {
        let (bdf, gsi) = self.allocate_virtio_slot(id, attach, true)?;
        let msi: Arc<dyn MsiSender> = Arc::new(KvmMsiSender {
            vm: Arc::clone(&self.vm),
        });
        let memory: Arc<dyn HostMemory> = self.mem.clone();
        let mem: Arc<dyn GuestMem> = Arc::new(DmaPortGuestMem::from_host_memory(memory));
        let function =
            rhetsim_virtio_api::iommu_function(bdf, gsi, Arc::clone(&program), mem, msi)?;
        {
            let mut bus = self.pci.lock_or_recover();
            bus.add_device(function)?;
        }
        let attached = VirtioPciAttached {
            bus: bdf.0,
            device: bdf.1,
            function: bdf.2,
            gsi,
        };
        let mut routing = self.iommu.lock_or_recover();
        routing.named.insert(
            id.to_string(),
            HostIommuRoute {
                program,
                start_bus: attached.bus.wrapping_add(1),
            },
        );
        if routing.first_iommu_bdf.is_none() {
            routing.first_iommu_bdf = Some(
                (u16::from(attached.bus) << 8)
                    | (u16::from(attached.device) << 3)
                    | u16::from(attached.function),
            );
        }
        Ok(attached)
    }

    fn attach_pcie_endpoint(
        &self,
        id: &str,
        attach: &PcieEndpointAttach,
        build: PcieEndpointBuilder,
    ) -> RhetResult<PcieEndpointAttached> {
        let bdf = {
            let mut bus = self.pci.lock_or_recover();
            bus.next_bdf().ok_or_else(|| {
                RhetError::InvalidConfig(format!("no free PCIe root port for endpoint '{id}'"))
            })?
        };
        let root_gsi = u32::from(ROOT_PORT_GSI_BASE.wrapping_add(bdf.0.wrapping_sub(1)));
        let translation = if let Some(iommu_id) = attach.iommu.as_deref() {
            let routing = self.iommu.lock_or_recover();
            let route = routing.named.get(iommu_id).cloned().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "PCIe endpoint '{id}': unknown virtio-iommu unit '{iommu_id}'"
                ))
            })?;
            if bdf.0 < route.start_bus {
                return Err(RhetError::InvalidConfig(format!(
                    "PCIe endpoint '{id}': bus {} is outside the VIOT range of virtio-iommu '{iommu_id}' (starting at bus {}); declare the iommu before the endpoint",
                    bdf.0, route.start_bus
                )));
            }
            let port = attach.dma_port.clone().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "PCIe endpoint '{id}': iommu '{iommu_id}' requires a boundary DmaPort binding"
                ))
            })?;
            Some(PcieEndpointTranslation {
                program: route.program,
                port,
                range_start_bus: route.start_bus,
            })
        } else {
            None
        };
        let memory: Arc<dyn HostMemory> = self.mem.clone();
        let context = PcieEndpointContext {
            bdf,
            interrupt_line: root_gsi,
            guest_mem: Arc::new(DmaPortGuestMem::from_host_memory(memory)),
            guest_size: self.mem.size() as u64,
            msi: Arc::new(KvmMsiSender {
                vm: Arc::clone(&self.vm),
            }),
            rx_kicker: Arc::clone(&self.rx) as Arc<dyn RxKicker>,
            translation,
        };
        let functions = build(&context)?;
        if functions.is_empty() {
            return Err(RhetError::InvalidConfig(format!(
                "PCIe endpoint '{id}' built no functions"
            )));
        }
        let mut bus = self.pci.lock_or_recover();
        for function in functions {
            bus.add_device(function)?;
        }
        Ok(PcieEndpointAttached {
            bus: bdf.0,
            device: bdf.1,
            function: bdf.2,
            gsi: root_gsi,
        })
    }
}
