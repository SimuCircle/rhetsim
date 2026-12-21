//! DesignWare I2C master model (K230 media path).
//!
//! The RT-Smart driver uses the controller in polling mode: enable it, set
//! `IC_TAR`, push the register-pointer bytes through `IC_DATA_CMD`, then
//! issue read commands and pop the RX FIFO.  Transfers execute synchronously
//! against the attached register-file slaves, so every status bit is ready on
//! the first poll and there is no interrupt path.
//!
//! Register offsets and bit positions follow the driver header
//! (`board/interdrv/i2c/drv_i2c.h`).  Registers without special semantics
//! read back the last value written.

use rhetsim_kit::sync::MutexExt;
pub mod device;

pub use device::{lt9611, ov5647, ov5647_with_hook, I2cDevice, RegisterSlave, StreamHook};

use rhetsim_kit::diag::trace;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::ModelDesc;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};

/// One declared I2C slave.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct I2cDeviceConfig {
    /// 7-bit I2C address.
    pub address: u8,
    /// Slave model: `ov5647` or `lt9611`.
    pub model: String,
    /// Optional streaming-control unit notified when `stream_register` toggles.
    #[serde(default)]
    pub stream_unit: Option<String>,
    /// Register whose bit 0 drives `stream_unit` (defaults to `0x100`).
    #[serde(default)]
    pub stream_register: Option<usize>,
}

/// Typed manifest configuration for the DesignWare I2C master.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_i2c_config")]
pub struct I2cConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
    /// Attached I2C slaves.
    #[serde(default)]
    pub devices: Vec<I2cDeviceConfig>,
}

fn validate_i2c_config(config: &I2cConfig) -> Result<(), String> {
    for device in &config.devices {
        if device.address > 0x7f {
            return Err(format!(
                "I2C device address {:#x} is not a 7-bit address",
                device.address
            ));
        }
        if !matches!(device.model.as_str(), "ov5647" | "lt9611") {
            return Err(format!("unknown I2C device model '{}'", device.model));
        }
        if device.stream_unit.as_deref().is_some_and(str::is_empty) {
            return Err("I2C stream_unit must not be empty".to_string());
        }
    }
    Ok(())
}
pub const IC_TAR: u64 = 0x04;
pub const IC_DATA_CMD: u64 = 0x10;
const IC_INTR_STAT: u64 = 0x2C;
const IC_INTR_MASK: u64 = 0x30;
pub const IC_RAW_INTR_STAT: u64 = 0x34;
const IC_CLR_INTR: u64 = 0x40;
pub const IC_CLR_TX_ABRT: u64 = 0x54;
pub const IC_CLR_STOP_DET: u64 = 0x60;
const IC_CLR_START_DET: u64 = 0x64;
pub const IC_ENABLE: u64 = 0x6C;
pub const IC_STATUS: u64 = 0x70;
const IC_TXFLR: u64 = 0x74;
const IC_RXFLR: u64 = 0x78;
const IC_TX_ABRT_SOURCE: u64 = 0x80;
pub const IC_ENABLE_STATUS: u64 = 0x9C;
const IC_COMP_PARAM_1: u64 = 0xF4;
const IC_COMP_VERSION: u64 = 0xF8;
const IC_COMP_TYPE: u64 = 0xFC;

pub const DATA_CMD_READ: u32 = 1 << 8;
pub const DATA_CMD_STOP: u32 = 1 << 9;
const DATA_CMD_RESTART: u32 = 1 << 10;

const RAW_TX_EMPTY: u32 = 1 << 4;
pub const RAW_TX_ABRT: u32 = 1 << 6;
pub const RAW_STOP_DET: u32 = 1 << 9;
const RAW_START_DET: u32 = 1 << 10;

pub const STATUS_TFNF: u32 = 1 << 1;
pub const STATUS_TFE: u32 = 1 << 2;
pub const STATUS_RFNE: u32 = 1 << 3;

const COMP_TYPE: u32 = 0x4457_0140;
const RX_FIFO_DEPTH: usize = 16;

struct PendingStreamLink {
    address: u8,
    register: usize,
    stream_unit: String,
}

struct Inner {
    enabled: bool,
    target: u8,
    devices: HashMap<u8, Box<dyn I2cDevice>>,
    rx_fifo: VecDeque<u8>,
    stop_det: bool,
    start_det: bool,
    tx_abrt: bool,
    shadow: HashMap<u64, u32>,
}

pub struct DwI2c {
    id: UnitId,
    base: u64,
    irq: Mutex<Option<IrqLine>>,
    inner: Mutex<Inner>,
    stream_links: Mutex<Vec<PendingStreamLink>>,
}

impl DwI2c {
    pub fn new(id: &str, base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            irq: Mutex::new(None),
            inner: Mutex::new(Inner {
                enabled: false,
                target: 0,
                devices: HashMap::new(),
                rx_fifo: VecDeque::new(),
                stop_det: false,
                start_det: false,
                tx_abrt: false,
                shadow: HashMap::new(),
            }),
            stream_links: Mutex::new(Vec::new()),
        }
    }

    /// Resolve a configured streaming-control link in `realize`.
    fn add_stream_link(&self, address: u8, register: usize, stream_unit: String) {
        self.stream_links.lock_or_recover().push(PendingStreamLink {
            address,
            register,
            stream_unit,
        });
    }

    /// Attach a streaming hook to an already-attached slave.
    pub fn set_stream_hook(&self, address: u8, register: usize, hook: StreamHook) {
        let mut inner = self.inner.lock_or_recover();
        if let Some(device) = inner.devices.get_mut(&address) {
            device.install_stream_hook(register, hook);
        }
    }

    /// Attach a slave; `address` is the 7-bit I2C address.
    pub fn attach_device(&mut self, address: u8, device: Box<dyn I2cDevice>) {
        self.inner
            .get_mut_or_recover()
            .devices
            .insert(address, device);
    }

    pub fn set_irq_line(&self, line: IrqLine) {
        *self.irq.lock_or_recover() = Some(line);
    }

    fn read_register(inner: &mut Inner, offset: u64) -> u32 {
        match offset {
            IC_STATUS => {
                let mut status = 0;
                if inner.enabled {
                    status |= STATUS_TFNF | STATUS_TFE;
                }
                if !inner.rx_fifo.is_empty() {
                    status |= STATUS_RFNE;
                }
                status
            }
            IC_RAW_INTR_STAT => {
                let mut raw = RAW_TX_EMPTY;
                if inner.tx_abrt {
                    raw |= RAW_TX_ABRT;
                }
                if inner.stop_det {
                    raw |= RAW_STOP_DET;
                }
                if inner.start_det {
                    raw |= RAW_START_DET;
                }
                raw
            }
            IC_INTR_STAT => {
                let mask = inner.shadow.get(&IC_INTR_MASK).copied().unwrap_or(0);
                Self::read_register(inner, IC_RAW_INTR_STAT) & mask
            }
            IC_ENABLE_STATUS => u32::from(inner.enabled),
            IC_TXFLR => 0,
            IC_RXFLR => inner.rx_fifo.len() as u32,
            IC_COMP_TYPE => COMP_TYPE,
            IC_COMP_PARAM_1 => 0x0000_0000,
            IC_COMP_VERSION => 0x3130_312A,
            IC_TX_ABRT_SOURCE => u32::from(inner.tx_abrt),
            IC_DATA_CMD => inner.rx_fifo.pop_front().map(u32::from).unwrap_or(0),
            // Clear registers are read-to-clear on the DW controller.
            IC_CLR_STOP_DET => {
                inner.stop_det = false;
                0
            }
            IC_CLR_START_DET => {
                inner.start_det = false;
                0
            }
            IC_CLR_TX_ABRT => {
                inner.tx_abrt = false;
                0
            }
            IC_CLR_INTR => {
                inner.stop_det = false;
                inner.start_det = false;
                inner.tx_abrt = false;
                0
            }
            _ => inner.shadow.get(&offset).copied().unwrap_or(0),
        }
    }

    /// Whether a register read has side effects (RX pop or read-to-clear).
    /// Write merging must use a non-destructive old value for these.
    fn read_has_side_effects(offset: u64) -> bool {
        matches!(
            offset,
            IC_DATA_CMD | IC_CLR_INTR | IC_CLR_TX_ABRT | IC_CLR_STOP_DET | IC_CLR_START_DET
        )
    }

    fn write_register(inner: &mut Inner, offset: u64, value: u32) {
        match offset {
            IC_ENABLE => {
                let enable = value & 1 != 0;
                if enable != inner.enabled {
                    if !enable {
                        inner.rx_fifo.clear();
                        inner.stop_det = false;
                        inner.start_det = false;
                        inner.tx_abrt = false;
                    }
                    inner.enabled = enable;
                }
            }
            IC_TAR => {
                inner.target = (value & 0x7F) as u8;
                if let Some(device) = inner.devices.get_mut(&inner.target) {
                    if !device.start(inner.target) {
                        inner.tx_abrt = true;
                    }
                    inner.start_det = true;
                }
                inner.shadow.insert(offset, value);
            }
            IC_DATA_CMD => {
                if !inner.enabled {
                    // The controller must be enabled before data commands
                    // reach the FIFO/slave; ignore commands while disabled.
                    return;
                }
                let Some(device) = inner.devices.get_mut(&inner.target) else {
                    inner.tx_abrt = true;
                    return;
                };
                if value & DATA_CMD_RESTART != 0 {
                    device.restart();
                }
                if value & DATA_CMD_READ != 0 {
                    let byte = device.read_byte();
                    if inner.rx_fifo.len() < RX_FIFO_DEPTH {
                        inner.rx_fifo.push_back(byte);
                    } else {
                        inner.tx_abrt = true;
                    }
                } else {
                    device.write_byte((value & 0xFF) as u8);
                }
                if value & DATA_CMD_STOP != 0 {
                    device.stop();
                    inner.stop_det = true;
                }
            }
            IC_CLR_STOP_DET => inner.stop_det = false,
            IC_CLR_START_DET => inner.start_det = false,
            IC_CLR_TX_ABRT => inner.tx_abrt = false,
            IC_CLR_INTR => {
                inner.stop_det = false;
                inner.start_det = false;
                inner.tx_abrt = false;
            }
            _ => {
                inner.shadow.insert(offset, value);
            }
        }
    }
}

impl Unit for DwI2c {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-io-i2c-dw"
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        if let Ok(line) = ctx.irq_router.get_line(self.id(), "irq") {
            self.set_irq_line(line);
        }
        let links = {
            let mut links = self.stream_links.lock_or_recover();
            std::mem::take(&mut *links)
        };
        for link in links {
            let control = ctx
                .registry
                .get(&UnitId::new(link.stream_unit.clone()))
                .and_then(|unit| {
                    unit.lock_or_recover()
                        .capability_owned::<rhetsim_kit::unit::StreamControlCapability>()
                });
            match control {
                Some(control) => {
                    let hook: StreamHook = Arc::new(move |enabled| {
                        control.set_streaming(enabled);
                    });
                    self.set_stream_hook(link.address, link.register, hook);
                }
                None => tracing::warn!(
                    target: "boot",
                    "i2c {}: streaming unit '{}' was not found or exposes no stream control",
                    self.id,
                    link.stream_unit
                ),
            }
        }
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        let mut inner = self.inner.lock_or_recover();
        inner.enabled = false;
        inner.target = 0;
        inner.rx_fifo.clear();
        inner.stop_det = false;
        inner.start_det = false;
        inner.tx_abrt = false;
        inner.shadow.clear();
        Ok(())
    }
}

unit_capabilities! {
    DwI2c {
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

impl MemTarget for DwI2c {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        0x1000
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let mut inner = self.inner.lock_or_recover();
        let register = offset & !0x3;
        let word = Self::read_register(&mut inner, register);
        let shift = (offset & 0x3) * 8;
        let width = size as u32 * 8;
        let mask = if width >= 32 {
            u32::MAX as u64
        } else {
            (1u64 << width) - 1
        };
        tracing::trace!(target: trace::MMIO, unit = "i2c", offset, value = word, "i2c read");
        Ok((u64::from(word) >> shift) & mask)
    }

    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        let mut inner = self.inner.lock_or_recover();
        let register = offset & !0x3;
        let shift = (offset & 0x3) * 8;
        let width = size as u32 * 8;
        let mask: u32 = if width >= 32 {
            u32::MAX
        } else {
            ((1u64 << width) - 1) as u32
        };
        let write_mask = mask << shift;
        // Full-word writes need no merge; side-effecting registers (notably
        // IC_DATA_CMD popping the RX FIFO on read) must never be read here.
        let old = if write_mask == u32::MAX || Self::read_has_side_effects(register) {
            0
        } else {
            Self::read_register(&mut inner, register)
        };
        let merged = (old & !write_mask) | (((value as u32) & mask) << shift);
        tracing::trace!(target: trace::MMIO, unit = "i2c", offset, value = merged, "i2c write");
        Self::write_register(&mut inner, register, merged);
        Ok(())
    }
}

/// Component class metadata and factory for the DesignWare I2C controller.
pub fn i2c_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-i2c-dw", ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<DwI2c>()
        .roles(&[ComponentRole::MmioDevice, ComponentRole::IrqSource])
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)])
        .config::<I2cConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<I2cConfig>()?;
            let base = config.base.unwrap_or(0x9140_5000);
            let mut i2c = DwI2c::new(ctx.id.as_str(), base);
            for device in &config.devices {
                match device.model.as_str() {
                    "ov5647" => {
                        i2c.attach_device(device.address, Box::new(ov5647(device.address)));
                        if let Some(stream_unit) = device.stream_unit.as_ref() {
                            i2c.add_stream_link(
                                device.address,
                                device.stream_register.unwrap_or(0x0100),
                                stream_unit.clone(),
                            );
                        }
                    }
                    "lt9611" => {
                        i2c.attach_device(device.address, Box::new(lt9611(device.address)));
                    }
                    other => {
                        return Err(rhetsim_kit::error::RhetError::InvalidConfig(format!(
                            "i2c {}: unknown device model '{}'",
                            ctx.id, other
                        )))
                    }
                }
            }
            Ok(Box::new(i2c))
        })
        .build()
}

rhetsim_kit::register_component!(i2c_class, I2C_CLASS_REGISTRATION);
