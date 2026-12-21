//! KVM vCPU interrupt, LAPIC, reset/mode and bzImage boot setup.

use super::*;

impl KvmCpu {
    fn bsp(&self) -> RhetResult<&VcpuFd> {
        self.vcpus
            .first()
            .ok_or_else(|| RhetError::Internal("x86 VM has no BSP vCPU".into()))
    }

    /// Enable the local APIC through `IA32_APIC_BASE`.
    pub fn enable_lapic(&self) -> RhetResult<()> {
        if !self.irqchip {
            return Err(RhetError::NotSupported("x86 in-kernel irqchip"));
        }
        const IA32_APIC_BASE: u32 = 0x1b;
        // APIC base 0xFEE00000, global enable, BSP.
        const APIC_BASE_ENABLED: u64 = 0xfee0_0900;
        let msrs = Msrs::from_entries(&[kvm_msr_entry {
            index: IA32_APIC_BASE,
            reserved: 0,
            data: APIC_BASE_ENABLED,
        }])
        .map_err(|e| RhetError::Internal(format!("build APIC MSR list: {e}")))?;
        let written = self
            .bsp()?
            .set_msrs(&msrs)
            .map_err(|e| kvm_err("set IA32_APIC_BASE", e))?;
        if written != 1 {
            return Err(RhetError::Internal(format!(
                "KVM wrote {written} of 1 APIC MSR entries"
            )));
        }

        // APICBASE.EN alone is not enough: the LAPIC's SVR software-enable bit
        // (register 0xf0) must be set as well. `kvm_lapic_state.regs` is indexed
        // by the APIC register offset.
        let mut sregs = self
            .bsp()?
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.apic_base = APIC_BASE_ENABLED;
        self.bsp()?
            .set_sregs(&sregs)
            .map_err(|e| kvm_err("set APIC base", e))?;

        let mut lapic = self
            .bsp()?
            .get_lapic()
            .map_err(|e| kvm_err("get LAPIC state", e))?;
        let svr_offset = 0xf0;
        for (i, byte) in 0x1ffu32.to_le_bytes().iter().enumerate() {
            lapic.regs[svr_offset + i] = *byte as i8;
        }
        self.bsp()?
            .set_lapic(&lapic)
            .map_err(|e| kvm_err("set LAPIC state", e))?;
        Ok(())
    }

    /// Inject an interrupt vector through `KVM_SIGNAL_MSI` (LAPIC required).
    pub fn inject_interrupt(&self, vector: u8) -> RhetResult<()> {
        if !self.irqchip {
            return Err(RhetError::NotSupported("x86 in-kernel irqchip"));
        }
        let msi = kvm_msi {
            address_lo: 0xfee0_0000,
            address_hi: 0,
            data: vector as u32,
            flags: 0,
            devid: 0,
            pad: [0; 12],
        };
        let _ret = self
            .vm
            .signal_msi(msi)
            .map_err(|e| kvm_err("signal MSI", e))?;
        // A positive return means the MSI was posted to the LAPIC but not yet
        // injected (KVM asks the caller to retry); the next KVM_RUN delivers
        // it, so there is nothing else to do here.
        Ok(())
    }

    /// Assert or deassert a GSI on the in-kernel interrupt controller.
    pub fn set_irq_line(&self, gsi: u32, level: bool) -> RhetResult<()> {
        if !self.irqchip {
            return Err(RhetError::NotSupported("x86 in-kernel irqchip"));
        }
        self.vm
            .set_irq_line(gsi, level)
            .map_err(|e| kvm_err("set IRQ line", e))
    }

    /// Read a 32-bit LAPIC register by APIC register offset (debug helper).
    pub fn lapic_register(&self, offset: usize) -> RhetResult<u32> {
        if !self.irqchip {
            return Err(RhetError::NotSupported("x86 in-kernel irqchip"));
        }
        let lapic = self
            .bsp()?
            .get_lapic()
            .map_err(|e| kvm_err("get LAPIC state", e))?;
        if offset + 4 > lapic.regs.len() {
            return Err(RhetError::InvalidConfig(format!(
                "LAPIC register offset {offset:#x} is out of range"
            )));
        }
        let mut bytes = [0u8; 4];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = lapic.regs[offset + i] as u8;
        }
        Ok(u32::from_le_bytes(bytes))
    }

    /// Current guest RFLAGS (debug helper).
    pub fn rflags(&self) -> RhetResult<u64> {
        self.bsp()?
            .get_regs()
            .map(|regs| regs.rflags)
            .map_err(|e| kvm_err("get general registers", e))
    }

    /// Current APIC base from the vCPU segment state (debug helper).
    pub fn apic_base(&self) -> RhetResult<u64> {
        self.bsp()?
            .get_sregs()
            .map(|sregs| sregs.apic_base)
            .map_err(|e| kvm_err("get segment registers", e))
    }

    /// Reset every vCPU into its configured mode at `entry` with `stack`.
    pub(super) fn reset_hart(&mut self) -> RhetResult<()> {
        self.halted = false;
        self.budgeted_exec = false;
        self.budget_debt_ns = 0;
        self.paused = false;
        self.exec_exits = 0;
        self.host.reset_console();
        self.console_written = 0;
        self.console_filter = ConsoleFilter::new();
        self.host.reset_shared();
        if self.vcpus.is_empty() {
            return Err(RhetError::Internal("x86 VM has no vCPUs".into()));
        }
        for index in 0..self.vcpus.len() {
            self.reset_vcpu(index)?;
        }
        Ok(())
    }

    /// Reset one vCPU: the BSP enters the configured boot mode; APs are
    /// returned to the architectural wait-for-SIPI state.
    fn reset_vcpu(&self, index: usize) -> RhetResult<()> {
        let vcpu = self
            .vcpus
            .get(index)
            .ok_or_else(|| RhetError::Internal(format!("x86 vCPU{index} is missing")))?;
        if index == 0 {
            if self.firmware_mem.is_some() {
                return self.reset_firmware_vcpu(vcpu);
            }
            return match self.mode {
                CpuMode::Real16 => self.reset_real16_vcpu(vcpu),
                CpuMode::Protected32 => self.reset_protected32_vcpu(vcpu),
                CpuMode::Long64 => self.reset_long64_vcpu(vcpu),
            };
        }
        self.reset_ap_vcpu(vcpu)
    }

    /// Put the vCPU into the architectural x86 reset state.
    ///
    /// Firmware starts in real mode with CS:IP = f000:fff0 and the reset-time
    /// control-register values, not at a flat payload entry.
    fn reset_firmware_vcpu(&self, vcpu: &VcpuFd) -> RhetResult<()> {
        let mut sregs = vcpu
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.cs = kvm_segment {
            base: 0xffff_0000,
            limit: 0xffff,
            selector: 0xf000,
            type_: 0xb,
            present: 1,
            dpl: 0,
            db: 0,
            s: 1,
            l: 0,
            g: 0,
            avl: 0,
            unusable: 0,
            padding: 0,
        };
        sregs.ds = real_mode_segment(0x3);
        sregs.es = real_mode_segment(0x3);
        sregs.fs = real_mode_segment(0x3);
        sregs.gs = real_mode_segment(0x3);
        sregs.ss = real_mode_segment(0x3);
        sregs.cr0 = 0x6000_0010;
        sregs.cr3 = 0;
        sregs.cr4 = 0;
        sregs.efer = 0;
        sregs.cr8 = 0;
        vcpu.set_sregs(&sregs)
            .map_err(|e| kvm_err("set segment registers", e))?;

        let mut regs = vcpu
            .get_regs()
            .map_err(|e| kvm_err("get general registers", e))?;
        regs.rax = 0;
        regs.rbx = 0;
        regs.rcx = 0;
        regs.rdx = 0;
        regs.rsi = 0;
        regs.rdi = 0;
        regs.rbp = 0;
        regs.rsp = 0;
        regs.r8 = 0;
        regs.r9 = 0;
        regs.r10 = 0;
        regs.r11 = 0;
        regs.r12 = 0;
        regs.r13 = 0;
        regs.r14 = 0;
        regs.r15 = 0;
        regs.rip = 0xfff0;
        regs.rflags = 0x2;
        vcpu.set_regs(&regs)
            .map_err(|e| kvm_err("set general registers", e))
    }

    /// Return an AP to the wait-for-SIPI state with reset architectural
    /// registers.
    fn reset_ap_vcpu(&self, vcpu: &VcpuFd) -> RhetResult<()> {
        self.reset_firmware_vcpu(vcpu)?;
        vcpu.set_mp_state(kvm_mp_state {
            mp_state: KVM_MP_STATE_INIT_RECEIVED,
        })
        .map_err(|e| kvm_err("reset AP mp state", e))
    }

    /// Put the vCPU into 16-bit real mode at `entry` with `stack`.
    fn reset_real16_vcpu(&self, vcpu: &VcpuFd) -> RhetResult<()> {
        let mut sregs = vcpu
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.cs = real_mode_segment(0xb);
        sregs.ds = real_mode_segment(0x3);
        sregs.es = real_mode_segment(0x3);
        sregs.fs = real_mode_segment(0x3);
        sregs.gs = real_mode_segment(0x3);
        sregs.ss = real_mode_segment(0x3);
        sregs.cr0 &= !1; // clear CR0.PE
        sregs.cr0 &= !(1 << 31); // clear CR0.PG
        sregs.cr4 = 0;
        sregs.efer = 0;
        sregs.cr3 = 0;
        sregs.cr8 = 0;
        vcpu.set_sregs(&sregs)
            .map_err(|e| kvm_err("set segment registers", e))?;
        self.set_flat_regs_vcpu(vcpu)
    }

    /// Put the vCPU into 32-bit protected mode with flat segments.
    fn reset_protected32_vcpu(&self, vcpu: &VcpuFd) -> RhetResult<()> {
        // GDT: null, 32-bit code (selector 0x08), 32-bit data (selector 0x10).
        let mut gdt = [0u8; 24];
        gdt[8..16].copy_from_slice(&gdt_entry(0x9b, 0xc, 0x000f_ffff).to_le_bytes());
        gdt[16..24].copy_from_slice(&gdt_entry(0x93, 0xc, 0x000f_ffff).to_le_bytes());
        self.mem.write(GDT_ADDR, &gdt)?;

        let mut sregs = vcpu
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.cs = protected_mode_segment(0x8, 0xb);
        sregs.ds = protected_mode_segment(0x10, 0x3);
        sregs.es = protected_mode_segment(0x10, 0x3);
        sregs.fs = protected_mode_segment(0x10, 0x3);
        sregs.gs = protected_mode_segment(0x10, 0x3);
        sregs.ss = protected_mode_segment(0x10, 0x3);
        sregs.gdt.base = GDT_ADDR;
        sregs.gdt.limit = 0x17;
        sregs.cr0 |= 1; // set CR0.PE
        sregs.cr0 &= !(1 << 31); // clear CR0.PG
        sregs.cr4 = 0;
        sregs.efer = 0;
        sregs.cr3 = 0;
        sregs.cr8 = 0;
        vcpu.set_sregs(&sregs)
            .map_err(|e| kvm_err("set segment registers", e))?;
        self.set_flat_regs_vcpu(vcpu)
    }

    /// Put the vCPU into 64-bit long mode with an identity-mapped first GiB.
    fn reset_long64_vcpu(&self, vcpu: &VcpuFd) -> RhetResult<()> {
        let memory_size = self.mem.size() as u64;
        if memory_size > (1 << 30) {
            return Err(RhetError::InvalidConfig(
                "x86 long mode currently identity-maps at most 1 GiB".into(),
            ));
        }
        let table_base = long_mode_reserved_start(self.mem.size());
        if table_base < 4 * PAGE_SIZE as u64 {
            return Err(RhetError::InvalidConfig(format!(
                "guest memory ({memory_size} bytes) is too small for long-mode page tables"
            )));
        }
        let pdpt = table_base + PAGE_SIZE as u64;
        let pd = table_base + 2 * PAGE_SIZE as u64;

        let mut tables = vec![0u8; LONG_MODE_PAGE_TABLES_SIZE as usize];
        let put = |tables: &mut [u8], offset: usize, value: u64| {
            tables[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        };
        // PML4[0] -> PDPT; PDPT[0] -> PD; PD[i] -> i * 2 MiB (2 MiB pages).
        put(&mut tables, 0, pdpt | 0x3);
        put(&mut tables, PAGE_SIZE, pd | 0x3);
        for i in 0..512usize {
            put(
                &mut tables,
                2 * PAGE_SIZE + i * 8,
                (i as u64 * 0x20_0000) | 0x83,
            );
        }
        self.mem.write(table_base, &tables)?;

        // GDT: null, 64-bit code (selector 0x08), 32-bit data (selector 0x10).
        let mut gdt = [0u8; 24];
        gdt[8..16].copy_from_slice(&gdt_entry(0x9b, 0xa, 0x000f_ffff).to_le_bytes());
        gdt[16..24].copy_from_slice(&gdt_entry(0x93, 0xc, 0x000f_ffff).to_le_bytes());
        self.mem.write(GDT_ADDR, &gdt)?;

        let mut sregs = vcpu
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.cs = long_mode_segment(0x8, 0xb, true);
        sregs.ds = long_mode_segment(0x10, 0x3, false);
        sregs.es = long_mode_segment(0x10, 0x3, false);
        sregs.fs = long_mode_segment(0x10, 0x3, false);
        sregs.gs = long_mode_segment(0x10, 0x3, false);
        sregs.ss = long_mode_segment(0x10, 0x3, false);
        sregs.gdt.base = GDT_ADDR;
        sregs.gdt.limit = 0x17;
        sregs.cr3 = table_base;
        sregs.cr4 = 0x20; // CR4.PAE
        sregs.cr0 |= 1; // set CR0.PE
        sregs.cr0 |= 1 << 31; // set CR0.PG
        sregs.efer = 0x100 | 0x400; // EFER.LME | EFER.LMA
        sregs.cr8 = 0;
        vcpu.set_sregs(&sregs)
            .map_err(|e| kvm_err("set segment registers", e))?;
        self.set_flat_regs_vcpu(vcpu)
    }

    fn set_flat_regs_vcpu(&self, vcpu: &VcpuFd) -> RhetResult<()> {
        let mut regs = vcpu
            .get_regs()
            .map_err(|e| kvm_err("get general registers", e))?;
        regs.rip = self.entry;
        regs.rsp = self.stack;
        regs.rflags = 0x2;
        vcpu.set_regs(&regs)
            .map_err(|e| kvm_err("set general registers", e))?;
        Ok(())
    }

    /// Set up the vCPU for the Linux bzImage 32-bit boot protocol.
    ///
    /// The kernel is entered in 32-bit protected mode with paging disabled,
    /// using the protocol-mandated `__BOOT_CS` (0x10) / `__BOOT_DS` (0x18)
    /// selectors, with `%esi` pointing at `boot_params`.
    pub fn boot_bzimage(&mut self, boot_params: u64, entry: u64) -> RhetResult<()> {
        // GDT: null, reserved, 32-bit code (0x10), 32-bit data (0x18).
        let mut gdt = [0u8; 32];
        gdt[16..24].copy_from_slice(&gdt_entry(0x9b, 0xc, 0x000f_ffff).to_le_bytes());
        gdt[24..32].copy_from_slice(&gdt_entry(0x93, 0xc, 0x000f_ffff).to_le_bytes());
        self.mem.write(GDT_ADDR, &gdt)?;

        let mut sregs = self
            .bsp()?
            .get_sregs()
            .map_err(|e| kvm_err("get segment registers", e))?;
        sregs.cs = protected_mode_segment(0x10, 0xb);
        sregs.ds = protected_mode_segment(0x18, 0x3);
        sregs.es = protected_mode_segment(0x18, 0x3);
        sregs.fs = protected_mode_segment(0x18, 0x3);
        sregs.gs = protected_mode_segment(0x18, 0x3);
        sregs.ss = protected_mode_segment(0x18, 0x3);
        sregs.gdt.base = GDT_ADDR;
        sregs.gdt.limit = 0x1f;
        sregs.cr0 |= 1; // set CR0.PE
        sregs.cr0 &= !(1 << 31); // clear CR0.PG
        sregs.cr4 = 0;
        sregs.efer = 0;
        sregs.cr3 = 0;
        sregs.cr8 = 0;
        self.bsp()?
            .set_sregs(&sregs)
            .map_err(|e| kvm_err("set segment registers", e))?;

        let mut regs = self
            .bsp()?
            .get_regs()
            .map_err(|e| kvm_err("get general registers", e))?;
        regs.rip = entry;
        regs.rsi = boot_params;
        regs.rbp = 0;
        regs.rdi = 0;
        regs.rbx = 0;
        regs.rsp = 0;
        regs.rflags = 0x2; // interrupts disabled
        self.bsp()?
            .set_regs(&regs)
            .map_err(|e| kvm_err("set general registers", e))?;

        self.halted = false;
        self.budgeted_exec = true;
        self.budget_debt_ns = 0;
        self.paused = false;
        self.exec_exits = 0;
        self.host.reset_console();
        self.console_written = 0;
        self.console_filter = ConsoleFilter::new();
        self.host.reset_shared();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvm_bindings::KVM_MP_STATE_RUNNABLE;

    #[test]
    fn smp_reset_returns_all_aps_to_wait_for_sipi() {
        if !KvmCpu::available() {
            return;
        }
        let mut cpu =
            KvmCpu::new_with_irqchip_smp("cpu0", 16 * 1024 * 1024, CpuMode::Protected32, 2)
                .expect("create 2-vCPU VM");
        cpu.vcpus[1]
            .set_mp_state(kvm_mp_state {
                mp_state: KVM_MP_STATE_RUNNABLE,
            })
            .expect("make AP runnable");
        cpu.reset_hart().expect("reset SMP VM");
        assert_eq!(
            cpu.vcpus[1].get_mp_state().expect("AP mp state").mp_state,
            KVM_MP_STATE_INIT_RECEIVED
        );
    }

    #[test]
    fn missing_bsp_is_a_controlled_error() {
        if !KvmCpu::available() {
            return;
        }
        let mut cpu = KvmCpu::new("cpu0", 16 * 1024 * 1024).expect("create KVM CPU");
        cpu.vcpus.clear();
        assert!(matches!(cpu.rflags(), Err(RhetError::Internal(_))));
        assert!(matches!(cpu.reset_hart(), Err(RhetError::Internal(_))));
    }
}
