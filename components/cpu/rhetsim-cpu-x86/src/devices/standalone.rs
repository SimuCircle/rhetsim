//! Legacy PCI decoder and standalone device installation.

use super::cmos::{Cmos, CmosPort};
use super::com1::Com1Port;
use super::fw_cfg::FwCfgPort;
use super::power::{PmTimerPort, ResetPort, S5Port, SmiPort};
use super::*;

/// Legacy CF8/CFC PCI config decoder used by standalone KvmCpu instances.
struct LegacyPciPort {
    host: Arc<Mutex<PciHost>>,
}

impl IoPortDevice for LegacyPciPort {
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool {
        let mut host = self.host.lock_or_recover();
        host.io_read(port, data)
    }

    fn pio_write(&self, port: u16, data: &[u8]) -> bool {
        if port == 0xcf9 && data.len() == 1 {
            return false;
        }
        let mut host = self.host.lock_or_recover();
        host.io_write(port, data)
    }
}

/// Attach the default legacy device set for standalone `KvmCpu` constructors.
///
/// Platform manifests never call this: they realize the explicit x86 machine
/// device units instead.
pub(crate) fn install_standalone_devices(host: &Arc<KvmHostServices>, memory_size: usize) {
    let host_ref = host.as_ref();
    let uart = Arc::new(Mutex::new(Serial8250::new()));
    host.set_console_uart(Arc::clone(&uart));
    let _ = host_ref.attach_pio(
        0x3f8,
        8,
        Arc::new(Com1Port {
            base: 0x3f8,
            uart,
            irq: 4,
            host: Arc::downgrade(host),
        }),
    );
    let cmos = Arc::new(Mutex::new(Cmos::new(memory_size)));
    let _ = host_ref.attach_pio(0x70, 2, Arc::new(CmosPort { base: 0x70, cmos }));
    let state = host.shared_state();
    let _ = host_ref.attach_pio(
        0x600,
        0x10,
        Arc::new(PmTimerPort {
            base: 0x600,
            state: Arc::clone(&state),
        }),
    );
    let _ = host_ref.attach_pio(
        0xb2,
        1,
        Arc::new(SmiPort {
            base: 0xb2,
            state: Arc::clone(&state),
        }),
    );
    let _ = host_ref.attach_pio(
        0x604,
        4,
        Arc::new(S5Port {
            port: 0x604,
            state: Arc::clone(&state),
            exit: Arc::new(DeviceExitSink::default()),
        }),
    );
    let reset = Arc::new(ResetPort {
        port: 0xcf9,
        keyboard_port: Some(0x64),
        state,
        exit: Arc::new(DeviceExitSink::default()),
    });
    let _ = host_ref.attach_pio(0xcf9, 1, Arc::clone(&reset) as Arc<dyn IoPortDevice>);
    let _ = host_ref.attach_pio(0x64, 1, reset);
    let fw_cfg = Arc::new(Mutex::new(FwCfg::new()));
    host.set_fw_cfg(Arc::clone(&fw_cfg));
    let _ = host_ref.attach_pio(
        crate::fwcfg::SELECTOR_PORT,
        crate::fwcfg::IO_PORT_SIZE,
        Arc::new(FwCfgPort { fw_cfg }),
    );
    let _ = host_ref.attach_pio(
        0xcf8,
        8,
        Arc::new(LegacyPciPort {
            host: Arc::clone(&host.pci),
        }),
    );
}
