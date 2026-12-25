//! KVM run loop, MMIO, console/serial and debug I/O.

use super::*;

impl KvmCpu {
    /// Record and (first few times) log an I/O port access for debugging.
    fn note_io(&self, port: u16, out: bool) {
        if !self.debug_io {
            return;
        }
        let mut ports = self.debug_ports.lock_or_recover();
        let count = ports.entry(port).or_insert(0);
        if *count < 3 {
            tracing::debug!(
                target: "rhetsim::x86",
                port,
                direction = if out { "out" } else { "in" },
                "x86 KVM I/O port"
            );
        }
        *count += 1;
    }

    fn dump_io_ports(&self) {
        if !self.debug_io {
            return;
        }
        let ports = self.debug_ports.lock_or_recover();
        let mut ports: Vec<_> = ports.iter().collect();
        ports.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
        for (port, count) in ports.into_iter().take(12) {
            tracing::debug!(target: "rhetsim::x86", port, count, "x86 KVM I/O count");
        }
    }

    /// Run until the guest halts (or an unsupported exit is encountered).
    ///
    /// Returns the number of KVM exits handled.
    pub fn run(&mut self) -> RhetResult<u64> {
        if self.halted || self.paused {
            return Ok(0);
        }
        if self.vcpus.len() != 1 {
            return Err(RhetError::NotSupported(
                "use run_smp for a multi-vCPU x86 VM",
            ));
        }
        // kvm-ioctls 0.17+ borrows the vCPU mutably for the exit data slices;
        // keep it outside `self` while the loop accesses the rest of the CPU.
        let mut vcpu = self.vcpus.pop().expect("single vCPU");
        let result = self.run_one(&mut vcpu);
        self.vcpus.push(vcpu);
        result
    }

    fn run_one(&mut self, vcpu: &mut VcpuFd) -> RhetResult<u64> {
        self.run_one_inner(vcpu, None, None)
    }

    pub(super) fn run_one_inner(
        &mut self,
        vcpu: &mut VcpuFd,
        deadline: Option<Instant>,
        expired: Option<&WakeLatch>,
    ) -> RhetResult<u64> {
        let _rx_guard = self.rx.register();
        let _ack = SliceAck(expired);
        let mut exits = 0u64;
        loop {
            if slice_expired(deadline, expired) {
                return Ok(exits);
            }
            if self.max_exits != 0 && self.exec_exits >= self.max_exits {
                self.dump_io_ports();
                if self.debug_io {
                    if let Ok(regs) = vcpu.get_regs() {
                        tracing::debug!(target: "rhetsim::x86",
                            "x86 max-exits rip={:#x} rflags={:#x}",
                            regs.rip, regs.rflags
                        );
                        if let Some(fw) = self.firmware_mem.as_ref() {
                            let base = FIRMWARE_TOP - fw.size() as u64;
                            if regs.rip >= base && regs.rip < FIRMWARE_TOP {
                                if let Ok(bytes) = fw.read(regs.rip - base, 16) {
                                    tracing::debug!(target: "rhetsim::x86", "x86 firmware bytes at rip: {bytes:02x?}");
                                }
                            }
                        }
                        let start = regs.rip.saturating_sub(16);
                        if let Ok(bytes) = self.mem.read(start, 48) {
                            tracing::debug!(target: "rhetsim::x86", "x86 DRAM @ {start:#x}: {bytes:02x?}");
                        }
                        tracing::debug!(target: "rhetsim::x86", "x86 rsp={:#x}", regs.rsp);
                        if let Ok(stack) = self.mem.read(regs.rsp, 48) {
                            tracing::debug!(target: "rhetsim::x86", "x86 stack @ {:#x}: {stack:02x?}", regs.rsp);
                            let ret = u64::from_le_bytes(stack[..8].try_into().unwrap_or_default());
                            tracing::debug!(target: "rhetsim::x86", "x86 return address: {ret:#x}");
                            let start = ret.saturating_sub(24);
                            if let Ok(code) = self.mem.read(start, 64) {
                                tracing::debug!(target: "rhetsim::x86", "x86 caller @ {start:#x}: {code:02x?}");
                            }
                        }
                    }
                    if let Ok(sregs) = vcpu.get_sregs() {
                        tracing::debug!(target: "rhetsim::x86",
                            "x86 max-exits cr0={:#x} cr3={:#x} cr4={:#x} efer={:#x} cs={:#x} base={:#x} l={}",
                            sregs.cr0,
                            sregs.cr3,
                            sregs.cr4,
                            sregs.efer,
                            sregs.cs.selector,
                            sregs.cs.base,
                            sregs.cs.l
                        );
                    }
                }
                return Err(RhetError::Timeout(format!(
                    "x86 vCPU exceeded {} exits without halting",
                    self.max_exits
                )));
            }
            if self.rx.take_pending() {
                self.poll_virtio_rx()?;
            }
            vcpu.set_kvm_immediate_exit(0);
            let exit = match vcpu.run() {
                Ok(exit) => exit,
                Err(error) if matches!(error.errno(), libc::EAGAIN | libc::EINTR) => {
                    if self.rx.take_pending() {
                        self.poll_virtio_rx()?;
                    }
                    if slice_expired(deadline, expired) {
                        return Ok(exits);
                    }
                    continue;
                }
                Err(error) => return Err(kvm_err("KVM_RUN", error)),
            };
            self.exec_exits += 1;
            exits += 1;
            match exit {
                VcpuExit::IoOut(port, data) => {
                    self.note_io(port, true);
                    let handled = self.host.pio.write(port, data);
                    if !handled && port == 0x402 {
                        // QEMU debug console used by firmware DEBUG builds.
                        for &byte in data {
                            eprint!("{}", byte as char);
                        }
                    }
                    self.flush_console();
                    if self.host.take_power_request().is_some() {
                        tracing::debug!(
                            target: "rhetsim::x86",
                            port,
                            "x86 guest shutdown requested"
                        );
                        self.halted = true;
                        if self.console {
                            let _ = std::io::stdout().flush();
                        }
                        return Ok(exits);
                    }
                    if self.stop_io_port == Some(port) {
                        return Ok(exits);
                    }
                    if self.io_exit_port == Some(port) {
                        self.halted = true;
                        if self.console {
                            let _ = std::io::stdout().flush();
                        }
                        return Ok(exits);
                    }
                }
                VcpuExit::IoIn(port, data) => {
                    self.note_io(port, false);
                    if !self.host.pio.read(port, data) {
                        data.fill(0);
                    }
                }
                VcpuExit::MmioRead(addr, data) => self.mmio_read(addr, data)?,
                VcpuExit::MmioWrite(addr, data) => self.mmio_write(addr, data)?,
                VcpuExit::Hlt => {
                    self.halted = true;
                    if self.console {
                        let _ = std::io::stdout().flush();
                    }
                    return Ok(exits);
                }
                VcpuExit::Shutdown => {
                    self.halted = true;
                    return Err(RhetError::Internal(
                        "x86 vCPU shutdown (triple fault?)".into(),
                    ));
                }
                VcpuExit::FailEntry(reason, cpu) => {
                    return Err(RhetError::Internal(format!(
                        "x86 vCPU entry failed: reason={reason:#x} cpu={cpu}"
                    )));
                }
                VcpuExit::Intr => {}
                other => {
                    return Err(RhetError::Internal(format!(
                        "unhandled x86 KVM exit: {other:?}"
                    )));
                }
            }
        }
    }

    /// Number of vCPUs in this VM.
    pub fn vcpu_count(&self) -> usize {
        self.vcpus.len()
    }

    /// Guest RAM size in bytes.
    pub fn memory_size(&self) -> usize {
        self.mem.size()
    }

    /// Bytes written to COM1 so far.
    pub fn output(&self) -> Vec<u8> {
        self.host.console_output()
    }

    fn poll_virtio_rx(&self) -> RhetResult<()> {
        self.host.poll_pci_rx()
    }

    fn mmio_read(&self, addr: u64, data: &mut [u8]) -> RhetResult<()> {
        mmio_read(&self.host, &self.bus, addr, data)
    }

    fn mmio_write(&self, addr: u64, data: &[u8]) -> RhetResult<()> {
        mmio_write(&self.host, &self.bus, addr, data)
    }

    /// Whether the guest halted.
    pub fn halted(&self) -> bool {
        self.halted
    }

    /// Override the exit guard (mainly for tests).
    pub fn set_max_exits(&mut self, max_exits: u64) {
        self.max_exits = max_exits;
    }

    /// Feed host stdin into the COM1 receive path (firmware console input).
    ///
    /// This is opt-in because bzImage guests use the virtio-console for
    /// stdin; two readers would split the input stream.
    pub fn spawn_serial_input(&mut self) {
        if self.serial_input {
            return;
        }
        self.serial_input = true;
        let Some(uart) = self.host.console_uart() else {
            return;
        };
        let vm = Arc::clone(&self.vm);
        let stop = Arc::clone(&self.serial_stop);
        self.serial_thread = Some(std::thread::spawn(move || {
            use std::io::Read;
            let mut stdin = std::io::stdin();
            let mut buffer = [0u8; 64];
            loop {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let mut fd = libc::pollfd {
                    fd: libc::STDIN_FILENO,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `fd` is one valid pollfd for the duration of poll;
                // a 50 ms timeout lets the stop latch be observed.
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
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                match stdin.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        let assert = {
                            let mut uart = uart.lock_or_recover();
                            for &byte in &buffer[..count] {
                                uart.push_rx(byte);
                            }
                            uart.irq_asserted()
                        };
                        if assert {
                            let _ = vm.set_irq_line(COM1_IRQ, true);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }));
    }

    /// Mirror COM1 output to stdout as the guest runs.
    pub fn set_console(&mut self, enabled: bool) {
        self.console = enabled;
        if enabled {
            self.console_written = self.host.console_output().len();
        }
    }

    /// Push new UART output to stdout when console mode is enabled.
    fn flush_console(&mut self) {
        if !self.console {
            return;
        }
        let output = self.host.console_output();
        if output.len() > self.console_written {
            let filtered = self.console_filter.filter(&output[self.console_written..]);
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(&filtered);
            let _ = stdout.flush();
            self.console_written = output.len();
        }
    }
}
