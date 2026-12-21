//! RISC-V interrupt input lines and service wiring.

use crate::cpu::state::RiscvCpu;
use crate::isa::arch::ArchState;
use crate::isa::csr;
use rhetsim_kit::rhetsim_core::irq::{IrqLineId, IrqLineSource, IrqProvider, TimerSource};
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{RealizeCtx, Unit};
use std::sync::Arc;

/// RISC-V 本地中断输入线。
///
/// 这些线由平台层连接到 CLINT/PLIC，CPU 在每次检查中断前轮询并同步到
/// `mip` 对应位。未连接的线保持原有行为（测试里可以直接写 `mip`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiscvIrqLine {
    /// Machine software interrupt (CLINT MSIP)
    MSoft = 0,
    /// Machine timer interrupt (CLINT MTIP)
    MTimer = 1,
    /// Machine external interrupt (PLIC M-mode context)
    MExt = 2,
    /// Supervisor external interrupt (PLIC S-mode context)
    SExt = 3,
    /// Supervisor software interrupt (CLINT `sip` window, K230)
    SSoft = 4,
    /// Supervisor timer interrupt (CLINT `stimecmp` window, K230)
    STimer = 5,
}

pub(crate) const IRQ_LINE_COUNT: usize = 6;

/// Update the platform interrupt lines into `mip` for the given virtual time.
pub(crate) fn sync_irq_lines_state(
    state: &mut ArchState,
    irq_lines: &[Option<Arc<dyn IrqLineSource>>],
    stip_line_owned: &mut bool,
    ssip_line_owned: &mut bool,
    seip_line_owned: &mut bool,
    time: u64,
) {
    let msoft = irq_lines[RiscvIrqLine::MSoft as usize]
        .as_ref()
        .map(|l| l.is_asserted());
    let mtimer = irq_lines[RiscvIrqLine::MTimer as usize]
        .as_ref()
        .map(|l| l.is_asserted());
    let mext = irq_lines[RiscvIrqLine::MExt as usize]
        .as_ref()
        .map(|l| l.is_asserted());
    let sext = irq_lines[RiscvIrqLine::SExt as usize]
        .as_ref()
        .map(|l| l.is_asserted());
    let ssoft = irq_lines[RiscvIrqLine::SSoft as usize]
        .as_ref()
        .map(|l| l.is_asserted());
    let stimer = irq_lines[RiscvIrqLine::STimer as usize]
        .as_ref()
        .map(|l| l.is_asserted());

    apply_mip_bit(&mut state.csr.mip, csr::MIP_MSIP, msoft);
    apply_mip_bit(&mut state.csr.mip, csr::MIP_MTIP, mtimer);
    apply_mip_bit(&mut state.csr.mip, csr::MIP_MEIP, mext);

    // SEIP is shared between the PLIC supervisor external line and M-mode
    // software injection (OpenSBI uses it for SBI external interrupts). Only
    // clear the bit when the line itself raised it, matching STIP/SSIP.
    if let Some(asserted) = sext {
        if asserted {
            state.csr.mip |= csr::MIP_SEIP;
            *seip_line_owned = true;
        } else if *seip_line_owned {
            state.csr.mip &= !csr::MIP_SEIP;
            *seip_line_owned = false;
        }
    }

    // Supervisor lines from the K230 CLINT extension (`sip`/`stimecmp`
    // windows). Unlike the M-mode bits above, these share mip bits with
    // M-mode software latches (OpenSBI injects STIP for SBI timers), so
    // only clear a bit that this line itself raised.
    if let Some(asserted) = ssoft {
        if asserted {
            state.csr.mip |= csr::MIP_SSIP;
            *ssip_line_owned = true;
        } else if *ssip_line_owned {
            state.csr.mip &= !csr::MIP_SSIP;
            *ssip_line_owned = false;
        }
    }

    // Sstc: stimecmp is compared against the time CSR (we model time
    // as insn_count). OpenSBI uses this path when it detects SSTC,
    // instead of programming the CLINT and injecting STIP in software.
    if state.csr.sstc_active {
        let stip = time >= state.csr.stimecmp;
        apply_mip_bit(&mut state.csr.mip, csr::MIP_STIP, Some(stip));
    } else if let Some(asserted) = stimer {
        if asserted {
            state.csr.mip |= csr::MIP_STIP;
            *stip_line_owned = true;
        } else if *stip_line_owned {
            state.csr.mip &= !csr::MIP_STIP;
            *stip_line_owned = false;
        }
    }
}

fn apply_mip_bit(mip: &mut u64, bit: u64, state: Option<bool>) {
    match state {
        Some(true) => *mip |= bit,
        Some(false) => *mip &= !bit,
        None => {}
    }
}

impl RiscvCpu {
    pub fn set_irq_line(&mut self, line: RiscvIrqLine, src: Arc<dyn IrqLineSource>) {
        self.irq_lines[line as usize] = Some(src);
    }

    pub(crate) fn sync_irq_lines(&mut self) {
        let time = self.time();
        sync_irq_lines_state(
            &mut self.arch,
            &self.irq_lines,
            &mut self.stip_line_owned,
            &mut self.ssip_line_owned,
            &mut self.seip_line_owned,
            time,
        );
    }

    /// Wire the per-hart interrupt lines and the shared time source from the
    /// domain's timer/interrupt controllers through the foundation contract.
    ///
    /// The unit being realized is skipped: the realizer already holds its
    /// registry lock while calling `realize`, and `Mutex` is not reentrant.
    pub(crate) fn wire_hart_providers(&mut self, ctx: &RealizeCtx<'_>, hart: u32) {
        let own = ctx.registry.get(self.id());
        // Collect providers and timers in one pass, never locking this unit
        // itself (its lock is held by the realize pass).
        let mut providers: Vec<Arc<dyn IrqProvider>> = Vec::new();
        let mut timers: Vec<Arc<dyn TimerSource>> = Vec::new();
        for unit in ctx.registry.all_units() {
            if own
                .as_ref()
                .is_some_and(|own_arc| Arc::ptr_eq(own_arc, &unit))
            {
                continue;
            }
            let guard = unit.lock_or_recover();
            if let Some(provider) =
                guard.capability_owned::<rhetsim_kit::unit::IrqProviderCapability>()
            {
                providers.push(provider);
            }
            if let Some(timer) =
                guard.capability_owned::<rhetsim_kit::unit::TimerSourceCapability>()
            {
                timers.push(timer);
            }
        }
        providers.extend(ctx.shared_providers.iter().cloned());
        timers.extend(ctx.shared_timers.iter().cloned());

        let line = |providers: &[Arc<dyn IrqProvider>], id: &str| {
            providers
                .iter()
                .find_map(|provider| provider.line(hart, &IrqLineId(id.to_string())))
        };
        // Line names are the private protocol between this core and the
        // CLINT/PLIC-class providers; the platform never interprets them.
        if let Some(source) = line(&providers, "timer") {
            self.set_irq_line(RiscvIrqLine::MTimer, source);
        }
        if let Some(source) = line(&providers, "soft") {
            self.set_irq_line(RiscvIrqLine::MSoft, source);
        }
        if let Some(source) = line(&providers, "external") {
            self.set_irq_line(RiscvIrqLine::MExt, source);
        }
        if let Some(source) = line(&providers, "supervisor_soft") {
            self.set_irq_line(RiscvIrqLine::SSoft, source);
        }
        if let Some(source) = line(&providers, "supervisor_timer") {
            self.set_irq_line(RiscvIrqLine::STimer, source);
        }
        if let Some(source) = line(&providers, "supervisor_external") {
            self.set_irq_line(RiscvIrqLine::SExt, source);
        }
        if let Some(timer) = timers.first() {
            let timer = Arc::clone(timer);
            self.set_time_source(Arc::new(move || timer.time_ticks()));
        }
    }
}
