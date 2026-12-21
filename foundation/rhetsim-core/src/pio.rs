//! I/O port bus contract for legacy port-mapped devices (x86 PIO).
//!
//! A machine core owns one [`PioBus`]; device units register byte ranges on it
//! and the core dispatches guest I/O-port exits to the registered devices.
//! Two devices may claim overlapping ranges when their access semantics
//! differ (for example byte reset writes at 0xCF9 and dword PCI config writes
//! at 0xCF8); the bus tries each matching device until one reports handled.

use crate::error::{OmniError, OmniResult};
use crate::sync::RwLockExt;
use std::sync::{Arc, RwLock};

/// Power transition requested by a port-mapped device (S5 / reset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PioPowerAction {
    /// Guest requested power off (ACPI S5 / reset-register poweroff).
    PowerOff,
    /// Guest requested a hard reset/reboot.
    Reset,
}

/// One device attached to the I/O port space.
///
/// `port` is the absolute 16-bit I/O port and `data` holds the transferred
/// bytes starting at `port`. A multi-byte or string I/O access can start at
/// any port inside a registered range and may span beyond its end (for
/// example the fw_cfg data port). The methods return `true` when the device
/// handled the access and `false` to let another overlapping device try (or
/// for the machine core to treat the access as unhandled).
pub trait IoPortDevice: Send + Sync {
    /// Handle an I/O read from `port`.
    fn pio_read(&self, port: u16, data: &mut [u8]) -> bool;
    /// Handle an I/O write to `port`.
    fn pio_write(&self, port: u16, data: &[u8]) -> bool;
}

struct PioRegion {
    start: u32,
    end: u32,
    device: Arc<dyn IoPortDevice>,
}

/// Port-mapped I/O bus with range registration and ordered dispatch.
#[derive(Default)]
pub struct PioBus {
    regions: RwLock<Vec<PioRegion>>,
}

impl PioBus {
    /// Create an empty PIO bus.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach `device` for `[base, base + size)` in the 16-bit port space.
    pub fn attach(&self, base: u16, size: u16, device: Arc<dyn IoPortDevice>) -> OmniResult<()> {
        if size == 0 {
            return Err(OmniError::InvalidConfig(
                "PIO region size must be non-zero".into(),
            ));
        }
        let start = u32::from(base);
        let end = start + u32::from(size);
        if end > 0x1_0000 {
            return Err(OmniError::InvalidConfig(format!(
                "PIO region {base:#x}+{size:#x} exceeds the 16-bit port space"
            )));
        }
        let mut regions = self.regions.write_or_recover();
        regions.push(PioRegion { start, end, device });
        Ok(())
    }

    /// Dispatch an I/O read. Returns `false` when no device handled it.
    pub fn read(&self, port: u16, data: &mut [u8]) -> bool {
        let devices: Vec<Arc<dyn IoPortDevice>> = self
            .regions
            .read_or_recover()
            .iter()
            .filter(|region| region.covers(port))
            .map(|region| Arc::clone(&region.device))
            .collect();
        for device in devices {
            if device.pio_read(port, data) {
                return true;
            }
        }
        false
    }

    /// Dispatch an I/O write. Returns `false` when no device handled it.
    pub fn write(&self, port: u16, data: &[u8]) -> bool {
        let devices: Vec<Arc<dyn IoPortDevice>> = self
            .regions
            .read_or_recover()
            .iter()
            .filter(|region| region.covers(port))
            .map(|region| Arc::clone(&region.device))
            .collect();
        for device in devices {
            if device.pio_write(port, data) {
                return true;
            }
        }
        false
    }

    /// Number of registered regions.
    pub fn region_count(&self) -> usize {
        self.regions.read_or_recover().len()
    }
}

impl PioRegion {
    fn covers(&self, port: u16) -> bool {
        let port = u32::from(port);
        port >= self.start && port < self.end
    }
}

impl std::fmt::Debug for PioBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PioBus")
            .field("regions", &self.region_count())
            .finish()
    }
}

/// Host machine interface for attaching port-mapped devices and requesting
/// machine-level side effects (IRQ lines, S5 poweroff, reset).
pub trait PioHost: Send + Sync {
    /// Attach `device` to `[base, base + size)` on this host's PIO bus.
    fn attach_pio(&self, base: u16, size: u16, device: Arc<dyn IoPortDevice>) -> OmniResult<()>;
    /// Drive one IRQ/GSI line level.
    fn set_irq_line(&self, line: u32, level: bool) -> OmniResult<()>;
    /// Request a machine power transition from a port device.
    fn request_power(&self, action: PioPowerAction) -> OmniResult<()>;
}

/// Type-erased wrapper exposed through a typed `shared::<PioHostHandle>()` handle when a unit hosts
/// a PIO bus.
#[derive(Clone)]
pub struct PioHostHandle(pub Arc<dyn PioHost>);

impl PioHostHandle {
    /// Wrap a host implementation for exposure through a typed shared handle.
    pub fn erase(host: Arc<dyn PioHost>) -> Arc<dyn std::any::Any + Send + Sync> {
        Arc::new(Self(host))
    }
}
