//! COM1 16550 UART device unit and class.

use super::*;

/// COM1 16550 UART (PIO ports base..base+8).
pub(crate) struct Com1Port {
    pub(crate) base: u16,
    pub(crate) uart: Arc<Mutex<Serial8250>>,
    pub(crate) irq: u32,
    pub(crate) host: Weak<KvmHostServices>,
}

impl Com1Port {
    fn pulse_if_asserted(&self, asserted: bool) {
        if !asserted {
            return;
        }
        let Some(host) = self.host.upgrade() else {
            return;
        };
        if !host.irqchip() {
            return;
        }
        let _ = PioHost::set_irq_line(&*host, self.irq, true);
        let _ = PioHost::set_irq_line(&*host, self.irq, false);
    }
}

impl IoPortDevice for Com1Port {
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool {
        let offset = port.wrapping_sub(self.base);
        if offset > 7 {
            return false;
        }
        let asserted = {
            let mut uart = self.uart.lock_or_recover();
            for byte in data.iter_mut() {
                *byte = uart.read(offset as u8);
            }
            uart.irq_asserted()
        };
        self.pulse_if_asserted(asserted);
        true
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        let offset = port.wrapping_sub(self.base);
        if offset > 7 {
            return false;
        }
        let asserted = {
            let mut uart = self.uart.lock_or_recover();
            for &byte in data {
                uart.write(offset as u8, byte);
            }
            uart.irq_asserted()
        };
        self.pulse_if_asserted(asserted);
        true
    }
}

/// Host console view over the COM1 UART.
struct Com1Console {
    uart: Arc<Mutex<Serial8250>>,
    irq: u32,
    host: Mutex<Weak<KvmHostServices>>,
}

impl ConsoleIo for Com1Console {
    fn take_output(&self) -> Vec<u8> {
        let mut uart = self.uart.lock_or_recover();
        uart.take_output()
    }

    fn push_input(&self, data: &[u8]) {
        let asserted = {
            let mut uart = self.uart.lock_or_recover();
            for &byte in data {
                uart.push_rx(byte);
            }
            uart.irq_asserted()
        };
        if asserted {
            let host = self.host.lock_or_recover().upgrade();
            if let Some(host) = host {
                if host.irqchip() && self.irq != 0 {
                    let _ = PioHost::set_irq_line(&*host, self.irq, true);
                }
            }
        }
    }

    fn has_input(&self) -> bool {
        self.uart.lock_or_recover().has_input()
    }

    fn set_console(&self, _enable: bool) {}

    fn set_wake_hook(&self, _hook: Option<WakeHook>) {}
}

/// COM1 16550 serial port unit configuration.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_com1_config")]
pub struct Com1Config {
    /// x86 machine-core host unit id.
    #[serde(default = "default_host")]
    pub host: String,
    /// Base I/O port (default 0x3f8).
    #[serde(default = "default_com1_base")]
    pub base: u16,
    /// ISA IRQ line (default 4).
    #[serde(default = "default_com1_irq")]
    pub irq: u32,
}

fn default_com1_base() -> u16 {
    0x3f8
}

fn default_com1_irq() -> u32 {
    4
}

fn validate_com1_config(config: &Com1Config) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("COM1 requires a non-empty host".to_string());
    }
    if config.base > 0xfff8 {
        return Err(format!(
            "COM1 base {:#x} leaves no room for eight registers",
            config.base
        ));
    }
    Ok(())
}

pub struct Com1Unit {
    id: UnitId,
    host_id: String,
    base: u16,
    irq: u32,
    uart: Arc<Mutex<Serial8250>>,
    console: Arc<Com1Console>,
    services: SharedServices,
}

impl Com1Unit {
    fn new(id: &str, config: &Com1Config, services: SharedServices) -> Self {
        let uart = Arc::new(Mutex::new(Serial8250::new()));
        let console = Arc::new(Com1Console {
            uart: Arc::clone(&uart),
            irq: config.irq,
            host: Mutex::new(Weak::new()),
        });
        Self {
            id: UnitId::new(id),
            host_id: config.host.clone(),
            base: config.base,
            irq: config.irq,
            uart,
            console,
            services,
        }
    }
}

impl Unit for Com1Unit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        COM1_KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }

    fn console_io(&self) -> Option<Arc<dyn ConsoleIo>> {
        Some(Arc::clone(&self.console) as Arc<dyn ConsoleIo>)
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx) -> OmniResult<()> {
        let host = resolve_host(&self.services, &self.host_id)?;
        host.set_console_uart(Arc::clone(&self.uart));
        {
            let mut slot = self.console.host.lock_or_recover();
            *slot = Arc::downgrade(&host);
        }
        let host_ref = Arc::downgrade(&host);
        host.attach_pio(
            self.base,
            8,
            Arc::new(Com1Port {
                base: self.base,
                uart: Arc::clone(&self.uart),
                irq: self.irq,
                host: host_ref,
            }),
        )
    }

    fn reset(&mut self) -> OmniResult<()> {
        {
            let mut uart = self.uart.lock_or_recover();
            uart.reset();
        }
        Ok(())
    }
}

pub(super) fn build_com1_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(COM1_KIND, ComponentCategory::Char)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
        .roles(&[ComponentRole::MmioDevice, ComponentRole::Console])
        .config::<Com1Config>()
        .unit_factory(|ctx| {
            let config = ctx.config::<Com1Config>()?;
            Ok(Box::new(Com1Unit::new(
                ctx.id.as_str(),
                &config,
                ctx.services.clone(),
            )))
        })
        .build()
}
