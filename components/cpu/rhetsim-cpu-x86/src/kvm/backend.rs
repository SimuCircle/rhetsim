//! Unit and ExecutionBackend implementations for the x86 KVM CPU.

use super::*;

impl Unit for KvmCpu {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-cpu-x86"
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.reset_hart()
    }
}

impl rhetsim_kit::unit::UnitProperties for KvmCpu {
    fn get_property(&self, key: &str) -> Option<String> {
        match key {
            "console" => Some(self.console.to_string()),
            _ => None,
        }
    }

    fn set_property(&mut self, key: &str, value: &str) -> RhetResult<()> {
        match key {
            "console" => {
                let enabled = matches!(value, "1" | "true" | "on" | "yes");
                self.set_console(enabled);
                Ok(())
            }
            _ => Err(RhetError::NotSupported("set_property")),
        }
    }
}

rhetsim_kit::unit::unit_capabilities! {
    KvmCpu {
        irq_sink: |this| {
            Some(Arc::clone(&this.host.irq_sink) as Arc<dyn IrqSink>)
        },
        host_memory: |this| {
            Some(KvmCpu::host_memory(this))
        },
        execution_backend: |this| {
            Some(this)
        },
        properties: |this| {
            Some(this)
        },
        shared<VirtioPciHostHandle>: |this| {
            Some(Arc::new(VirtioPciHostHandle(
                Arc::clone(&this.host) as Arc<dyn VirtioPciHost>,
            )))
        },
    }
}

impl Drop for KvmCpu {
    fn drop(&mut self) {
        self.serial_stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.serial_thread.take() {
            let _ = handle.join();
        }
    }
}

impl ExecutionBackend for KvmCpu {
    fn exec(&mut self, budget_ns: u64) -> RhetResult<u64> {
        if self.halted || self.paused || budget_ns == 0 {
            return Ok(0);
        }
        // A bzImage guest never halts, and an SMP VM needs one host thread per
        // vCPU. Both run for the scheduler's budget and resume on the next
        // call; the vCPU state survives the stop/join cycle. Small scheduler
        // quanta are accumulated so the guest gets uninterrupted slices: the
        // kernel's early timer probing fails if it is stopped every few ms.
        if self.budgeted_exec || self.vcpus.len() > 1 {
            const MIN_SLICE_NS: u64 = 100_000_000;
            const MAX_SLICE_NS: u64 = 1_000_000_000;
            self.budget_debt_ns = self.budget_debt_ns.saturating_add(budget_ns);
            if self.budget_debt_ns < MIN_SLICE_NS {
                return Ok(budget_ns);
            }
            let slice_ns = self.budget_debt_ns.min(MAX_SLICE_NS);
            self.budget_debt_ns -= slice_ns;
            let console = self.console;
            let mut filter = std::mem::take(&mut self.console_filter);
            let result = self.run_smp(Duration::from_nanos(slice_ns), &mut |chunk| {
                if console {
                    let filtered = filter.filter(chunk);
                    let mut stdout = std::io::stdout();
                    let _ = stdout.write_all(&filtered);
                    let _ = stdout.flush();
                }
                true
            });
            self.console_filter = filter;
            result?;
            return Ok(budget_ns);
        }
        // Flat single-vCPU payloads run in a bounded host slice: a deadline
        // checker interrupts a blocked KVM_RUN with SIGUSR1 so exec() honors
        // budget_ns, while the VcpuFd and cumulative exit guard survive.
        if self.vcpus.len() != 1 {
            return Err(RhetError::NotSupported(
                "use run_smp for a multi-vCPU x86 VM",
            ));
        }
        let mut vcpu = self.vcpus.pop().expect("single vCPU");
        let now = Instant::now();
        let deadline = now
            .checked_add(Duration::from_nanos(budget_ns))
            .unwrap_or(now);
        let expired = Arc::new(WakeLatch::new());
        self.host
            .ensure_stop_signal()
            .map_err(RhetError::Internal)?;
        let checker = DeadlineChecker::arm(deadline, Arc::clone(&expired))?;
        let result = self.run_one_inner(&mut vcpu, Some(deadline), Some(&expired));
        drop(checker);
        self.vcpus.push(vcpu);
        result?;
        Ok(budget_ns)
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.reset_hart()
    }

    fn supports_pause(&self) -> bool {
        true
    }

    fn pause(&mut self) -> RhetResult<()> {
        self.paused = true;
        Ok(())
    }

    fn resume(&mut self) -> RhetResult<()> {
        self.paused = false;
        Ok(())
    }

    fn save_state(&self) -> RhetResult<Vec<u8>> {
        Err(RhetError::NotSupported("x86 kvm snapshot"))
    }

    fn load_state(&mut self, _data: &[u8]) -> RhetResult<()> {
        Err(RhetError::NotSupported("x86 kvm snapshot"))
    }

    fn backend_name(&self) -> &'static str {
        "kvm"
    }
}
