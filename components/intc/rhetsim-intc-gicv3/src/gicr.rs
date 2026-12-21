//! GICv3 Redistributor (GICR) — per-CPU
//!
//! Manages SGIs (0..15) and PPIs (16..31) for one PE.
//! Memory-mapped region: two 64KiB frames per PE (RD_base + SGI_base).
//!
//! SGI_base offsets (relative to frame 1):
//!   0x0100  GICR_ISENABLER0  — set-enable for INTIDs 0..31
//!   0x0180  GICR_ICENABLER0  — clear-enable
//!   0x0200  GICR_ISPENDR0    — set-pending
//!   0x0280  GICR_ICPENDR0    — clear-pending
//!   0x0400  GICR_IPRIORITYR  — priority (1 byte per INTID, INTIDs 0..31)

use rhetsim_kit::sync::RwLockExt;
use std::sync::RwLock;

pub struct Gicr {
    cpu_id: u8,
    enable: RwLock<u32>,
    pending: RwLock<u32>,
    active: RwLock<u32>,
    priority: RwLock<[u8; 32]>,
    group: RwLock<u32>,
    waker: RwLock<u32>,
}

impl Gicr {
    pub fn new(cpu_id: u8) -> Self {
        Self {
            cpu_id,
            enable: RwLock::new(0),
            pending: RwLock::new(0),
            active: RwLock::new(0),
            priority: RwLock::new([0xFF; 32]),
            group: RwLock::new(0),
            waker: RwLock::new(0),
        }
    }

    pub fn cpu_id(&self) -> u8 {
        self.cpu_id
    }

    /// Affinity value advertised in this PE's GICR_TYPER.
    pub fn affinity(&self) -> u64 {
        u64::from(self.cpu_id)
    }

    pub fn set_enable(&self, intid: usize, en: bool) {
        if intid >= 32 {
            return;
        }
        let mut v = self.enable.write_or_recover();
        if en {
            *v |= 1 << intid;
        } else {
            *v &= !(1 << intid);
        }
    }

    pub fn is_enabled(&self, intid: usize) -> bool {
        if intid >= 32 {
            return false;
        }
        (*self.enable.read_or_recover() >> intid) & 1 != 0
    }

    pub fn set_pending(&self, intid: usize, pend: bool) {
        if intid >= 32 {
            return;
        }
        let mut v = self.pending.write_or_recover();
        if pend {
            *v |= 1 << intid;
        } else {
            *v &= !(1 << intid);
        }
    }

    pub fn is_pending(&self, intid: usize) -> bool {
        if intid >= 32 {
            return false;
        }
        (*self.pending.read_or_recover() >> intid) & 1 != 0
    }

    pub fn set_active(&self, intid: usize, act: bool) {
        if intid >= 32 {
            return;
        }
        let mut v = self.active.write_or_recover();
        if act {
            *v |= 1 << intid;
        } else {
            *v &= !(1 << intid);
        }
    }

    pub fn is_active(&self, intid: usize) -> bool {
        if intid >= 32 {
            return false;
        }
        (*self.active.read_or_recover() >> intid) & 1 != 0
    }

    pub fn set_priority(&self, intid: usize, prio: u8) {
        if intid >= 32 {
            return;
        }
        self.priority.write_or_recover()[intid] = prio;
    }

    pub fn priority(&self, intid: usize) -> u8 {
        if intid >= 32 {
            return 0xFF;
        }
        self.priority.read_or_recover()[intid]
    }

    /// Find highest-priority pending+enabled SGI/PPI on this PE, ignoring
    /// group enables.
    pub fn highest_pending(&self) -> Option<(usize, u8)> {
        self.highest_pending_in_group(true, true)
    }

    /// Find the highest-priority pending+enabled SGI/PPI whose group is
    /// enabled. IGROUPR0 bit 0 selects Group 0, bit 1 selects Group 1.
    pub fn highest_pending_in_group(
        &self,
        allow_group0: bool,
        allow_group1: bool,
    ) -> Option<(usize, u8)> {
        if !allow_group0 && !allow_group1 {
            return None;
        }
        let enable = *self.enable.read_or_recover();
        let pending = *self.pending.read_or_recover();
        let active = *self.active.read_or_recover();
        let prio = self.priority.read_or_recover();
        let group = *self.group.read_or_recover();
        let allowed =
            (if allow_group0 { !group } else { 0 }) | (if allow_group1 { group } else { 0 });

        let candidates = enable & pending & !active & allowed;
        if candidates == 0 {
            return None;
        }

        let mut best: Option<(usize, u8)> = None;
        for intid in 0..32 {
            if candidates & (1 << intid) == 0 {
                continue;
            }
            let p = prio[intid];
            if best.is_none() || p < best.unwrap().1 {
                best = Some((intid, p));
            }
        }
        best
    }

    /// Read SGI_base register (offset within the SGI frame, i.e., second 64K frame)
    pub fn read_sgi_reg(&self, offset: u64) -> u64 {
        match offset {
            0x0080 => *self.group.read_or_recover() as u64,
            0x0100 => *self.enable.read_or_recover() as u64,
            0x0200 => *self.pending.read_or_recover() as u64,
            0x0300 => *self.active.read_or_recover() as u64,
            o if (0x0400..0x0420).contains(&o) => {
                let idx = (o - 0x0400) as usize;
                if idx < 32 {
                    self.priority.read_or_recover()[idx] as u64
                } else {
                    0xFF
                }
            }
            _ => 0,
        }
    }

    /// Write SGI_base register
    pub fn write_sgi_reg(&self, offset: u64, val: u64) {
        match offset {
            0x0080 => *self.group.write_or_recover() = val as u32,
            0x0100 => *self.enable.write_or_recover() |= val as u32,
            0x0180 => *self.enable.write_or_recover() &= !(val as u32),
            0x0200 => *self.pending.write_or_recover() |= val as u32,
            0x0280 => *self.pending.write_or_recover() &= !(val as u32),
            0x0300 => *self.active.write_or_recover() |= val as u32,
            0x0380 => *self.active.write_or_recover() &= !(val as u32),
            o if (0x0400..0x0420).contains(&o) => {
                let idx = (o - 0x0400) as usize;
                if idx < 32 {
                    self.priority.write_or_recover()[idx] = val as u8;
                }
            }
            _ => {}
        }
    }

    pub fn waker(&self) -> u32 {
        *self.waker.read_or_recover()
    }

    pub fn set_waker(&self, value: u32) {
        *self.waker.write_or_recover() = value;
    }

    pub fn set_group(&self, value: u32) {
        *self.group.write_or_recover() = value;
    }

    pub fn reset(&self) {
        *self.enable.write_or_recover() = 0;
        *self.pending.write_or_recover() = 0;
        *self.active.write_or_recover() = 0;
        self.priority.write_or_recover().fill(0xFF);
        *self.group.write_or_recover() = 0;
        *self.waker.write_or_recover() = 0;
    }
}
