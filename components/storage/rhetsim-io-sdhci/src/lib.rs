//! Synopsys DesignWare MSHC (SDHCI) host with an SD card model.
//!
//! The K230 SD0/SD1 controllers sit at `0x9158_0000` / `0x9158_1000` and are
//! SDHCI-compatible with DesignWare MSHC vendor registers. This model
//! implements the SDHCI register set with PIO transfers (no SDMA/ADMA) and a
//! high-capacity SD card backed by [`rhetsim_disk_image::BlockDevice`]. The
//! vendor PHY window at `0x9158_5000` is folded into the same bus target so
//! the Kendryte driver's `ioremap(0x91585000, 0x400)` finds a writable block.

use rhetsim_disk_image::{BlockDevice, MemoryDisk, SECTOR_SIZE};
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use std::sync::{Mutex, OnceLock};

/// Standard SDHCI register window.
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
pub const SDHCI_REG_SIZE: u64 = 0x1000;
/// Full bus window, including the vendor high-system-config registers.
pub const SDHCI_WINDOW_SIZE: u64 = 0x5400;
const HS_REG_BASE: u64 = 0x5000;
const HS_REG_SIZE: u64 = 0x400;

/// Byte mirror of the standard registers (0x000-0x5FF).
pub const REG_SPACE: usize = 0x600;

pub const SDHCI_PRESENT_STATE: u64 = 0x24;
const SDHCI_BUFFER: u64 = 0x20;
const SDHCI_CLOCK_CONTROL: u64 = 0x2C;
const SDHCI_SOFTWARE_RESET: u64 = 0x2F;
pub const SDHCI_INT_STATUS: u64 = 0x30;
const SDHCI_INT_ENABLE: u64 = 0x34;
const SDHCI_INT_SIGNAL: u64 = 0x38;
pub const SDHCI_CAPABILITIES: u64 = 0x40;
const SDHCI_VERSION: u64 = 0xFE;

const INT_RESPONSE: u32 = 1 << 0;
pub const INT_ERROR: u32 = 1 << 15;
/// Guest-controllable transfer cap (C4 hardening): block_size x block_count
/// above this fails the command instead of allocating.
const SDHCI_MAX_TRANSFER: usize = 16 << 20;
const INT_DATA_END: u32 = 1 << 1;
const INT_BUF_WR_READY: u32 = 1 << 4;
const INT_BUF_RD_READY: u32 = 1 << 5;

const PS_DOING_WRITE: u32 = 1 << 8;
const PS_DOING_READ: u32 = 1 << 9;
const PS_SPACE_AVAILABLE: u32 = 1 << 10;
const PS_DATA_AVAILABLE: u32 = 1 << 11;
const PS_CARD_PRESENT: u32 = 1 << 16;
const PS_CD_STABLE: u32 = 1 << 17;
const PS_CD_LVL: u32 = 1 << 18;
/// Write Protect Switch. Linux's `sdhci_check_ro()` computes
/// `is_readonly = !(present_state & SDHCI_WRITE_PROTECT)`, so a set bit means
/// the card is writable (the switch is not in the protect position).
const PS_WRITE_PROTECT: u32 = 1 << 19;

const CAP_TIMEOUT_CLOCK: u32 = 1 << 0; // 1 MHz timeout clock
const CAP_BASE_CLOCK_200MHZ: u32 = 200 << 8;
const CAP_8BIT: u32 = 0x0004_0000;
const CAP_HISPD: u32 = 0x0020_0000;
pub const CAP_VDD_330: u32 = 0x0100_0000;

const CLOCK_INT_STABLE: u16 = 0x0002;

const CMD_DATA: u16 = 0x20;

const R1_READY_FOR_DATA: u32 = 1 << 8;
const R1_STATE_TRANSFER: u32 = 4 << 9;
const R1_APP_CMD: u32 = 1 << 5;
pub const OCR_HIGH_CAPACITY: u32 = 1 << 30;
const OCR_READY: u32 = 1 << 31;

/// SDHCI controller with a removable high-capacity SD card.
pub struct Sdhci {
    id: UnitId,
    base: u64,
    state: Mutex<State>,
    irq_line: Mutex<Option<IrqLine>>,
}

struct State {
    regs: [u8; REG_SPACE],
    hs_regs: [u32; (HS_REG_SIZE / 4) as usize],
    int_status: u32,
    card_present: bool,
    disk: Option<Box<dyn BlockDevice>>,
    /// Card state.
    rca: u16,
    app_cmd: bool,
    selected: bool,
    high_capacity: bool,
    /// Active data transfer.
    transfer_active: bool,
    read_transfer: bool,
    buffer: Vec<u8>,
    buffer_pos: usize,
    data_lba: u64,
    irq_asserted: bool,
}

impl Sdhci {
    pub fn new(id: &str, base: u64, disk: Option<Box<dyn BlockDevice>>) -> Self {
        let card_present = disk.is_some();
        Self {
            id: UnitId::new(id),
            base,
            state: Mutex::new(State {
                regs: [0; REG_SPACE],
                hs_regs: [0; (HS_REG_SIZE / 4) as usize],
                int_status: 0,
                card_present,
                disk,
                rca: 0,
                app_cmd: false,
                selected: false,
                high_capacity: false,
                transfer_active: false,
                read_transfer: false,
                buffer: Vec::new(),
                buffer_pos: 0,
                data_lba: 0,
                irq_asserted: false,
            }),
            irq_line: Mutex::new(None),
        }
    }

    pub fn set_irq_line(&self, line: IrqLine) {
        self.irq_line.lock_or_recover().replace(line);
    }
}

fn read_le(regs: &[u8], off: usize, size: usize) -> u32 {
    let mut value = 0u32;
    for i in 0..size.min(4) {
        value |= (regs[off + i] as u32) << (8 * i);
    }
    value
}

fn write_le(regs: &mut [u8], off: usize, size: usize, value: u32) {
    for i in 0..size.min(4) {
        regs[off + i] = (value >> (8 * i)) as u8;
    }
}

fn u16_at(regs: &[u8], off: usize) -> u16 {
    read_le(regs, off, 2) as u16
}

/// 128-bit CID for a fixed "K230 512MB" SD card (CRC is not checked).
fn cid_words() -> [u32; 4] {
    let mut cid = 0u128;
    cid |= 0x03 << 120; // MID
    cid |= 0x5344 << 104; // OID "SD"
    cid |= 0x4B32_3330 << 64; // PNM "K230"
    cid |= 0x10 << 56; // PRV
    cid |= 0x0000_0001 << 24; // PSN
    cid |= 0x0120 << 12; // MDT
    cid |= 0x1FF << 1; // CRC
    cid |= 0x1; // end bit
    [
        (cid >> 96) as u32,
        (cid >> 64) as u32,
        (cid >> 32) as u32,
        cid as u32,
    ]
}

/// CSD v2.0 for a card of `(c_size + 1) * 512 KiB`.
fn csd_words(c_size: u32) -> [u32; 4] {
    let mut csd = 0u128;
    csd |= 0x1 << 126; // CSD_STRUCTURE = 2.0
    csd |= 0x0E << 112; // TAAC
    csd |= 0x32 << 96; // TRAN_SPEED 25 MHz
    csd |= 0x5B5 << 84; // CCC
    csd |= 0x9 << 80; // READ_BL_LEN
    csd |= (c_size as u128) << 48; // C_SIZE
    csd |= 0x1 << 46; // ERASE_BLK_EN
    csd |= 0x7F << 39; // SECTOR_SIZE
    csd |= 0x5 << 26; // R2W_FACTOR
    csd |= 0x9 << 22; // WRITE_BL_LEN
    csd |= 0x1 << 14; // COPY
    csd |= 0x1FF << 1; // CRC
    csd |= 0x1; // end bit
    [
        (csd >> 96) as u32,
        (csd >> 64) as u32,
        (csd >> 32) as u32,
        csd as u32,
    ]
}

fn scr_bytes() -> [u8; 8] {
    // SCR_STRUCTURE=0, SD_SPEC=2, SD_SECURITY=2, SD_BUS_WIDTHS=5 (1/4-bit).
    [0x02, 0x25, 0, 0, 0, 0, 0, 0]
}

impl State {
    fn capabilities(&self) -> u32 {
        CAP_TIMEOUT_CLOCK | CAP_BASE_CLOCK_200MHZ | CAP_8BIT | CAP_HISPD | CAP_VDD_330
    }

    fn present_state(&self) -> u32 {
        let mut value = 0;
        if self.card_present {
            value |= PS_CARD_PRESENT | PS_CD_STABLE | PS_CD_LVL | PS_WRITE_PROTECT;
        }
        if self.transfer_active {
            if self.read_transfer {
                value |= PS_DOING_READ;
                if self.buffer_pos < self.buffer.len() {
                    value |= PS_DATA_AVAILABLE;
                }
            } else {
                value |= PS_DOING_WRITE;
                if self.buffer_pos < self.buffer.len() {
                    value |= PS_SPACE_AVAILABLE;
                }
            }
        }
        value
    }

    fn set_response_short(&mut self, value: u32) {
        write_le(&mut self.regs, 0x10, 4, value);
    }

    fn set_response_long(&mut self, words: [u32; 4]) {
        // The registers hold the 136-bit response with the CRC/end byte in the
        // lowest 8 bits of RESPONSE3. Linux's sdhci_read_rsp_136() reads
        // RESPONSE3..0 and shifts each register left by 8 (`resp[i] <<= 8 |
        // resp[i+1] >> 24`), so store the matching inverse here: word i's low
        // byte is carried into register i-1's top byte.
        let raw = [
            words[0] >> 8,
            (words[0] << 24) | (words[1] >> 8),
            (words[1] << 24) | (words[2] >> 8),
            (words[2] << 24) | (words[3] >> 8),
        ];
        // Linux reads resp[0] (MSB) from RESPONSE + 12.
        for (i, word) in raw.iter().enumerate() {
            write_le(&mut self.regs, 0x1C - i * 4, 4, *word);
        }
    }

    fn status(&self) -> u32 {
        let mut status = R1_READY_FOR_DATA | R1_STATE_TRANSFER;
        if self.app_cmd {
            status |= R1_APP_CMD;
        }
        status
    }

    fn set_ints(&mut self, bits: u32) {
        self.int_status |= bits;
    }

    fn buffer_port_read(&mut self, width: usize) -> u32 {
        if !self.transfer_active || !self.read_transfer {
            return 0;
        }
        let width = width.clamp(1, 4);
        let remaining = self.buffer.len().saturating_sub(self.buffer_pos);
        let take = remaining.min(width);
        let mut value = 0u32;
        for i in 0..take {
            value |= (self.buffer[self.buffer_pos + i] as u32) << (8 * i);
        }
        self.buffer_pos += take;
        if self.buffer_pos >= self.buffer.len() {
            self.transfer_active = false;
        }
        value
    }

    fn buffer_port_write(&mut self, value: u32, width: usize) {
        if !self.transfer_active || self.read_transfer {
            return;
        }
        let width = width.clamp(1, 4);
        let remaining = self.buffer.len().saturating_sub(self.buffer_pos);
        let take = remaining.min(width);
        for i in 0..take {
            self.buffer[self.buffer_pos + i] = (value >> (8 * i)) as u8;
        }
        self.buffer_pos += take;
        if self.buffer_pos >= self.buffer.len() {
            if let Some(disk) = self.disk.as_mut() {
                if disk
                    .write_at(self.data_lba * SECTOR_SIZE as u64, &self.buffer)
                    .is_err()
                {
                    self.set_ints(INT_ERROR);
                }
            }
            self.transfer_active = false;
        }
    }

    fn reset_all(&mut self) {
        let disk = self.disk.take();
        let card_present = self.card_present;
        self.regs = [0; REG_SPACE];
        self.int_status = 0;
        self.rca = 0;
        self.app_cmd = false;
        self.selected = false;
        self.high_capacity = false;
        self.transfer_active = false;
        self.read_transfer = false;
        self.buffer.clear();
        self.buffer_pos = 0;
        self.data_lba = 0;
        self.disk = disk;
        self.card_present = card_present;
    }

    fn execute_command(&mut self) {
        let command = u16_at(&self.regs, 0x0E);
        let index = ((command >> 8) & 0x3F) as u8;
        let data_present = command & CMD_DATA != 0;
        let arg = read_le(&self.regs, 0x08, 4);
        let block_size = u16_at(&self.regs, 0x04) as usize;
        let block_count = u16_at(&self.regs, 0x06) as usize;
        let transfer_mode = u16_at(&self.regs, 0x0C);
        // The block-size register also carries the SDMA boundary in bits
        // 12-14; only bits 0-11 are the transfer block size.
        let block_size = block_size & 0x0FFF;
        let block_size = if block_size == 0 {
            SECTOR_SIZE
        } else {
            block_size
        };
        let block_count = block_count.max(1);
        let read = transfer_mode & 0x10 != 0;
        // The APP_CMD bit is only set in the CMD55 response and cleared by the
        // following command.
        let app_cmd = self.app_cmd;
        self.app_cmd = false;

        let mut response_short: Option<u32> = None;
        let mut response_long: Option<[u32; 4]> = None;
        let mut data: Option<Vec<u8>> = None;
        let mut write_len = 0usize;
        let data_len = block_size.saturating_mul(block_count);
        if data_len > SDHCI_MAX_TRANSFER {
            self.set_ints(INT_ERROR);
            return;
        }

        match index {
            0 => {
                // GO_IDLE_STATE: card enters idle.
                self.rca = 0;
                self.app_cmd = false;
                self.selected = false;
            }
            2 => response_long = Some(cid_words()),
            3 => {
                self.rca = 0x1234;
                response_short = Some(((self.rca as u32) << 16) | 0x500);
            }
            6 => {
                if app_cmd {
                    // ACMD6 SET_BUS_WIDTH.
                    response_short = Some(self.status());
                } else {
                    // SWITCH: mode 1 with data returns the 64-byte status.
                    response_short = Some(self.status());
                    if data_present && arg & 0x8000_0000 != 0 {
                        data = Some(vec![0u8; 64]);
                    }
                }
            }
            7 => {
                self.selected = true;
                response_short = Some(self.status());
            }
            8 => response_short = Some(arg),
            9 => {
                // CSD v2.0: capacity = (C_SIZE + 1) * 512 KiB. Size the card
                // from the backing image so the block layer sees the disk size.
                let sectors = self
                    .disk
                    .as_ref()
                    .map(|disk| disk.sector_count())
                    .unwrap_or(1024 * 1024);
                let c_size = sectors.div_ceil(1024).saturating_sub(1).min(0x3F_FFFF);
                response_long = Some(csd_words(c_size as u32));
            }
            10 => response_long = Some(cid_words()),
            12 => response_short = Some(self.status()),
            13 => response_short = Some(self.status()),
            16 => response_short = Some(self.status()),
            17 | 18 => {
                self.data_lba = if self.high_capacity {
                    arg as u64
                } else {
                    (arg as u64) / (SECTOR_SIZE as u64)
                };
                let mut buf = vec![0u8; data_len];
                if let Some(disk) = self.disk.as_mut() {
                    if disk
                        .read_at(self.data_lba * SECTOR_SIZE as u64, &mut buf)
                        .is_err()
                    {
                        self.set_ints(INT_ERROR);
                    }
                }
                data = Some(buf);
            }
            24 | 25 => {
                self.data_lba = if self.high_capacity {
                    arg as u64
                } else {
                    (arg as u64) / (SECTOR_SIZE as u64)
                };
                write_len = data_len;
            }
            32 | 33 | 38 => response_short = Some(self.status()),
            41 => {
                // ACMD41: ready, high capacity, 3.2-3.4V range.
                self.high_capacity = true;
                response_short = Some(OCR_READY | OCR_HIGH_CAPACITY | 0x00FF_8000);
            }
            51 => data = Some(scr_bytes().to_vec()),
            55 => {
                self.app_cmd = true;
                response_short = Some(self.status());
            }
            _ => response_short = Some(self.status()),
        }

        if let Some(words) = response_long {
            self.set_response_long(words);
        } else if let Some(word) = response_short {
            self.set_response_short(word);
        }

        if data_present {
            let buffer = match data {
                Some(buf) => buf,
                // Unknown data command: return zeros for reads, accept writes.
                None if read => vec![0u8; data_len],
                None => vec![0u8; write_len],
            };
            self.buffer = buffer;
            self.buffer_pos = 0;
            self.transfer_active = true;
            self.read_transfer = read;
            self.set_ints(INT_RESPONSE);
            if read {
                self.set_ints(INT_BUF_RD_READY | INT_DATA_END);
            } else {
                self.set_ints(INT_BUF_WR_READY | INT_DATA_END);
            }
        } else {
            // Controllers raise command-complete for no-response commands too.
            self.set_ints(INT_RESPONSE);
        }
    }
}

impl Unit for Sdhci {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "sdhci"
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        if let Ok(line) = ctx.irq_router.get_line(self.id(), "irq") {
            self.set_irq_line(line);
        }
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        let mut state = self.state.lock_or_recover();
        state.reset_all();
        update_irq(&mut state, &self.irq_line);
        Ok(())
    }
}

unit_capabilities! {
    Sdhci {
        mem_target: |this| {
            Some(this)
        },
        irq_source_descs: |_this| Some({
            static DESCS: OnceLock<Vec<IrqSourceDesc>> = OnceLock::new();
            DESCS.get_or_init(|| {
                vec![IrqSourceDesc {
                    name: "irq".to_string(),
                    kind: IrqKind::LevelSensitive,
                }]
            })
        }),
    }
}

impl MemTarget for Sdhci {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        SDHCI_WINDOW_SIZE
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let mut state = self.state.lock_or_recover();
        let width = size as usize;
        if offset >= HS_REG_BASE {
            let index = ((offset - HS_REG_BASE) / 4) as usize;
            return Ok(state.hs_regs.get(index).copied().unwrap_or(0) as u64);
        }
        if offset >= SDHCI_REG_SIZE || offset as usize + width > REG_SPACE {
            return Ok(0);
        }
        let value = match offset {
            SDHCI_BUFFER => state.buffer_port_read(width) as u64,
            SDHCI_PRESENT_STATE => state.present_state() as u64,
            SDHCI_INT_STATUS => state.int_status as u64,
            SDHCI_CAPABILITIES => state.capabilities() as u64,
            SDHCI_VERSION => 2, // SDHCI 3.0
            SDHCI_CLOCK_CONTROL => {
                let mut value = read_le(&state.regs, offset as usize, width) as u16;
                value |= CLOCK_INT_STABLE;
                value as u64
            }
            0x300 => {
                // DesignWare PHY control: report power good (bit 1).
                (read_le(&state.regs, offset as usize, width) | 0x02) as u64
            }
            _ => read_le(&state.regs, offset as usize, width) as u64,
        };
        let _ = &mut state;
        Ok(value)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        let mut state = self.state.lock_or_recover();
        let width = size as usize;
        if offset >= HS_REG_BASE {
            let index = ((offset - HS_REG_BASE) / 4) as usize;
            if let Some(slot) = state.hs_regs.get_mut(index) {
                *slot = val as u32;
            }
            return Ok(());
        }
        if offset >= SDHCI_REG_SIZE || offset as usize + width > REG_SPACE {
            return Ok(());
        }
        match offset {
            SDHCI_BUFFER => {
                state.buffer_port_write(val as u32, width);
            }
            SDHCI_INT_STATUS => {
                state.int_status &= !(val as u32);
            }
            SDHCI_SOFTWARE_RESET => {
                let reset = val as u8;
                if reset & 0x01 != 0 {
                    state.reset_all();
                }
                // Reset bits self-clear once the reset completes.
                write_le(&mut state.regs, offset as usize, width, 0);
            }
            SDHCI_CLOCK_CONTROL => {
                write_le(&mut state.regs, offset as usize, width, val as u32);
                let mut clock = u16_at(&state.regs, offset as usize);
                clock |= CLOCK_INT_STABLE;
                write_le(&mut state.regs, offset as usize, 2, clock as u32);
            }
            0x0C if width == 4 => {
                write_le(&mut state.regs, offset as usize, width, val as u32);
                state.execute_command();
            }
            0x0E | 0x0F => {
                write_le(&mut state.regs, offset as usize, width, val as u32);
                state.execute_command();
            }
            _ => write_le(&mut state.regs, offset as usize, width, val as u32),
        }
        update_irq(&mut state, &self.irq_line);
        Ok(())
    }
}

fn update_irq(state: &mut State, irq_line: &Mutex<Option<IrqLine>>) {
    let enable = read_le(&state.regs, SDHCI_INT_ENABLE as usize, 4);
    let signal = read_le(&state.regs, SDHCI_INT_SIGNAL as usize, 4);
    let active = state.int_status & enable & signal != 0;
    if active == state.irq_asserted {
        return;
    }
    state.irq_asserted = active;
    if let Some(line) = irq_line.lock_or_recover().as_ref() {
        let _ = if active { line.raise() } else { line.lower() };
    }
}

/// Typed manifest configuration for the SDHCI controller.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct SdhciConfig {
    /// MMIO base (placement is owned by the memory map).
    #[serde(default)]
    pub base: Option<u64>,
    /// Optional SD card image backing store (relative to the manifest).
    #[serde(default)]
    pub image: Option<String>,
}

/// Component class metadata and factory for the SDHCI controller.
pub fn sdhci_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-sdhci", ComponentCategory::Storage)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(
            rhetsim_kit::behavior::ComponentBehavior::new()
                .with_attach(rhetsim_kit::behavior::AttachRole::ImageSlot),
        )
        .unit_caps::<Sdhci>()
        .roles(&[ComponentRole::MmioDevice, ComponentRole::IrqSource])
        .config::<SdhciConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<SdhciConfig>()?;
            let base = config.base.unwrap_or(0x9158_0000);
            let disk: Option<Box<dyn BlockDevice>> = match config.image.as_deref() {
                Some(path) => {
                    let path = std::path::Path::new(path);
                    let resolved = if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        ctx.manifest_dir.join(path)
                    };
                    let data = std::fs::read(&resolved).map_err(|error| {
                        rhetsim_kit::error::RhetError::InvalidConfig(format!(
                            "read SD card image '{}': {error}",
                            resolved.display()
                        ))
                    })?;
                    Some(Box::new(MemoryDisk::new(data)))
                }
                None => None,
            };
            Ok(Box::new(Sdhci::new(ctx.id.as_str(), base, disk)))
        })
        .build()
}

rhetsim_kit::register_component!(sdhci_class, SDHCI_CLASS_REGISTRATION);
