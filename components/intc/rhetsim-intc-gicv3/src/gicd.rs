//! GICv3 Distributor (GICD)
//!
//! Memory map (per ARM GICv3 spec, subset):
//!   0x0000  GICD_CTLR        — control (group enables, ARE, E1NWF)
//!   0x0004  GICD_TYPER       — type (IT lines, CPUs)
//!   0x0080  GICD_IGROUPR     — interrupt group (32 bits per word, SPI starting at 32)
//!   0x0100  GICD_ISENABLER   — set-enable (32 bits per word)
//!   0x0180  GICD_ICENABLER   — clear-enable
//!   0x0200  GICD_ISPENDR     — set-pending
//!   0x0280  GICD_ICPENDR     — clear-pending
//!   0x0400  GICD_IPRIORITYR  — priority (1 byte per INTID)
//!   0x0800  GICD_ITARGETSR   — target (1 byte per INTID, GICv2 compat)
//!   0x0C00  GICD_ICFGR       — config (2 bits per INTID)
//!   0x6000  GICD_IROUTER     — affinity routing (8 bytes per SPI, INTID 32+)
//!
//! This distributor handles SPIs (Shared Peripheral Interrupts, INTID 32..1020).
//! SGIs (0..15) and PPIs (16..31) are managed by the Redistributor.

use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::sync::RwLockExt;
use std::sync::RwLock;

/// Maximum number of SPIs (INTIDs 32..1019, matching the 1020 INTID model).
pub const MAX_SPIS: usize = 988;
/// Highest INTID modeled by the distributor.
pub const MAX_INTIDS: usize = 32 + MAX_SPIS;
/// Writable GICD_CTLR bits: EnableGrp0/1NS/1S, ARE_S/NS, DS, E1NWF.
/// Bit 3 is reserved and reads as zero.
const CTLR_WRITABLE: u32 = 0x1 | 0x2 | 0x4 | 0x10 | 0x20 | 0x40 | 0x80;
const CTLR_GROUP_MASK: u32 = 0x7;

pub struct Gicd {
    control: u32,
    num_spis: usize,
    enable: RwLock<Vec<u32>>,  // set-enable bits, indexed by word (INTID/32)
    pending: RwLock<Vec<u32>>, // pending bits
    active: RwLock<Vec<u32>>,  // active bits
    group: RwLock<Vec<u32>>,   // IGROUPR bits (1 = Group 1, 0 = Group 0)
    active_owner: RwLock<Vec<Option<u8>>>, // hart that activated each SPI
    spi_level: RwLock<Vec<bool>>, // level-triggered SPI line state
    priority: RwLock<Vec<u8>>, // per-INTID priority
    target_affinity: RwLock<Vec<u32>>, // IROUTER affinity field per SPI
    routing_mode: RwLock<Vec<bool>>, // IROUTER.IRM per SPI
}

impl Gicd {
    /// Fallible constructor for the factory/config path.
    pub fn try_new(num_spis: usize) -> RhetResult<Self> {
        if num_spis > MAX_SPIS {
            return Err(RhetError::InvalidConfig(format!(
                "GICv3 num_spis {num_spis} is outside 0..={MAX_SPIS}"
            )));
        }
        Ok(Self::build(num_spis))
    }

    /// Compatibility constructor: invalid counts are clamped instead of
    /// asserting; validated construction goes through [`Gicd::try_new`].
    pub fn new(num_spis: usize) -> Self {
        Self::build(num_spis.min(MAX_SPIS))
    }

    fn build(num_spis: usize) -> Self {
        let total = 32 + num_spis; // SGI/PPI (0..31) + SPIs
        let words = total.div_ceil(32);
        Self {
            control: 0,
            num_spis,
            enable: RwLock::new(vec![0u32; words]),
            pending: RwLock::new(vec![0u32; words]),
            active: RwLock::new(vec![0u32; words]),
            group: RwLock::new(vec![0u32; words]),
            active_owner: RwLock::new(vec![None; num_spis]),
            spi_level: RwLock::new(vec![false; num_spis]),
            priority: RwLock::new(vec![0xFFu8; total]),
            target_affinity: RwLock::new(vec![0u32; num_spis]),
            routing_mode: RwLock::new(vec![false; num_spis]),
        }
    }

    pub fn num_intids(&self) -> usize {
        32 + self.num_spis
    }
    pub fn is_enabled(&self) -> bool {
        self.control & CTLR_GROUP_MASK != 0
    }

    pub fn set_enabled(&mut self, en: bool) {
        if en {
            self.control |= 1;
        } else {
            self.control &= !CTLR_GROUP_MASK;
        }
    }

    /// Group 0 delivery enabled (GICD_CTLR.EnableGrp0).
    pub fn group0_enabled(&self) -> bool {
        self.control & 1 != 0
    }

    /// Group 1 delivery enabled (GICD_CTLR.EnableGrp1NS or EnableGrp1S).
    pub fn group1_enabled(&self) -> bool {
        self.control & 0x6 != 0
    }

    pub fn control(&self) -> u32 {
        self.control
    }

    pub fn set_control(&mut self, val: u32) {
        self.control = val & CTLR_WRITABLE;
    }

    pub fn set_spi_enable(&self, intid: usize, en: bool) {
        if intid < 32 || intid >= self.num_intids() {
            return;
        }
        let word = intid / 32;
        let bit = intid % 32;
        let mut v = self.enable.write_or_recover();
        if en {
            v[word] |= 1 << bit;
        } else {
            v[word] &= !(1 << bit);
        }
    }

    pub fn is_spi_enabled(&self, intid: usize) -> bool {
        if intid < 32 || intid >= self.num_intids() {
            return false;
        }
        let word = intid / 32;
        let bit = intid % 32;
        (self.enable.read_or_recover()[word] >> bit) & 1 != 0
    }

    /// Program GICD_IGROUPR for SPI `intid` (true = Group 1).
    pub fn set_spi_group(&self, intid: usize, group1: bool) {
        if intid < 32 || intid >= self.num_intids() {
            return;
        }
        let word = intid / 32;
        let bit = intid % 32;
        let mut v = self.group.write_or_recover();
        if group1 {
            v[word] |= 1 << bit;
        } else {
            v[word] &= !(1 << bit);
        }
    }

    pub fn is_spi_group1(&self, intid: usize) -> bool {
        if intid < 32 || intid >= self.num_intids() {
            return false;
        }
        let word = intid / 32;
        let bit = intid % 32;
        (self.group.read_or_recover()[word] >> bit) & 1 != 0
    }

    fn group_valid_mask(&self, word: usize) -> u32 {
        let mut mask = 0u32;
        for bit in 0..32 {
            let intid = word * 32 + bit;
            if (32..self.num_intids()).contains(&intid) {
                mask |= 1 << bit;
            }
        }
        mask
    }

    pub fn set_spi_pending(&self, intid: usize, pend: bool) {
        if intid < 32 || intid >= self.num_intids() {
            return;
        }
        let word = intid / 32;
        let bit = intid % 32;
        let mut v = self.pending.write_or_recover();
        if pend {
            v[word] |= 1 << bit;
        } else {
            v[word] &= !(1 << bit);
        }
    }

    pub fn is_spi_pending(&self, intid: usize) -> bool {
        if intid < 32 || intid >= self.num_intids() {
            return false;
        }
        let word = intid / 32;
        let bit = intid % 32;
        (self.pending.read_or_recover()[word] >> bit) & 1 != 0
    }

    pub fn set_spi_active(&self, intid: usize, act: bool) {
        if intid < 32 || intid >= self.num_intids() {
            return;
        }
        let word = intid / 32;
        let bit = intid % 32;
        {
            let mut v = self.active.write_or_recover();
            if act {
                v[word] |= 1 << bit;
            } else {
                v[word] &= !(1 << bit);
            }
        }
        if !act {
            self.active_owner.write_or_recover()[intid - 32] = None;
        }
    }

    pub fn is_spi_active(&self, intid: usize) -> bool {
        if intid < 32 || intid >= self.num_intids() {
            return false;
        }
        let word = intid / 32;
        let bit = intid % 32;
        (self.active.read_or_recover()[word] >> bit) & 1 != 0
    }

    /// Mark SPI `intid` active and record `cpu` as its owner.
    pub fn activate_spi(&self, intid: usize, cpu: u8) {
        if intid < 32 || intid >= self.num_intids() {
            return;
        }
        self.set_spi_active(intid, true);
        self.active_owner.write_or_recover()[intid - 32] = Some(cpu);
    }

    /// Deactivate SPI `intid` only when it is active and was acknowledged by
    /// `cpu`. Returns whether deactivation happened.
    pub fn deactivate_spi(&self, intid: usize, cpu: u8) -> bool {
        if intid < 32 || intid >= self.num_intids() {
            return false;
        }
        let idx = intid - 32;
        let mut owner = self.active_owner.write_or_recover();
        if owner[idx] != Some(cpu) {
            return false;
        }
        let mut active = self.active.write_or_recover();
        let word = intid / 32;
        let bit = intid % 32;
        if active[word] & (1 << bit) == 0 {
            return false;
        }
        active[word] &= !(1 << bit);
        owner[idx] = None;
        true
    }

    /// Track the physical line level of a level-sensitive SPI so EOI can
    /// re-pend it while the source is still asserted.
    pub fn set_spi_level(&self, intid: usize, asserted: bool) {
        if intid >= 32 && intid < self.num_intids() {
            self.spi_level.write_or_recover()[intid - 32] = asserted;
        }
    }

    pub fn is_spi_level(&self, intid: usize) -> bool {
        if intid < 32 || intid >= self.num_intids() {
            return false;
        }
        self.spi_level.read_or_recover()[intid - 32]
    }

    pub fn set_spi_priority(&self, intid: usize, prio: u8) {
        if intid >= self.num_intids() {
            return;
        }
        self.priority.write_or_recover()[intid] = prio;
    }

    pub fn spi_priority(&self, intid: usize) -> u8 {
        if intid >= self.num_intids() {
            return 0xFF;
        }
        self.priority.read_or_recover()[intid]
    }

    pub fn set_spi_target(&self, intid: usize, cpu: u8) {
        self.set_spi_route(intid, u32::from(cpu), false);
    }

    pub fn spi_target(&self, intid: usize) -> u8 {
        self.spi_route(intid).0 as u8
    }

    /// Program GICD_IROUTER affinity (bits[63:32]) and IRM (bit 31).
    pub fn set_spi_route(&self, intid: usize, affinity: u32, irm: bool) {
        if intid < 32 || intid >= self.num_intids() {
            return;
        }
        let idx = intid - 32;
        self.target_affinity.write_or_recover()[idx] = affinity;
        self.routing_mode.write_or_recover()[idx] = irm;
    }

    pub fn spi_route(&self, intid: usize) -> (u32, bool) {
        if intid < 32 || intid >= self.num_intids() {
            return (0, false);
        }
        let idx = intid - 32;
        (
            self.target_affinity.read_or_recover()[idx],
            self.routing_mode.read_or_recover()[idx],
        )
    }

    /// Find the highest-priority pending+enabled SPI targeted at `cpu`,
    /// honoring the currently enabled groups.
    pub fn highest_pending_spi(&self, cpu: u8) -> Option<(usize, u8)> {
        self.highest_pending_spi_in_group(cpu, self.group0_enabled(), self.group1_enabled())
    }

    /// Find the highest-priority pending+enabled SPI targeted at `cpu` whose
    /// group is enabled.
    pub fn highest_pending_spi_in_group(
        &self,
        cpu: u8,
        allow_group0: bool,
        allow_group1: bool,
    ) -> Option<(usize, u8)> {
        if !self.is_enabled() || (!allow_group0 && !allow_group1) {
            return None;
        }
        let enable = self.enable.read_or_recover();
        let pending = self.pending.read_or_recover();
        let active = self.active.read_or_recover();
        let prio = self.priority.read_or_recover();
        let target = self.target_affinity.read_or_recover();
        let irm = self.routing_mode.read_or_recover();
        let group = self.group.read_or_recover();

        let mut best: Option<(usize, u8)> = None;
        for intid in 32..self.num_intids() {
            let w = intid / 32;
            let b = intid % 32;
            let mask = 1u32 << b;
            if enable[w] & mask == 0 {
                continue;
            }
            if pending[w] & mask == 0 {
                continue;
            }
            if active[w] & mask != 0 {
                continue;
            }
            let is_group1 = group[w] & mask != 0;
            if is_group1 && !allow_group1 {
                continue;
            }
            if !is_group1 && !allow_group0 {
                continue;
            }
            let idx = intid - 32;
            if !irm[idx] && target[idx] != u32::from(cpu) {
                continue;
            }
            let p = prio[intid];
            if best.is_none() || p < best.unwrap().1 {
                best = Some((intid, p));
            }
        }
        best
    }

    pub fn read_reg(&self, offset: u64) -> u64 {
        match offset {
            0x0000 => u64::from(self.control),
            0x0004 => {
                let num_intids = self.num_intids();
                let it_lines = (num_intids.div_ceil(32) - 1) as u64;
                // IDbits is the number of identifier bits minus one.
                let id_bits = (usize::BITS - (num_intids - 1).leading_zeros())
                    .saturating_sub(1)
                    .min(0x1F);
                (it_lines & 0x1F) | (u64::from(id_bits) << 19)
            }
            0xFFE8 => 0x30, // GICD_PIDR2: GICv3 architecture
            o if (0x0080..0x0100).contains(&o) => {
                let word = ((o - 0x0080) / 4) as usize;
                if word == 0 {
                    // GICD_IGROUPR0 (SGI/PPI) is RAZ/WI; GICR owns those bits.
                    0
                } else {
                    self.group
                        .read_or_recover()
                        .get(word)
                        .map_or(0, |value| u64::from(*value))
                }
            }
            o if (0x0100..0x0180).contains(&o) => {
                let word = ((o - 0x0100) / 4) as usize;
                let v = self.enable.read_or_recover();
                if word < v.len() {
                    v[word] as u64
                } else {
                    0
                }
            }
            o if (0x0200..0x0280).contains(&o) => {
                let word = ((o - 0x0200) / 4) as usize;
                let v = self.pending.read_or_recover();
                if word < v.len() {
                    v[word] as u64
                } else {
                    0
                }
            }
            o if (0x0400..0x0800).contains(&o) => {
                let idx = (o - 0x0400) as usize;
                let prio = self.priority.read_or_recover();
                if idx < prio.len() {
                    prio[idx] as u64
                } else {
                    0xFF
                }
            }
            o if (0x6000..0x8000).contains(&o) => {
                let intid = ((o - 0x6000) / 8) as usize;
                if intid >= 32 && intid < self.num_intids() {
                    let (affinity, irm) = self.spi_route(intid);
                    (u64::from(affinity) << 32) | if irm { 1u64 << 31 } else { 0 }
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    pub fn write_reg(&mut self, offset: u64, val: u64) {
        match offset {
            0x0000 => self.set_control(val as u32),
            o if (0x0080..0x0100).contains(&o) => {
                let word = ((o - 0x0080) / 4) as usize;
                if word > 0 {
                    let mask = self.group_valid_mask(word);
                    let mut group = self.group.write_or_recover();
                    if word < group.len() {
                        group[word] = (val as u32) & mask;
                    }
                }
            }
            o if (0x0100..0x0180).contains(&o) => {
                let word = ((o - 0x0100) / 4) as usize;
                let mut v = self.enable.write_or_recover();
                if word < v.len() {
                    v[word] |= val as u32;
                }
            }
            o if (0x0180..0x0200).contains(&o) => {
                let word = ((o - 0x0180) / 4) as usize;
                let mut v = self.enable.write_or_recover();
                if word < v.len() {
                    v[word] &= !(val as u32);
                }
            }
            o if (0x0200..0x0280).contains(&o) => {
                let word = ((o - 0x0200) / 4) as usize;
                let mut v = self.pending.write_or_recover();
                if word < v.len() {
                    v[word] |= val as u32;
                }
            }
            o if (0x0280..0x0300).contains(&o) => {
                let word = ((o - 0x0280) / 4) as usize;
                let mut v = self.pending.write_or_recover();
                if word < v.len() {
                    v[word] &= !(val as u32);
                }
            }
            o if (0x0400..0x0800).contains(&o) => {
                let idx = (o - 0x0400) as usize;
                let mut prio = self.priority.write_or_recover();
                if idx < prio.len() {
                    prio[idx] = val as u8;
                }
            }
            o if (0x6000..0x8000).contains(&o) => {
                let intid = ((o - 0x6000) / 8) as usize;
                if intid >= 32 && intid < self.num_intids() {
                    let idx = intid - 32;
                    self.target_affinity.write_or_recover()[idx] = (val >> 32) as u32;
                    self.routing_mode.write_or_recover()[idx] = val & (1 << 31) != 0;
                }
            }
            _ => {}
        }
    }

    pub fn reset(&mut self) {
        self.control = 0;
        self.enable.write_or_recover().fill(0);
        self.pending.write_or_recover().fill(0);
        self.active.write_or_recover().fill(0);
        self.group.write_or_recover().fill(0);
        self.active_owner.write_or_recover().fill(None);
        self.spi_level.write_or_recover().fill(false);
        self.priority.write_or_recover().fill(0xFF);
        self.target_affinity.write_or_recover().fill(0);
        self.routing_mode.write_or_recover().fill(false);
    }
}
