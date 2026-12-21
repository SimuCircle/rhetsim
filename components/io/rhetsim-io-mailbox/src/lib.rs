//! K230 mailbox (IPCM doorbell) at `0x9110_4000`.
//!
//! The block has four independent interrupt groups; each group carries two
//! directions (`CPU2DSP`: little -> big core, `DSP2CPU`: big -> little core)
//! and 16 channels. A `SET` write increments the 2-bit count of the channel
//! in the written value, a `CLEAR` write decrements it, and the direction's
//! `EN.0` bit gates the interrupt. The PLIC sees one line per group
//! (sources 109..112 on the K230); the line is shared by both directions,
//! which matches the SoC wiring used by the vendor IPCM driver.

use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use std::sync::Mutex;

/// Mailbox MMIO window (the driver ioremaps 64 KiB; the register file is 4 KiB).
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
pub const MAILBOX_WINDOW_SIZE: u64 = 0x1000;
/// Number of interrupt groups / PLIC lines.
pub const MAILBOX_GROUPS: usize = 4;
/// Channels per direction and group.
pub const MAILBOX_CHANNELS: usize = 16;

/// Register stride between groups (10 registers).
const GROUP_STRIDE: u64 = 0x28;
/// Hardware semaphores follow the mailbox groups (`0xA0 + num * 4`).
pub const HARDLOCK_OFFSET: u64 = 0xA0;
const HARDLOCK_COUNT: usize = 128;

fn hardlock_index(offset: u64) -> Option<usize> {
    let rel = offset.checked_sub(HARDLOCK_OFFSET)? & !0x3;
    if rel < HARDLOCK_COUNT as u64 * 4 {
        Some((rel / 4) as usize)
    } else {
        None
    }
}

/// Direction indices.
const CPU2DSP: usize = 0;
const DSP2CPU: usize = 1;

pub const REG_EN: u64 = 0x00;
pub const REG_SET: u64 = 0x04;
pub const REG_CLEAR: u64 = 0x08;
pub const REG_STATUS: u64 = 0x0C;
const REG_ERR: u64 = 0x10;
pub const REG_EN_OTHER: u64 = 0x14;
pub const REG_SET_OTHER: u64 = 0x18;
pub const REG_CLEAR_OTHER: u64 = 0x1C;
const REG_STATUS_OTHER: u64 = 0x20;
const REG_ERR_OTHER: u64 = 0x24;

pub const EN_INTR: u32 = 1 << 0;
pub const EN_SOFT_RST: u32 = 1 << 1;

/// One interrupt group.
#[derive(Default)]
pub struct Group {
    /// Direction enable registers (bit 0 = interrupt enable, bit 1 = reset).
    en: [u32; 2],
    /// 2-bit interrupt counts per channel.
    counts: [[u8; MAILBOX_CHANNELS]; 2],
    err: [u32; 2],
}

impl Group {
    fn status(&self, dir: usize) -> u32 {
        let mut value = 0u32;
        for (ch, &count) in self.counts[dir].iter().enumerate() {
            value |= (count as u32) << (2 * ch);
        }
        value
    }

    fn set(&mut self, dir: usize, value: u32) {
        let channel = (value & 0xF) as usize;
        let count = &mut self.counts[dir][channel];
        if *count < 3 {
            *count += 1;
        } else {
            self.err[dir] |= 1 << channel;
        }
    }

    fn clear(&mut self, dir: usize, value: u32) {
        let channel = (value & 0xF) as usize;
        let count = &mut self.counts[dir][channel];
        *count = count.saturating_sub(1);
    }

    fn soft_reset(&mut self) {
        for dir in 0..2 {
            self.counts[dir] = [0; MAILBOX_CHANNELS];
            self.err[dir] = 0;
        }
    }

    pub fn asserted(&self) -> bool {
        (0..2).any(|dir| {
            self.en[dir] & EN_INTR != 0 && self.counts[dir].iter().any(|&count| count > 0)
        })
    }
}

/// K230 mailbox / IPCM doorbell block.
pub struct Mailbox {
    id: UnitId,
    base: u64,
    pub state: Mutex<[Group; MAILBOX_GROUPS]>,
    irq_lines: Mutex<[Option<IrqLine>; MAILBOX_GROUPS]>,
    irq_asserted: Mutex<[bool; MAILBOX_GROUPS]>,
    /// Hardware semaphores at `0xA0 + num * 4`.  A read of a free lock
    /// acquires it and returns 0; a further read returns nonzero; a write of
    /// 0 releases it.  Both the RT-Smart and Linux hardlock drivers use this
    /// protocol (`readl` to lock, `writel(0)` to unlock); the Linux driver
    /// lacks the `+0xA0` base and therefore reads the mailbox registers.
    hardlocks: Mutex<[bool; HARDLOCK_COUNT]>,
}

impl Mailbox {
    pub fn new(id: &str, base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            state: Mutex::new(std::array::from_fn(|_| Group::default())),
            irq_lines: Mutex::new(std::array::from_fn(|_| None)),
            irq_asserted: Mutex::new([false; MAILBOX_GROUPS]),
            hardlocks: Mutex::new([false; HARDLOCK_COUNT]),
        }
    }

    pub fn set_irq_line(&self, group: usize, line: IrqLine) {
        if let Some(slot) = self.irq_lines.lock_or_recover().get_mut(group) {
            *slot = Some(line);
        }
        self.update_irq(group);
    }

    fn update_irq(&self, group: usize) {
        let asserted = {
            let state = self.state.lock_or_recover();
            state[group].asserted()
        };
        let mut flags = self.irq_asserted.lock_or_recover();
        if flags[group] == asserted {
            return;
        }
        flags[group] = asserted;
        let lines = self.irq_lines.lock_or_recover();
        if let Some(line) = lines[group].as_ref() {
            let _ = if asserted { line.raise() } else { line.lower() };
        }
    }
}

impl Unit for Mailbox {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-io-mailbox"
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        for group in 0..MAILBOX_GROUPS {
            if let Ok(line) = ctx.irq_router.get_line(self.id(), &format!("irq{group}")) {
                self.set_irq_line(group, line);
            }
        }
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        {
            let mut state = self.state.lock_or_recover();
            for group in state.iter_mut() {
                group.soft_reset();
            }
        }
        *self.hardlocks.lock_or_recover() = [false; HARDLOCK_COUNT];
        for group in 0..MAILBOX_GROUPS {
            self.update_irq(group);
        }
        Ok(())
    }
}

unit_capabilities! {
    Mailbox {
        mem_target: |this| {
            Some(this)
        },
        irq_source_descs: |_this| Some({
            static DESCS: std::sync::OnceLock<Vec<IrqSourceDesc>> = std::sync::OnceLock::new();
            DESCS.get_or_init(|| {
                (0..MAILBOX_GROUPS)
                    .map(|group| IrqSourceDesc {
                        name: format!("irq{group}"),
                        kind: IrqKind::LevelSensitive,
                    })
                    .collect()
            })
        }),
    }
}

impl MemTarget for Mailbox {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        MAILBOX_WINDOW_SIZE
    }

    fn read(&self, offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
        // Read-to-acquire hardware semaphores.  The RT-Smart hardlock driver
        // maps this array at `MAILBOX_BASE + 0xA0`.
        if let Some(num) = hardlock_index(offset) {
            let mut locks = self.hardlocks.lock_or_recover();
            let value = if locks[num] {
                1
            } else {
                locks[num] = true;
                0
            };
            return Ok(value);
        }
        let state = self.state.lock_or_recover();
        let (group, reg) = (offset / GROUP_STRIDE, offset % GROUP_STRIDE);
        let group = group as usize;
        if group >= MAILBOX_GROUPS {
            return Ok(0);
        }
        let g = &state[group];
        let value = match reg {
            REG_EN => g.en[CPU2DSP],
            REG_STATUS => g.status(CPU2DSP),
            REG_ERR => g.err[CPU2DSP],
            REG_EN_OTHER => g.en[DSP2CPU],
            REG_STATUS_OTHER => g.status(DSP2CPU),
            REG_ERR_OTHER => g.err[DSP2CPU],
            // SET/CLEAR are write-only.
            _ => 0,
        };
        Ok(value as u64)
    }

    fn write(&self, offset: u64, _size: MemAccessSize, value: u64) -> RhetResult<()> {
        if let Some(num) = hardlock_index(offset) {
            let mut locks = self.hardlocks.lock_or_recover();
            locks[num] = value != 0;
            return Ok(());
        }
        let group = (offset / GROUP_STRIDE) as usize;
        let reg = offset % GROUP_STRIDE;
        if group >= MAILBOX_GROUPS {
            return Ok(());
        }
        let value = value as u32;
        if reg == REG_EN || reg == REG_EN_OTHER {
            let dir = if reg == REG_EN { CPU2DSP } else { DSP2CPU };
            let soft_reset = value & EN_SOFT_RST != 0;
            {
                let mut state = self.state.lock_or_recover();
                if soft_reset {
                    state[group].soft_reset();
                }
                // Bit 1 is a reset command, but the rest of the write still
                // updates the enable register (the vendor driver writes
                // `RAW_EN | SOFT_RST | INTR_EN` in one go at init).
                state[group].en[dir] = value;
            }
            self.update_irq(group);
            return Ok(());
        }
        if reg != REG_SET && reg != REG_CLEAR && reg != REG_SET_OTHER && reg != REG_CLEAR_OTHER {
            return Ok(());
        }
        let dir = if reg == REG_SET || reg == REG_CLEAR {
            CPU2DSP
        } else {
            DSP2CPU
        };
        {
            let mut state = self.state.lock_or_recover();
            let g = &mut state[group];
            if reg == REG_SET || reg == REG_SET_OTHER {
                g.set(dir, value);
            } else {
                g.clear(dir, value);
            }
        }
        self.update_irq(group);
        Ok(())
    }
}

/// Typed manifest configuration for the K230 mailbox.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct MailboxConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
}

/// Component class metadata and factory for the K230 mailbox.
pub fn mailbox_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-mailbox", ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<Mailbox>()
        .roles(&[ComponentRole::MmioDevice, ComponentRole::IrqSource])
        .fidelities(&[rhetsim_kit::backend::timing::FidelityLevel::Functional])
        .models(&[rhetsim_kit::class::ModelDesc::new(
            "functional",
            rhetsim_kit::backend::timing::FidelityLevel::Functional,
        )])
        .config::<MailboxConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<MailboxConfig>()?;
            let base = config.base.unwrap_or(0x9110_4000);
            Ok(Box::new(Mailbox::new(ctx.id.as_str(), base)))
        })
        .build()
}

rhetsim_kit::register_component!(mailbox_class, MAILBOX_CLASS_REGISTRATION);
