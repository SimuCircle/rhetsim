//! CMOS/RTC device unit and class.

use super::*;

/// Minimal PC CMOS/RTC model (ports 0x70/0x71).
pub(crate) struct Cmos {
    index: u8,
    data: [u8; 256],
}

impl Cmos {
    pub(crate) fn new(memory_size: usize) -> Self {
        let mut data = [0u8; 256];
        data[0x0a] = 0x26;
        data[0x0b] = 0x02;
        let above_16m = memory_size.saturating_sub(0x0100_0000);
        let units = ((above_16m >> 16) & 0xffff) as u16;
        data[0x34] = units as u8;
        data[0x35] = (units >> 8) as u8;
        Self { index: 0, data }
    }

    fn write_index(&mut self, value: u8) {
        self.index = value;
    }

    fn read_data(&self) -> u8 {
        self.data[self.index as usize]
    }

    fn write_data(&mut self, value: u8) {
        self.data[self.index as usize] = value;
    }
}

/// CMOS/RTC unit configuration.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_cmos_config")]
pub struct CmosConfig {
    /// x86 machine-core host unit id.
    #[serde(default = "default_host")]
    pub host: String,
    /// Base I/O port for index/data registers (default 0x70).
    #[serde(default = "default_cmos_base")]
    pub base: u16,
    /// Optional guest memory size override; defaults to the domain boot memory.
    #[serde(default)]
    pub memory_size: Option<u64>,
}

fn default_cmos_base() -> u16 {
    0x70
}

fn validate_cmos_config(config: &CmosConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("CMOS requires a non-empty host".to_string());
    }
    if config.base == 0xffff {
        return Err("CMOS base must leave two ports".to_string());
    }
    Ok(())
}

pub(crate) struct CmosPort {
    pub(crate) base: u16,
    pub(crate) cmos: Arc<Mutex<Cmos>>,
}

impl IoPortDevice for CmosPort {
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool {
        let offset = port.wrapping_sub(self.base);
        if offset > 1 {
            return false;
        }
        let cmos = self.cmos.lock_or_recover();
        let value = if offset == 0 {
            cmos.index
        } else {
            cmos.read_data()
        };
        data.fill(value);
        true
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        let offset = port.wrapping_sub(self.base);
        if offset > 1 {
            return false;
        }
        let Some(&value) = data.first() else {
            return true;
        };
        let mut cmos = self.cmos.lock_or_recover();
        if offset == 0 {
            cmos.write_index(value);
        } else {
            cmos.write_data(value);
        }
        true
    }
}

pub struct CmosUnit {
    id: UnitId,
    host_id: String,
    base: u16,
    cmos: Arc<Mutex<Cmos>>,
    services: SharedServices,
}

impl Unit for CmosUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        CMOS_KIND
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx) -> RhetResult<()> {
        let host = resolve_host(&self.services, &self.host_id)?;
        host.attach_pio(
            self.base,
            2,
            Arc::new(CmosPort {
                base: self.base,
                cmos: Arc::clone(&self.cmos),
            }),
        )
    }
}

rhetsim_kit::unit::unit_capabilities! {
    CmosUnit {
    }
}

pub(super) fn build_cmos_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(CMOS_KIND, ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<CmosUnit>()
        .roles(&[ComponentRole::MmioDevice])
        .config::<CmosConfig>()
        .unit_factory(|ctx| {
            let config = ctx.config::<CmosConfig>()?;
            let memory_size = config
                .memory_size
                .or_else(|| {
                    ctx.boot
                        .and_then(|boot| boot.desc.memory)
                        .map(|memory| memory.size)
                })
                .unwrap_or(64 * 1024 * 1024);
            Ok(Box::new(CmosUnit {
                id: ctx.id.clone(),
                host_id: config.host,
                base: config.base,
                cmos: Arc::new(Mutex::new(Cmos::new(memory_size as usize))),
                services: ctx.services.clone(),
            }))
        })
        .build()
}
