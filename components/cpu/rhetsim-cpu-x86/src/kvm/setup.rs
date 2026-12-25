//! KVM CPU construction, firmware loading and device configuration.

use super::*;

struct KvmCpuSetup<'a> {
    id: &'a str,
    memory_size: usize,
    mode: CpuMode,
    with_irqchip: bool,
    with_pit: bool,
    vcpu_count: usize,
    external_pci: Option<Arc<Mutex<PciHost>>>,
    install_defaults: bool,
}

impl KvmCpu {
    /// Whether `/dev/kvm` can be opened on this host.
    pub fn available() -> bool {
        Kvm::new().is_ok()
    }

    /// Create a vCPU with `memory_size` bytes of guest RAM at physical 0,
    /// starting in 16-bit real mode.
    pub fn new(id: &str, memory_size: usize) -> RhetResult<Self> {
        Self::new_inner(id, memory_size, CpuMode::Real16, false, 1)
    }

    /// Create a vCPU with an explicit initial execution mode.
    pub fn new_with_mode(id: &str, memory_size: usize, mode: CpuMode) -> RhetResult<Self> {
        Self::new_inner(id, memory_size, mode, false, 1)
    }

    /// Create a vCPU with an in-kernel irqchip (PIC/IOAPIC/LAPIC).
    ///
    /// Note that with an in-kernel irqchip a guest `hlt` parks in the kernel
    /// until an interrupt arrives instead of returning `KVM_EXIT_HLT`; guests
    /// should terminate through [`set_io_exit_port`](Self::set_io_exit_port)
    /// or a similar side effect.
    pub fn new_with_irqchip(id: &str, memory_size: usize, mode: CpuMode) -> RhetResult<Self> {
        Self::new_inner(id, memory_size, mode, true, 1)
    }

    /// Create an SMP VM with `vcpu_count` vCPUs and an in-kernel irqchip.
    ///
    /// Only the BSP (vCPU 0) is configured for the boot protocol; secondaries
    /// stay in KVM's wait-for-SIPI state until the guest sends INIT/SIPI.
    pub fn new_with_irqchip_smp(
        id: &str,
        memory_size: usize,
        mode: CpuMode,
        vcpu_count: usize,
    ) -> RhetResult<Self> {
        Self::new_inner(id, memory_size, mode, true, vcpu_count)
    }

    /// Create a VM that starts at the architectural x86 reset vector with a
    /// firmware image (for example `OVMF.fd`) mapped just below 4 GiB.
    pub fn new_with_irqchip_firmware(
        id: &str,
        memory_size: usize,
        vcpu_count: usize,
        firmware: &[u8],
    ) -> RhetResult<Self> {
        let mut cpu = Self::new_inner(id, memory_size, CpuMode::Real16, true, vcpu_count)?;
        cpu.load_firmware(firmware)?;
        cpu.enable_fw_cfg(vcpu_count, None)?;
        Ok(cpu)
    }

    /// Host-side view of this VM's guest RAM.
    pub fn host_memory(&self) -> Arc<dyn HostMemory> {
        Arc::clone(&self.mem) as Arc<dyn HostMemory>
    }

    /// Publish the ACPI tables through the QEMU fw_cfg interface.
    ///
    /// OVMF downloads `etc/table-loader` and `etc/acpi/tables`, patches the
    /// relative pointers/checksums and installs the tables, giving Linux the
    /// FADT/DSDT/MADT/MCFG that describe poweroff, reset, SMP and PCIe.
    pub fn enable_fw_cfg(
        &mut self,
        cpu_count: usize,
        viot_iommu_bdf: Option<u16>,
    ) -> RhetResult<()> {
        let windows = self.pci_windows();
        let acpi = crate::acpi::firmware_acpi_with_windows(cpu_count, viot_iommu_bdf, windows)?;
        let fw_cfg = self.host.fw_cfg().ok_or_else(|| {
            RhetError::InvalidConfig(
                "x86 firmware boot requires a rhetsim-x86-fw-cfg unit".to_string(),
            )
        })?;
        let mut fw_cfg = fw_cfg.lock_or_recover();
        *fw_cfg = FwCfg::new();
        fw_cfg.add_file("etc/acpi/tables", acpi.tables);
        fw_cfg.add_file("etc/table-loader", acpi.loader);
        Ok(())
    }

    /// Create a machine-core CPU whose devices are realized as separate units.
    pub(crate) fn new_machine(
        id: &str,
        memory_size: usize,
        mode: CpuMode,
        vcpu_count: usize,
        pci: Arc<Mutex<PciHost>>,
        irqchip: bool,
        pit: bool,
    ) -> RhetResult<Self> {
        Self::new_inner_impl(KvmCpuSetup {
            id,
            memory_size,
            mode,
            with_irqchip: irqchip,
            with_pit: pit,
            vcpu_count,
            external_pci: Some(pci),
            install_defaults: false,
        })
    }

    pub(crate) fn host_services(&self) -> Arc<KvmHostServices> {
        Arc::clone(&self.host)
    }

    fn new_inner(
        id: &str,
        memory_size: usize,
        mode: CpuMode,
        with_irqchip: bool,
        vcpu_count: usize,
    ) -> RhetResult<Self> {
        Self::new_inner_impl(KvmCpuSetup {
            id,
            memory_size,
            mode,
            with_irqchip,
            with_pit: with_irqchip,
            vcpu_count,
            external_pci: None,
            install_defaults: true,
        })
    }

    fn new_inner_impl(setup: KvmCpuSetup<'_>) -> RhetResult<Self> {
        let KvmCpuSetup {
            id,
            memory_size,
            mode,
            with_irqchip,
            with_pit,
            vcpu_count,
            external_pci,
            install_defaults,
        } = setup;
        if vcpu_count == 0 || vcpu_count > 256 {
            return Err(RhetError::InvalidConfig(format!(
                "invalid vCPU count {vcpu_count}"
            )));
        }
        let kvm = Kvm::new().map_err(|e| kvm_err("open /dev/kvm", e))?;
        let vm = Arc::new(kvm.create_vm().map_err(|e| kvm_err("create VM", e))?);
        if kvm.check_extension(Cap::SetTssAddr) {
            vm.set_tss_address(TSS_ADDR)
                .map_err(|e| kvm_err("set TSS address", e))?;
        }
        if kvm.check_extension(Cap::SetIdentityMapAddr) {
            vm.set_identity_map_address(IDENTITY_MAP_ADDR)
                .map_err(|e| kvm_err("set identity-map address", e))?;
        }

        let mem = Arc::new(GuestMemory::new(memory_size)?);
        let region = kvm_userspace_memory_region {
            slot: 0,
            guest_phys_addr: 0,
            memory_size: mem.size() as u64,
            userspace_addr: mem.as_ptr() as u64,
            flags: 0,
        };
        // SAFETY: `userspace_addr`/`memory_size` describe the live, page-aligned
        // buffer owned by `mem`, and slot 0 does not overlap another slot.
        unsafe { vm.set_user_memory_region(region) }
            .map_err(|e| kvm_err("register guest memory", e))?;

        // The in-kernel irqchip must exist before the first vCPU is created.
        // It is opt-in because it changes HLT semantics (the vCPU parks in the
        // kernel waiting for an interrupt instead of exiting to userspace).
        let irqchip = if with_irqchip {
            if !kvm.check_extension(Cap::Irqchip) {
                return Err(RhetError::NotSupported("x86 in-kernel irqchip"));
            }
            vm.create_irq_chip()
                .map_err(|e| kvm_err("create irqchip", e))?;
            true
        } else {
            false
        };

        let pit = if irqchip && with_pit && kvm.check_extension(Cap::Pit2) {
            // The speaker stub makes KVM emulate port 0x61 in sync with PIT
            // channel 2. Linux's TSC calibration polls 0x61 for the channel-2
            // output; without this it spins forever before bringing up APs.
            match vm.create_pit2(kvm_pit_config {
                flags: KVM_PIT_SPEAKER_DUMMY,
                pad: [0; 15],
            }) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(target: "x86-kvm", "KVM_CREATE_PIT2 failed: {error}");
                    false
                }
            }
        } else {
            tracing::warn!(
                target: "x86-kvm",
                "in-kernel PIT unavailable: irqchip={irqchip} with_pit={with_pit} cap_pit2={}",
                kvm.check_extension(Cap::Pit2)
            );
            false
        };

        let cpuid = kvm
            .get_supported_cpuid(KVM_MAX_CPUID_ENTRIES)
            .map_err(|e| kvm_err("get supported CPUID", e))?;
        let mut vcpus = Vec::with_capacity(vcpu_count);
        for index in 0..vcpu_count {
            let vcpu = vm
                .create_vcpu(index as u64)
                .map_err(|e| kvm_err("create vCPU", e))?;
            vcpu.set_cpuid2(&cpuid)
                .map_err(|e| kvm_err("set CPUID", e))?;
            vcpus.push(vcpu);
        }

        let pci = external_pci.unwrap_or_else(|| Arc::new(Mutex::new(PciHost::new())));
        let rx = Arc::new(RxKickerState::new());
        let host = Arc::new(KvmHostServices::new(
            Arc::clone(&vm),
            Arc::clone(&mem),
            pci,
            Arc::clone(&rx),
            irqchip,
        ));
        if install_defaults {
            install_standalone_devices(&host, memory_size);
        }
        let mut cpu = Self {
            id: UnitId::new(id),
            vm,
            vcpus,
            mem,
            firmware_mem: None,
            entry: DEFAULT_ENTRY,
            stack: DEFAULT_STACK,
            halted: false,
            budgeted_exec: false,
            budget_debt_ns: 0,
            paused: false,
            exec_exits: 0,
            console_written: 0,
            console_filter: ConsoleFilter::new(),
            max_exits: MAX_EXITS,
            serial_input: false,
            serial_stop: Arc::new(AtomicBool::new(false)),
            serial_thread: None,
            debug_io: tracing::enabled!(target: "rhetsim::x86", tracing::Level::DEBUG),
            debug_ports: Mutex::new(std::collections::HashMap::new()),
            console: false,
            mode,
            bus: None,
            host,
            rx,
            irqchip,
            pit,
            io_exit_port: None,
            stop_io_port: None,
        };
        cpu.reset_hart()?;
        Ok(cpu)
    }

    /// Load bytes into guest physical memory.
    pub fn load(&mut self, addr: u64, data: &[u8]) -> RhetResult<()> {
        self.mem.write(addr, data)
    }

    /// Map `firmware` as a writable flash region ending at 4 GiB and reset the
    /// BSP to the architectural reset vector.
    ///
    /// Slot 1 backs the image, so OVMF can execute from the high flash window
    /// and persist its variable store; DRAM remains slot 0.
    pub fn load_firmware(&mut self, firmware: &[u8]) -> RhetResult<()> {
        if firmware.is_empty() {
            return Err(RhetError::InvalidConfig("firmware image is empty".into()));
        }
        if self.firmware_mem.is_some() {
            return Err(RhetError::InvalidConfig(
                "firmware is already loaded".into(),
            ));
        }
        if firmware.len() > FIRMWARE_MAX_SIZE {
            return Err(RhetError::InvalidConfig(format!(
            "firmware image is {} bytes; the reset-vector window holds at most {FIRMWARE_MAX_SIZE}",
            firmware.len()
        )));
        }
        let size = firmware.len().max(PAGE_SIZE).div_ceil(PAGE_SIZE) * PAGE_SIZE;
        let base = FIRMWARE_TOP - size as u64;
        let mem = GuestMemory::new(size)?;
        mem.write(0, firmware)?;
        let region = kvm_userspace_memory_region {
            slot: 1,
            guest_phys_addr: base,
            memory_size: size as u64,
            userspace_addr: mem.as_ptr() as u64,
            flags: 0,
        };
        // SAFETY: the region describes the live, page-aligned firmware buffer
        // owned by `mem`, and slot 1 does not overlap DRAM slot 0.
        unsafe { self.vm.set_user_memory_region(region) }
            .map_err(|e| kvm_err("register firmware memory", e))?;
        self.firmware_mem = Some(mem);
        self.reset_hart()
    }

    /// Read bytes from guest physical memory (tests/debugging).
    pub fn read_guest(&self, addr: u64, len: usize) -> RhetResult<Vec<u8>> {
        self.mem.read(addr, len)
    }

    /// Set the real-mode entry and stack pointers and reset the vCPU to them.
    pub fn set_entry(&mut self, entry: u64, stack: u64) -> RhetResult<()> {
        self.entry = entry;
        self.stack = stack;
        self.reset_hart()
    }

    /// Change the initial execution mode and reset the vCPU.
    pub fn set_mode(&mut self, mode: CpuMode) -> RhetResult<()> {
        self.mode = mode;
        self.reset_hart()
    }

    /// Attach the MemBus used to service MMIO exits.
    pub fn set_bus(&mut self, bus: Arc<MemBus>) {
        self.bus = Some(bus);
    }

    /// BDF of the first attached IOMMU for the ACPI VIOT table.
    pub(crate) fn viot_iommu_bdf(&self) -> Option<u16> {
        self.host.viot_iommu_bdf()
    }

    /// PCIe ECAM/MMIO windows of this VM's PCI host bridge.
    pub(crate) fn pci_windows(&self) -> rhetsim_pci::PciHostWindows {
        self.host.pci.lock_or_recover().windows()
    }

    /// Whether a virtio-console unit claimed host stdin.
    pub(crate) fn host_stdin_claimed(&self) -> bool {
        self.host.stdin_claimed.load(Ordering::SeqCst)
    }

    /// Treat a write to `port` as a guest exit (a minimal debug-exit device).
    pub fn set_io_exit_port(&mut self, port: u16) {
        self.io_exit_port = Some(port);
    }

    /// Return from `run` when the guest writes `port`, without halting.
    ///
    /// This gives the caller a synchronization point to inject an interrupt
    /// while the vCPU is outside `KVM_RUN`, then call `run` again.
    pub fn set_stop_io_port(&mut self, port: u16) {
        self.stop_io_port = Some(port);
    }

    /// Whether the in-kernel PIT was created (requires an irqchip).
    pub fn pit_available(&self) -> bool {
        self.pit
    }
}
