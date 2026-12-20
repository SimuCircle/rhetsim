//! GICv3 Composite Unit
//!
//! Memory map (combined GICD + GICR regions):
//!   base + 0x0000_0000  GICD (64 KiB)
//!   base + 0x0001_0000  GICR PE0 RD_base (64 KiB)
//!   base + 0x0002_0000  GICR PE0 SGI_base (64 KiB)
//!   base + 0x0003_0000  GICR PE1 RD_base (64 KiB)
//!   base + 0x0004_0000  GICR PE1 SGI_base (64 KiB)
//!   ... (2 × 64 KiB per PE)
//!
//! Total size: 0x10000 + num_cpus * 0x20000

use crate::gicc::Gicc;
use crate::gicd::{Gicd, MAX_SPIS};
use crate::gicr::Gicr;
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::rhetsim_core::irq::{
    IrqController, IrqLineDesc, IrqLineId, IrqLineSource, IrqProvider, IrqSink, TimerSource,
};
use rhetsim_kit::sync::RwLockExt;
use rhetsim_kit::unit::{Unit, UnitCaps, UnitId};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

pub const GICD_SIZE: u64 = 0x10000;
const GICR_FRAME_SIZE: u64 = 0x20000; // RD_base + SGI_base, each 64 KiB
const LINE_IRQ: &str = "irq";

fn access_bytes(size: MemAccessSize) -> usize {
    match size {
        MemAccessSize::U8 => 1,
        MemAccessSize::U16 => 2,
        MemAccessSize::U32 => 4,
        MemAccessSize::U64 => 8,
        MemAccessSize::U128 => 16,
    }
}

pub struct Gicv3 {
    id: UnitId,
    base: u64,
    num_cpus: usize,
    num_spis: usize,
    pub gicd: Arc<RwLock<Gicd>>,
    pub gicrs: Arc<Vec<Gicr>>,
    pub giccs: Arc<RwLock<Vec<Gicc>>>,
    /// Platform system-counter ticks consumed by the ARM Generic Timer.
    clock: Arc<AtomicU64>,
}

impl Clone for Gicv3 {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            base: self.base,
            num_cpus: self.num_cpus,
            num_spis: self.num_spis,
            gicd: Arc::clone(&self.gicd),
            gicrs: Arc::clone(&self.gicrs),
            giccs: Arc::clone(&self.giccs),
            clock: Arc::clone(&self.clock),
        }
    }
}

impl Gicv3 {
    /// Fallible constructor used by the component factory and config
    /// validation; invalid CPU/SPI counts and base overflow return
    /// `InvalidConfig`.
    pub fn try_new(id: &str, num_cpus: usize, num_spis: usize, base: u64) -> OmniResult<Self> {
        if num_cpus == 0 || num_cpus > 256 {
            return Err(OmniError::InvalidConfig(format!(
                "GICv3 num_cpus {num_cpus} is outside 1..=256"
            )));
        }
        if num_spis > MAX_SPIS {
            return Err(OmniError::InvalidConfig(format!(
                "GICv3 num_irqs {num_spis} is outside 0..={MAX_SPIS}"
            )));
        }
        let size = Self::total_size_for(num_cpus);
        if base > u64::MAX - size {
            return Err(OmniError::InvalidConfig(format!(
                "GICv3 base {base:#x} overflows the address space"
            )));
        }
        Ok(Self::build(id, num_cpus, num_spis, base))
    }

    /// Compatibility constructor: invalid counts are clamped instead of
    /// asserting; validated construction goes through [`Gicv3::try_new`].
    pub fn new(id: &str, num_cpus: usize, num_spis: usize, base: u64) -> Self {
        let num_cpus = num_cpus.clamp(1, 256);
        let num_spis = num_spis.min(MAX_SPIS);
        Self::build(id, num_cpus, num_spis, base)
    }

    fn build(id: &str, num_cpus: usize, num_spis: usize, base: u64) -> Self {
        let gicrs: Vec<Gicr> = (0..num_cpus).map(|i| Gicr::new(i as u8)).collect();
        let giccs: Vec<Gicc> = (0..num_cpus).map(|i| Gicc::new(i as u8)).collect();
        Self {
            id: UnitId::new(id),
            base,
            num_cpus,
            num_spis,
            gicd: Arc::new(RwLock::new(Gicd::new(num_spis))),
            gicrs: Arc::new(gicrs),
            giccs: Arc::new(RwLock::new(giccs)),
            clock: Arc::new(AtomicU64::new(0)),
        }
    }

    fn total_size_for(num_cpus: usize) -> u64 {
        GICD_SIZE + num_cpus as u64 * GICR_FRAME_SIZE
    }

    fn total_size(&self) -> u64 {
        Self::total_size_for(self.num_cpus)
    }

    /// Highest-priority pending interrupt across GICR (SGI/PPI) and GICD
    /// (SPI) for `cpu`. Lower priority value wins; ties go to the lower
    /// INTID. Returns `(intid, priority, is_spi)`.
    fn select_pending(&self, cpu: usize) -> Option<(u32, u8, bool)> {
        if cpu >= self.num_cpus {
            return None;
        }
        let redist = self.gicrs[cpu]
            .highest_pending()
            .map(|(intid, prio)| (intid as u32, prio, false));
        let spi = {
            let gicd = self.gicd.read_or_recover();
            gicd.highest_pending_spi(cpu as u8)
                .map(|(intid, prio)| (intid as u32, prio, true))
        };
        match (redist, spi) {
            (Some(r), Some(s)) => {
                if (r.1, r.0) <= (s.1, s.0) {
                    Some(r)
                } else {
                    Some(s)
                }
            }
            (Some(r), None) => Some(r),
            (None, Some(s)) => Some(s),
            (None, None) => None,
        }
    }

    /// Check if CPU `cpu` has a pending interrupt that should be signaled.
    /// Returns the INTID if an interrupt is pending with priority < PMR.
    pub fn pending_irq(&self, cpu: usize) -> Option<u32> {
        if cpu >= self.num_cpus {
            return None;
        }
        let giccs = self.giccs.read_or_recover();
        if !giccs[cpu].group1_enabled() {
            return None;
        }
        let pmr = giccs[cpu].pmr();
        let (intid, prio, _) = self.select_pending(cpu)?;
        (prio < pmr).then_some(intid)
    }

    /// Acknowledge interrupt (ICC_IAR1 read): returns INTID, marks active, clears pending.
    pub fn acknowledge(&self, cpu: usize) -> u32 {
        if cpu >= self.num_cpus {
            return 1023;
        } // spurious
        let giccs = self.giccs.read_or_recover();
        if !giccs[cpu].group1_enabled() {
            return 1023;
        }
        let pmr = giccs[cpu].pmr();
        drop(giccs);

        let Some((intid, prio, is_spi)) = self.select_pending(cpu) else {
            return 1023;
        };
        if prio >= pmr {
            return 1023;
        }
        let intid = intid as usize;
        if is_spi {
            let gicd = self.gicd.read_or_recover();
            gicd.set_spi_pending(intid, false);
            gicd.set_spi_active(intid, true);
        } else {
            self.gicrs[cpu].set_pending(intid, false);
            self.gicrs[cpu].set_active(intid, true);
        }
        intid as u32
    }

    /// End of interrupt (ICC_EOIR1 write): deactivates the interrupt. A
    /// level-sensitive SPI that is still asserted is re-pended by the gateway.
    pub fn eoi(&self, cpu: usize, intid: u32) {
        let intid = intid as usize;
        if intid < 32 {
            if cpu < self.num_cpus {
                self.gicrs[cpu].set_active(intid, false);
            }
        } else if intid >= 32 && intid < 32 + self.num_spis {
            let gicd = self.gicd.read_or_recover();
            gicd.set_spi_active(intid, false);
            if gicd.is_spi_level(intid) {
                gicd.set_spi_pending(intid, true);
            }
        }
    }

    /// Read ICC system register (called by CPU on MRS).
    /// sysreg encoding: op0=3, op1, CRn, CRm, op2 combined into a 16-bit key.
    pub fn read_icc_reg(&self, cpu: usize, reg: u16) -> u64 {
        if cpu >= self.num_cpus {
            return 0;
        }
        match reg {
            0xC660 => self.acknowledge(cpu) as u64, // ICC_IAR1_EL1
            0xC230 => self.giccs.read_or_recover()[cpu].pmr() as u64, // ICC_PMR_EL1
            0xC663 => self.giccs.read_or_recover()[cpu].bpr() as u64, // ICC_BPR1_EL1
            0xC667 => {
                // ICC_IGRPEN1_EL1
                if self.giccs.read_or_recover()[cpu].group1_enabled() {
                    1
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    /// Write ICC system register (called by CPU on MSR).
    pub fn write_icc_reg(&self, cpu: usize, reg: u16, val: u64) {
        if cpu >= self.num_cpus {
            return;
        }
        match reg {
            0xC230 => self.giccs.write_or_recover()[cpu].set_pmr(val as u8),
            0xC663 => self.giccs.write_or_recover()[cpu].set_bpr(val as u8),
            0xC661 => self.eoi(cpu, val as u32), // ICC_EOIR1_EL1
            0xC667 => {
                // ICC_IGRPEN1_EL1
                self.giccs.write_or_recover()[cpu].set_group1_enabled(val & 1 != 0);
            }
            _ => {}
        }
    }

    pub fn configure_spi(&self, intid: usize, priority: u8, target_cpu: u8) {
        let mut gicd = self.gicd.write_or_recover();
        gicd.set_enabled(true);
        gicd.set_spi_enable(intid, true);
        gicd.set_spi_priority(intid, priority);
        gicd.set_spi_target(intid, target_cpu);
    }

    /// Trigger an SGI to a specific CPU.
    pub fn send_sgi(&self, target_cpu: usize, intid: usize) {
        if target_cpu < self.num_cpus && intid < 16 {
            self.gicrs[target_cpu].set_pending(intid, true);
        }
    }
}

impl Unit for Gicv3 {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "arm-gicv3"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SINK
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self)
    }

    fn as_irq_sink(&self) -> Option<Arc<dyn IrqSink>> {
        Some(Arc::new(self.sink_handle()))
    }

    fn as_irq_provider(&self) -> Option<Arc<dyn IrqProvider>> {
        Some(Arc::new(self.clone()))
    }

    fn as_irq_controller(&self) -> Option<Arc<dyn IrqController>> {
        Some(Arc::new(self.clone()))
    }

    fn as_timer_source(&self) -> Option<Arc<dyn TimerSource>> {
        Some(Arc::new(self.clone()))
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.gicd.write_or_recover().reset();
        for r in self.gicrs.iter() {
            r.reset();
        }
        for c in self.giccs.write_or_recover().iter_mut() {
            c.reset();
        }
        self.clock.store(0, Ordering::Release);
        Ok(())
    }
}

impl TimerSource for Gicv3 {
    fn time_ticks(&self) -> u64 {
        self.clock.load(Ordering::Acquire)
    }

    fn tick(&self, steps: u64) {
        self.clock.fetch_add(steps, Ordering::AcqRel);
    }

    fn shared_clock(&self) -> Option<Arc<AtomicU64>> {
        Some(Arc::clone(&self.clock))
    }
}

/// Per-hart IRQ line backed by the GICv3 pending state.
struct GicIrqLine {
    gic: Gicv3,
    hart: usize,
}

impl IrqLineSource for GicIrqLine {
    fn is_asserted(&self) -> bool {
        self.gic.pending_irq(self.hart).is_some()
    }
}

impl IrqProvider for Gicv3 {
    fn irq_lines(&self) -> &[IrqLineDesc] {
        use std::sync::OnceLock;
        static LINES: OnceLock<Vec<IrqLineDesc>> = OnceLock::new();
        LINES.get_or_init(|| {
            vec![IrqLineDesc {
                id: IrqLineId(LINE_IRQ.to_string()),
            }]
        })
    }

    fn line(&self, hart: u32, id: &IrqLineId) -> Option<Arc<dyn IrqLineSource>> {
        if id.0.as_str() != LINE_IRQ || hart as usize >= self.num_cpus {
            return None;
        }
        Some(Arc::new(GicIrqLine {
            gic: self.clone(),
            hart: hart as usize,
        }))
    }
}

impl IrqController for Gicv3 {
    fn pending_irq(&self, hart: u32) -> Option<u32> {
        Gicv3::pending_irq(self, hart as usize)
    }

    fn acknowledge(&self, hart: u32) -> Option<u32> {
        let intid = Gicv3::acknowledge(self, hart as usize);
        (intid != 1023).then_some(intid)
    }

    fn end_of_interrupt(&self, hart: u32, intid: u32) {
        Gicv3::eoi(self, hart as usize, intid);
    }

    fn priority_mask(&self, hart: u32) -> u8 {
        let hart = hart as usize;
        if hart >= self.num_cpus {
            return 0;
        }
        self.giccs.read_or_recover()[hart].pmr()
    }

    fn set_priority_mask(&self, hart: u32, value: u8) {
        let hart = hart as usize;
        if hart < self.num_cpus {
            self.giccs.write_or_recover()[hart].set_pmr(value);
        }
    }

    fn binary_point(&self, hart: u32) -> u8 {
        let hart = hart as usize;
        if hart >= self.num_cpus {
            return 0;
        }
        self.giccs.read_or_recover()[hart].bpr()
    }

    fn set_binary_point(&self, hart: u32, value: u8) {
        let hart = hart as usize;
        if hart < self.num_cpus {
            self.giccs.write_or_recover()[hart].set_bpr(value);
        }
    }

    fn group_enabled(&self, hart: u32) -> bool {
        let hart = hart as usize;
        hart < self.num_cpus && self.giccs.read_or_recover()[hart].group1_enabled()
    }

    fn set_group_enabled(&self, hart: u32, enabled: bool) {
        let hart = hart as usize;
        if hart < self.num_cpus {
            self.giccs.write_or_recover()[hart].set_group1_enabled(enabled);
        }
    }

    fn set_private_irq(&self, hart: u32, intid: u32, pending: bool) {
        let hart = hart as usize;
        if hart < self.num_cpus && (intid as usize) < 32 {
            self.gicrs[hart].set_pending(intid as usize, pending);
        }
    }

    fn send_private_irq(
        &self,
        source_hart: u32,
        target_affinity: u64,
        broadcast: bool,
        intid: u32,
    ) {
        let intid = intid as usize;
        if intid >= 16 {
            return;
        }
        if broadcast {
            for (index, gicr) in self.gicrs.iter().enumerate() {
                if index as u32 != source_hart {
                    gicr.set_pending(intid, true);
                }
            }
        } else {
            for gicr in self.gicrs.iter() {
                if gicr.affinity() == target_affinity {
                    gicr.set_pending(intid, true);
                }
            }
        }
    }
}

impl MemTarget for Gicv3 {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }
    fn size(&self) -> u64 {
        self.total_size()
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let bytes = access_bytes(size);
        if offset < GICD_SIZE {
            let gicd = self.gicd.read_or_recover();
            if (0x0400..0x0800).contains(&offset) && bytes > 1 {
                let mut value = 0u64;
                for i in 0..bytes {
                    if offset + i as u64 >= 0x0800 {
                        break;
                    }
                    value |= (gicd.read_reg(offset + i as u64) & 0xFF) << (8 * i);
                }
                return Ok(value);
            }
            if (0x6000..0x8000).contains(&offset) {
                let aligned = offset & !7;
                let shift = ((offset - aligned) * 8) as u32;
                let full = gicd.read_reg(aligned);
                let value = match bytes {
                    1 => (full >> shift) & 0xFF,
                    2 => (full >> shift) & 0xFFFF,
                    4 => (full >> shift) & 0xFFFF_FFFF,
                    8 => {
                        if shift == 0 {
                            full
                        } else {
                            full >> shift
                        }
                    }
                    _ => full,
                };
                return Ok(value);
            }
            return Ok(gicd.read_reg(offset));
        }
        let gicr_offset = offset - GICD_SIZE;
        let cpu = (gicr_offset / GICR_FRAME_SIZE) as usize;
        let frame_offset = gicr_offset % GICR_FRAME_SIZE;
        if cpu < self.num_cpus {
            if frame_offset < 0x10000 {
                // RD_base frame
                match frame_offset {
                    0x0008 => {
                        let last = if cpu == self.num_cpus - 1 {
                            1u64 << 4
                        } else {
                            0
                        };
                        let typer = (self.gicrs[cpu].affinity() << 32) | last;
                        if bytes <= 4 {
                            return Ok(typer & 0xFFFF_FFFF);
                        }
                        return Ok(typer);
                    }
                    0x000C => {
                        return Ok((cpu as u64) & 0xFFFF_FFFF);
                    }
                    0x0014 => return Ok(u64::from(self.gicrs[cpu].waker())),
                    0xFFE8 => return Ok(0x30), // GICR_PIDR2: GICv3 architecture
                    _ => return Ok(0),
                }
            } else {
                // SGI_base frame
                let sgi_offset = frame_offset - 0x10000;
                if (0x0400..0x0420).contains(&sgi_offset) && bytes > 1 {
                    let mut value = 0u64;
                    for i in 0..bytes {
                        if sgi_offset + i as u64 >= 0x0420 {
                            break;
                        }
                        value |=
                            (self.gicrs[cpu].read_sgi_reg(sgi_offset + i as u64) & 0xFF) << (8 * i);
                    }
                    return Ok(value);
                }
                return Ok(self.gicrs[cpu].read_sgi_reg(sgi_offset));
            }
        }
        Ok(0)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> OmniResult<()> {
        let bytes = access_bytes(size);
        if offset < GICD_SIZE {
            if (0x0400..0x0800).contains(&offset) && bytes > 1 {
                let mut gicd = self.gicd.write_or_recover();
                for i in 0..bytes {
                    if offset + i as u64 >= 0x0800 {
                        break;
                    }
                    gicd.write_reg(offset + i as u64, (val >> (8 * i)) & 0xFF);
                }
                return Ok(());
            }
            if (0x6000..0x8000).contains(&offset) {
                let aligned = offset & !7;
                let shift = ((offset - aligned) * 8) as u32;
                let mut gicd = self.gicd.write_or_recover();
                let old = gicd.read_reg(aligned);
                let mask: u64 = match bytes {
                    1 => 0xFF,
                    2 => 0xFFFF,
                    4 => 0xFFFF_FFFF,
                    _ => u64::MAX,
                };
                let new = if shift == 0 {
                    (old & !mask) | (val & mask)
                } else if shift < 64 {
                    let mask = mask.checked_shl(shift).unwrap_or(0);
                    (old & !mask) | (val.checked_shl(shift).unwrap_or(0) & mask)
                } else {
                    old
                };
                gicd.write_reg(aligned, new);
                return Ok(());
            }
            self.gicd.write_or_recover().write_reg(offset, val);
            return Ok(());
        }
        let gicr_offset = offset - GICD_SIZE;
        let cpu = (gicr_offset / GICR_FRAME_SIZE) as usize;
        let frame_offset = gicr_offset % GICR_FRAME_SIZE;
        if cpu < self.num_cpus {
            if frame_offset < 0x10000 {
                if frame_offset == 0x0014 {
                    self.gicrs[cpu].set_waker(val as u32);
                }
                return Ok(());
            }
            let sgi_offset = frame_offset - 0x10000;
            if (0x0400..0x0420).contains(&sgi_offset) && bytes > 1 {
                for i in 0..bytes {
                    if sgi_offset + i as u64 >= 0x0420 {
                        break;
                    }
                    self.gicrs[cpu].write_sgi_reg(sgi_offset + i as u64, (val >> (8 * i)) & 0xFF);
                }
                return Ok(());
            }
            self.gicrs[cpu].write_sgi_reg(sgi_offset, val);
        }
        Ok(())
    }
}

impl Gicv3 {
    fn sink_handle(&self) -> GicSink {
        GicSink {
            gicd: Arc::clone(&self.gicd),
            num_spis: self.num_spis,
        }
    }
}

impl IrqSink for Gicv3 {
    fn raise(&self, irq_num: u32) -> OmniResult<()> {
        self.sink_handle().raise(irq_num)
    }

    fn lower(&self, irq_num: u32) -> OmniResult<()> {
        self.sink_handle().lower(irq_num)
    }

    fn pulse(&self, irq_num: u32) -> OmniResult<()> {
        self.sink_handle().pulse(irq_num)
    }

    fn irq_count(&self) -> u32 {
        self.num_spis as u32
    }
}

/// 与 GICv3 共享 distributor 状态的 sink 句柄。
struct GicSink {
    gicd: Arc<RwLock<Gicd>>,
    num_spis: usize,
}

impl GicSink {
    fn validate_intid(&self, irq_num: u32) -> OmniResult<usize> {
        let intid = irq_num as usize;
        if intid < 32 {
            return Err(OmniError::IrqNotFound(format!(
                "INTID {} is SGI/PPI, use send_sgi()",
                intid
            )));
        }
        if intid >= 32 + self.num_spis {
            return Err(OmniError::IrqNotFound(format!(
                "INTID {} out of range",
                intid
            )));
        }
        Ok(intid)
    }
}

impl IrqSink for GicSink {
    fn raise(&self, irq_num: u32) -> OmniResult<()> {
        let intid = self.validate_intid(irq_num)?;
        let gicd = self.gicd.read_or_recover();
        gicd.set_spi_level(intid, true);
        gicd.set_spi_pending(intid, true);
        Ok(())
    }

    fn lower(&self, irq_num: u32) -> OmniResult<()> {
        let intid = self.validate_intid(irq_num)?;
        let gicd = self.gicd.read_or_recover();
        gicd.set_spi_level(intid, false);
        gicd.set_spi_pending(intid, false);
        Ok(())
    }

    fn pulse(&self, irq_num: u32) -> OmniResult<()> {
        let intid = self.validate_intid(irq_num)?;
        // Edge/MSI pulse latches pending without asserting a level.
        self.gicd.read_or_recover().set_spi_pending(intid, true);
        Ok(())
    }

    fn irq_count(&self) -> u32 {
        self.num_spis as u32
    }
}
