//! RISC-V CLINT (Core Local Interruptor)
//!
//! Memory map (per-hart, up to 1024 harts):
//!   0x0000 ..= 0x3FFF  msip[hart]      (4 bytes each, bit 0 = MSIP)
//!   0x4000 ..= 0xBFF7  mtimecmp[hart]   (8 bytes each)
//!   0xBFF8 ..= 0xBFFF  mtime            (8 bytes, shared)
//!   0xC000 ..= 0xCFFF  ssip[hart]       (4 bytes each, bit 0 = SSIP)
//!   0xD000 ..          stimecmp[hart]   (8 bytes each, supervisor timer)
//!
//! The sip/stimecmp windows are the SiFive-style supervisor extension that the
//! K230 vendors use from S-mode (the RT-Smart BSP programs stimecmp directly
//! instead of using SBI). Total size: 0xD000 + 8 * harts.

pub mod system_desc;

use rhetsim_kit::behavior::ComponentBehavior;
use rhetsim_kit::diag::trace as trace_cat;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::rhetsim_core::irq::{
    IrqLineDesc, IrqLineId, IrqLineSource, IrqProvider, IrqSink, TimerSource,
};
use rhetsim_kit::sync::{MutexExt, RwLockExt};
use rhetsim_kit::system_desc::SystemDescriptionBehavior;
use rhetsim_kit::unit::{unit_capabilities, Unit, UnitId};
use rhetsim_kit::wake::WakeHook;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

pub const MSIP_BASE: u64 = 0x0000;
pub const MTIMECMP_BASE: u64 = 0x4000;
pub const MTIME_OFFSET: u64 = 0xBFF8;
pub const SSIP_BASE: u64 = 0xC000;
pub const STIMECMP_BASE: u64 = 0xD000;
const MAX_HARTS: usize = 1024;

pub struct Clint {
    id: UnitId,
    base: u64,
    num_harts: usize,
    mtime: Arc<AtomicU64>,
    msip: RwLock<Vec<u32>>,
    mtimecmp: RwLock<Vec<u64>>,
    /// Supervisor software interrupt pending (SiFive `sip` window).
    ssip: RwLock<Vec<u32>>,
    /// Supervisor timer compare (SiFive `stimecmp` window): the K230 vendor
    /// BSP programs this from S-mode instead of using `sbi_set_timer`.
    stimecmp: RwLock<Vec<u64>>,
    /// K230-style local-core view: each core's "hart 0" registers belong to
    /// the accessing core (the two core subsystems have separate hart-id
    /// namespaces and CLINT views).
    local_core_view: AtomicBool,
    wake_hook: Mutex<Option<WakeHook>>,
}

impl Clint {
    /// Fallible constructor for the component factory/config path.
    pub fn try_new(id: &str, num_harts: usize, base: u64) -> RhetResult<Self> {
        if num_harts == 0 || num_harts > MAX_HARTS {
            return Err(RhetError::InvalidConfig(format!(
                "CLINT num_harts {num_harts} is outside 1..={MAX_HARTS}"
            )));
        }
        let size = Self::window_size_for(num_harts);
        if base > u64::MAX - size {
            return Err(RhetError::InvalidConfig(format!(
                "CLINT base {base:#x} overflows the address space"
            )));
        }
        Ok(Self::build(id, num_harts, base))
    }

    /// Compatibility constructor: invalid counts are clamped instead of
    /// asserting; validated construction goes through [`Clint::try_new`].
    pub fn new(id: &str, num_harts: usize, base: u64) -> Self {
        Self::build(id, num_harts.clamp(1, MAX_HARTS), base)
    }

    fn build(id: &str, num_harts: usize, base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            num_harts,
            mtime: Arc::new(AtomicU64::new(0)),
            msip: RwLock::new(vec![0u32; num_harts]),
            mtimecmp: RwLock::new(vec![u64::MAX; num_harts]),
            ssip: RwLock::new(vec![0u32; num_harts]),
            stimecmp: RwLock::new(vec![u64::MAX; num_harts]),
            local_core_view: AtomicBool::new(false),
            wake_hook: Mutex::new(None),
        }
    }

    fn window_size_for(num_harts: usize) -> u64 {
        STIMECMP_BASE + 8 * num_harts as u64
    }

    /// Size of the register window, including the supervisor extension.
    fn window_size(&self) -> u64 {
        Self::window_size_for(self.num_harts)
    }

    /// Shared handle to the CLINT's `mtime` atomic. The MTTCG runtime uses the
    /// same atomic as its platform clock so `time`, Sstc and MTIP agree.
    pub fn shared_clock(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.mtime)
    }

    /// Enable the K230 per-core local view: accesses from core `i` to the
    /// "hart 0" register window are routed to hart `i`'s registers.
    pub fn set_local_core_view(&self, enabled: bool) {
        self.local_core_view.store(enabled, Ordering::Relaxed);
    }

    /// Translate a guest offset for the accessing core. Only the local
    /// "hart 0" windows are remapped; other harts pass through.
    fn local_offset(&self, offset: u64, initiator: u32) -> u64 {
        let hart = initiator as usize;
        if !self.local_core_view.load(Ordering::Relaxed) || initiator == 0 || hart >= self.num_harts
        {
            return offset;
        }
        if (MSIP_BASE..MTIMECMP_BASE).contains(&offset) && offset / 4 == 0 {
            return offset + 4 * hart as u64;
        }
        if (MTIMECMP_BASE..MTIME_OFFSET).contains(&offset) && (offset - MTIMECMP_BASE) / 8 == 0 {
            return offset + 8 * hart as u64;
        }
        if (SSIP_BASE..SSIP_BASE + 4).contains(&offset) {
            return offset + 4 * hart as u64;
        }
        if (STIMECMP_BASE..STIMECMP_BASE + 8).contains(&offset) {
            return offset + 8 * hart as u64;
        }
        offset
    }

    /// Install (or clear) the MTTCG wake hint. Unset in the default runtime.
    pub fn set_wake_hook(&self, hook: Option<WakeHook>) {
        let mut slot = self.wake_hook.lock_or_recover();
        *slot = hook;
    }

    fn notify_wake(&self) {
        let hook = {
            let slot = self.wake_hook.lock_or_recover();
            slot.clone()
        };
        if let Some(hook) = hook {
            hook();
        }
    }

    pub fn tick(&self, delta: u64) {
        self.mtime.fetch_add(delta, Ordering::Relaxed);
    }

    pub fn mtime(&self) -> u64 {
        self.mtime.load(Ordering::Relaxed)
    }

    /// Clear all CLINT state using interior mutability (used by wrappers that
    /// share an `Arc<Clint>`).
    pub fn reset_state(&self) -> RhetResult<()> {
        self.mtime.store(0, Ordering::Relaxed);
        let mut msip = self.msip.write_or_recover();
        msip.fill(0);
        let mut mtimecmp = self.mtimecmp.write_or_recover();
        mtimecmp.fill(u64::MAX);
        let mut ssip = self.ssip.write_or_recover();
        ssip.fill(0);
        let mut stimecmp = self.stimecmp.write_or_recover();
        stimecmp.fill(u64::MAX);
        Ok(())
    }

    /// Number of harts this CLINT exposes.
    pub fn num_harts(&self) -> usize {
        self.num_harts
    }

    pub fn mtimecmp(&self, hart: usize) -> u64 {
        if hart >= self.num_harts {
            return u64::MAX;
        }
        self.mtimecmp.read_or_recover()[hart]
    }

    pub fn stimecmp(&self, hart: usize) -> u64 {
        if hart >= self.num_harts {
            return u64::MAX;
        }
        self.stimecmp.read_or_recover()[hart]
    }

    pub fn timer_pending(&self, hart: usize) -> bool {
        if hart >= self.num_harts {
            return false;
        }
        let mtime = self.mtime.load(Ordering::Relaxed);
        let mtimecmp = self.mtimecmp.read_or_recover();
        mtime >= mtimecmp[hart]
    }

    pub fn sw_pending(&self, hart: usize) -> bool {
        if hart >= self.num_harts {
            return false;
        }
        let msip = self.msip.read_or_recover();
        msip[hart] & 1 != 0
    }

    /// Supervisor timer interrupt pending (SiFive `stimecmp` window).
    pub fn stimer_pending(&self, hart: usize) -> bool {
        if hart >= self.num_harts {
            return false;
        }
        let mtime = self.mtime.load(Ordering::Relaxed);
        let stimecmp = self.stimecmp.read_or_recover();
        mtime >= stimecmp[hart]
    }

    /// Supervisor software interrupt pending (SiFive `sip` window).
    pub fn ssoft_pending(&self, hart: usize) -> bool {
        if hart >= self.num_harts {
            return false;
        }
        let ssip = self.ssip.read_or_recover();
        ssip[hart] & 1 != 0
    }
}

/// Which CLINT interrupt output a line carries.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClintLineKind {
    MachineTimer,
    MachineSoft,
    SupervisorTimer,
    SupervisorSoft,
}

/// CLINT 的 timer/software 输出线，可由 RISC-V CPU 轮询同步到 mip。
pub struct ClintLine {
    clint: Arc<Clint>,
    hart: usize,
    kind: ClintLineKind,
}

impl ClintLine {
    pub fn new(clint: Arc<Clint>, hart: usize, timer: bool) -> Self {
        let kind = if timer {
            ClintLineKind::MachineTimer
        } else {
            ClintLineKind::MachineSoft
        };
        Self { clint, hart, kind }
    }

    /// Supervisor timer line (`mip.STIP`) driven by the `stimecmp` window.
    pub fn new_supervisor_timer(clint: Arc<Clint>, hart: usize) -> Self {
        Self {
            clint,
            hart,
            kind: ClintLineKind::SupervisorTimer,
        }
    }

    /// Supervisor software line (`mip.SSIP`) driven by the `sip` window.
    pub fn new_supervisor_soft(clint: Arc<Clint>, hart: usize) -> Self {
        Self {
            clint,
            hart,
            kind: ClintLineKind::SupervisorSoft,
        }
    }
}

impl IrqLineSource for ClintLine {
    fn is_asserted(&self) -> bool {
        match self.kind {
            ClintLineKind::MachineTimer => self.clint.timer_pending(self.hart),
            ClintLineKind::MachineSoft => self.clint.sw_pending(self.hart),
            ClintLineKind::SupervisorTimer => self.clint.stimer_pending(self.hart),
            ClintLineKind::SupervisorSoft => self.clint.ssoft_pending(self.hart),
        }
    }
}

impl Unit for Clint {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-intc-clint"
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.reset_state()
    }
}

unit_capabilities! {
    Clint {
        mem_target: |this| {
            Some(this)
        },
    }
}

impl MemTarget for Clint {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }
    fn size(&self) -> u64 {
        self.window_size()
    }

    fn read_from(&self, offset: u64, size: MemAccessSize, initiator: u32) -> RhetResult<u64> {
        self.read(self.local_offset(offset, initiator), size)
    }

    fn write_from(
        &self,
        offset: u64,
        size: MemAccessSize,
        val: u64,
        initiator: u32,
    ) -> RhetResult<()> {
        self.write(self.local_offset(offset, initiator), size, val)
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        if (MTIME_OFFSET..MTIME_OFFSET + 8).contains(&offset) {
            let mtime = self.mtime.load(Ordering::Relaxed);
            let byte_off = (offset - MTIME_OFFSET) as usize;
            return Ok(extract_bytes(mtime, byte_off, size));
        }

        if (MTIMECMP_BASE..MTIME_OFFSET).contains(&offset) {
            let rel = offset - MTIMECMP_BASE;
            let hart = (rel / 8) as usize;
            if hart < self.num_harts {
                let mtimecmp = self.mtimecmp.read_or_recover();
                let byte_off = (rel % 8) as usize;
                return Ok(extract_bytes(mtimecmp[hart], byte_off, size));
            }
        }

        if (MSIP_BASE..MTIMECMP_BASE).contains(&offset) {
            let rel = offset - MSIP_BASE;
            let hart = (rel / 4) as usize;
            if hart < self.num_harts {
                let msip = self.msip.read_or_recover();
                let byte_off = (rel % 4) as usize;
                return Ok(extract_bytes(msip[hart] as u64, byte_off, size));
            }
        }

        if (SSIP_BASE..STIMECMP_BASE).contains(&offset) {
            let rel = offset - SSIP_BASE;
            let hart = (rel / 4) as usize;
            if hart < self.num_harts {
                let ssip = self.ssip.read_or_recover();
                let byte_off = (rel % 4) as usize;
                return Ok(extract_bytes(ssip[hart] as u64, byte_off, size));
            }
        }

        if (STIMECMP_BASE..self.window_size()).contains(&offset) {
            let rel = offset - STIMECMP_BASE;
            let hart = (rel / 8) as usize;
            if hart < self.num_harts {
                let stimecmp = self.stimecmp.read_or_recover();
                let byte_off = (rel % 8) as usize;
                return Ok(extract_bytes(stimecmp[hart], byte_off, size));
            }
        }

        Ok(0)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        if (MTIME_OFFSET..MTIME_OFFSET + 8).contains(&offset) {
            let byte_off = (offset - MTIME_OFFSET) as usize;
            let mut old = self.mtime.load(Ordering::Relaxed);
            loop {
                let new = deposit_bytes(old, byte_off, size, val);
                match self.mtime.compare_exchange_weak(
                    old,
                    new,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        tracing::trace!(target: trace_cat::CLINT, mtime = new, "write mtime");
                        break;
                    }
                    Err(actual) => old = actual,
                }
            }
            self.notify_wake();
            return Ok(());
        }

        if (MTIMECMP_BASE..MTIME_OFFSET).contains(&offset) {
            let rel = offset - MTIMECMP_BASE;
            let hart = (rel / 8) as usize;
            if hart < self.num_harts {
                let mut mtimecmp = self.mtimecmp.write_or_recover();
                let byte_off = (rel % 8) as usize;
                mtimecmp[hart] = deposit_bytes(mtimecmp[hart], byte_off, size, val);
                tracing::trace!(
                    target: trace_cat::CLINT,
                    hart,
                    mtimecmp = format_args!("0x{:016X}", mtimecmp[hart]),
                    "write mtimecmp"
                );
            }
            self.notify_wake();
            return Ok(());
        }

        if (MSIP_BASE..MTIMECMP_BASE).contains(&offset) {
            let rel = offset - MSIP_BASE;
            let hart = (rel / 4) as usize;
            if hart < self.num_harts {
                let byte_off = (rel % 4) as usize;
                let mut msip = self.msip.write_or_recover();
                let new = deposit_bytes(msip[hart] as u64, byte_off, size, val);
                msip[hart] = (new as u32) & 1;
                tracing::trace!(target: trace_cat::CLINT, hart, msip = msip[hart], "write msip");
            }
            self.notify_wake();
            return Ok(());
        }

        if (SSIP_BASE..STIMECMP_BASE).contains(&offset) {
            let rel = offset - SSIP_BASE;
            let hart = (rel / 4) as usize;
            if hart < self.num_harts {
                let byte_off = (rel % 4) as usize;
                let mut ssip = self.ssip.write_or_recover();
                let new = deposit_bytes(ssip[hart] as u64, byte_off, size, val);
                ssip[hart] = (new as u32) & 1;
                tracing::trace!(target: trace_cat::CLINT, hart, ssip = ssip[hart], "write ssip");
            }
            self.notify_wake();
            return Ok(());
        }

        if (STIMECMP_BASE..self.window_size()).contains(&offset) {
            let rel = offset - STIMECMP_BASE;
            let hart = (rel / 8) as usize;
            if hart < self.num_harts {
                let mut stimecmp = self.stimecmp.write_or_recover();
                let byte_off = (rel % 8) as usize;
                stimecmp[hart] = deposit_bytes(stimecmp[hart], byte_off, size, val);
                tracing::trace!(
                    target: trace_cat::CLINT,
                    hart,
                    stimecmp = format_args!("0x{:016X}", stimecmp[hart]),
                    "write stimecmp"
                );
            }
            self.notify_wake();
            return Ok(());
        }

        Ok(())
    }
}

impl IrqSink for Clint {
    fn raise(&self, irq_num: u32) -> RhetResult<()> {
        let hart = irq_num as usize;
        if hart >= self.num_harts {
            return Err(RhetError::IrqNotFound(format!(
                "hart {} out of range",
                hart
            )));
        }
        {
            let mut msip = self.msip.write_or_recover();
            msip[hart] |= 1;
        }
        tracing::trace!(target: trace_cat::CLINT, hart, "raise msip");
        self.notify_wake();
        Ok(())
    }

    fn lower(&self, irq_num: u32) -> RhetResult<()> {
        let hart = irq_num as usize;
        if hart >= self.num_harts {
            return Err(RhetError::IrqNotFound(format!(
                "hart {} out of range",
                hart
            )));
        }
        {
            let mut msip = self.msip.write_or_recover();
            msip[hart] &= !1;
        }
        tracing::trace!(target: trace_cat::CLINT, hart, "lower msip");
        self.notify_wake();
        Ok(())
    }

    fn irq_count(&self) -> u32 {
        self.num_harts as u32
    }
}

fn extract_bytes(val: u64, byte_off: usize, size: MemAccessSize) -> u64 {
    let shift = byte_off * 8;
    match size {
        MemAccessSize::U8 => (val >> shift) & 0xFF,
        MemAccessSize::U16 => (val >> shift) & 0xFFFF,
        MemAccessSize::U32 => (val >> shift) & 0xFFFF_FFFF,
        MemAccessSize::U64 | MemAccessSize::U128 => val >> shift,
    }
}

fn deposit_bytes(old: u64, byte_off: usize, size: MemAccessSize, val: u64) -> u64 {
    let shift = byte_off * 8;
    let mask: u64 = match size {
        MemAccessSize::U8 => 0xFF << shift,
        MemAccessSize::U16 => 0xFFFF << shift,
        MemAccessSize::U32 => 0xFFFF_FFFF << shift,
        MemAccessSize::U64 | MemAccessSize::U128 => !0u64,
    };
    (old & !mask) | ((val << shift) & mask)
}

/// Catalog-built CLINT unit holding a shared `Arc<Clint>`.
///
/// The wrapper lets the Realizer own the unit while architecture boot code
/// takes the concrete CLINT handle for timer/interrupt-line wiring.
pub struct ClintUnit {
    inner: Arc<Clint>,
}

impl ClintUnit {
    /// Wrap a shared CLINT.
    pub fn new(inner: Arc<Clint>) -> Self {
        Self { inner }
    }

    /// Shared CLINT handle.
    pub fn inner(&self) -> Arc<Clint> {
        Arc::clone(&self.inner)
    }
}

impl Unit for ClintUnit {
    fn id(&self) -> &UnitId {
        self.inner.id()
    }

    fn kind(&self) -> &'static str {
        "rhetsim-intc-clint"
    }

    fn realize(&mut self, _ctx: &mut rhetsim_kit::unit::RealizeCtx) -> RhetResult<()> {
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.inner.reset_state()
    }
}

unit_capabilities! {
    ClintUnit {
        mem_target: |this| {
            Some(this.inner.as_ref() as &dyn MemTarget)
        },
        irq_sink: |this| {
            Some(Arc::clone(&this.inner) as Arc<dyn IrqSink>)
        },
        irq_provider: |this| {
            Some(Arc::new(ClintProvider {
                clint: Arc::clone(&this.inner),
            }))
        },
        timer_source: |this| {
            Some(Arc::new(ClintProvider {
                clint: Arc::clone(&this.inner),
            }))
        },
        shared<Clint>: |this| {
            Some(Arc::clone(&this.inner))
        },
    }
}

/// Per-hart timer/software lines and the shared time source backed by one
/// CLINT, exposed through the foundation contract.
struct ClintProvider {
    clint: Arc<Clint>,
}

/// Line ids agreed between the RISC-V core and the CLINT.
const LINE_TIMER: &str = "timer";
const LINE_SOFT: &str = "soft";
const LINE_SUPERVISOR_SOFT: &str = "supervisor_soft";
const LINE_SUPERVISOR_TIMER: &str = "supervisor_timer";

impl IrqProvider for ClintProvider {
    fn irq_lines(&self) -> &[IrqLineDesc] {
        use std::sync::OnceLock;
        static LINES_CACHED: OnceLock<Vec<IrqLineDesc>> = OnceLock::new();
        LINES_CACHED.get_or_init(|| {
            vec![
                IrqLineDesc {
                    id: IrqLineId(LINE_TIMER.to_string()),
                },
                IrqLineDesc {
                    id: IrqLineId(LINE_SOFT.to_string()),
                },
                IrqLineDesc {
                    id: IrqLineId(LINE_SUPERVISOR_SOFT.to_string()),
                },
                IrqLineDesc {
                    id: IrqLineId(LINE_SUPERVISOR_TIMER.to_string()),
                },
            ]
        })
    }

    fn line(&self, hart: u32, id: &IrqLineId) -> Option<Arc<dyn IrqLineSource>> {
        let hart = hart as usize;
        match id.0.as_str() {
            LINE_TIMER => Some(Arc::new(ClintLine::new(
                Arc::clone(&self.clint),
                hart,
                true,
            ))),
            LINE_SOFT => Some(Arc::new(ClintLine::new(
                Arc::clone(&self.clint),
                hart,
                false,
            ))),
            LINE_SUPERVISOR_SOFT => Some(Arc::new(ClintLine::new_supervisor_soft(
                Arc::clone(&self.clint),
                hart,
            ))),
            LINE_SUPERVISOR_TIMER => Some(Arc::new(ClintLine::new_supervisor_timer(
                Arc::clone(&self.clint),
                hart,
            ))),
            _ => None,
        }
    }
}

impl TimerSource for ClintProvider {
    fn time_ticks(&self) -> u64 {
        self.clint.mtime()
    }

    fn tick(&self, steps: u64) {
        self.clint.tick(steps);
    }

    fn shared_clock(&self) -> Option<Arc<std::sync::atomic::AtomicU64>> {
        Some(self.clint.shared_clock())
    }

    fn hart_deadline(&self, hart: u32, _horizon: u64) -> Option<u64> {
        let hart = hart as usize;
        (hart < self.clint.num_harts()).then(|| self.clint.mtimecmp(hart))
    }

    fn hart_supervisor_deadline(&self, hart: u32, _horizon: u64) -> Option<u64> {
        let hart = hart as usize;
        (hart < self.clint.num_harts()).then(|| self.clint.stimecmp(hart))
    }

    fn set_wake_hook(&self, hook: Option<crate::WakeHook>) {
        self.clint.set_wake_hook(hook);
    }
}

/// Typed manifest configuration for the CLINT.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_clint_config")]
pub struct ClintConfig {
    /// Number of harts served by the CLINT.
    #[serde(default = "default_num_harts")]
    pub num_harts: usize,
    /// CLINT base address.
    #[serde(default = "default_base")]
    pub base: u64,
    /// K230 per-core local M/S view.
    #[serde(default)]
    pub local_core_view: bool,
}

fn default_num_harts() -> usize {
    1
}

fn default_base() -> u64 {
    0x0200_0000
}

fn validate_clint_config(config: &ClintConfig) -> Result<(), String> {
    if config.num_harts == 0 || config.num_harts > MAX_HARTS {
        return Err(format!(
            "CLINT num_harts {} is outside 1..={MAX_HARTS}",
            config.num_harts
        ));
    }
    let size = STIMECMP_BASE + 8 * config.num_harts as u64;
    if config.base > u64::MAX - size {
        return Err(format!(
            "CLINT base {:#x} overflows the address space",
            config.base
        ));
    }
    Ok(())
}

/// Component class metadata and factory for the CLINT.
pub fn clint_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-intc-clint", ComponentCategory::InterruptController)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(
            ComponentBehavior::new().with_system_description(SystemDescriptionBehavior {
                formats: system_desc::behavior_formats(),
                interrupt_spec: None,
            }),
        )
        .unit_caps::<ClintUnit>()
        .roles(&[
            ComponentRole::MmioDevice,
            ComponentRole::TimerSource,
            ComponentRole::IrqProvider,
            ComponentRole::SystemDescriber,
        ])
        .config::<ClintConfig>()
        .system_describer(system_desc::describer)
        .unit_factory(|ctx| {
            let config = ctx.config::<ClintConfig>()?;
            let clint = Arc::new(Clint::try_new(
                ctx.id.as_str(),
                config.num_harts,
                config.base,
            )?);
            clint.set_local_core_view(config.local_core_view);
            Ok(Box::new(ClintUnit::new(clint)))
        })
        .build()
}

rhetsim_kit::register_component!(clint_class, CLINT_CLASS_REGISTRATION);
