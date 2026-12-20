//! Shared x86 host service, device state and exit-sink fixtures.

use super::*;

pub(crate) fn default_host() -> String {
    "cpu0".to_string()
}

pub(crate) fn kvm_host_service_key(host_id: &str) -> String {
    format!("kvm.host:{host_id}")
}

/// Host-bound service published by the x86 machine core for device units.
#[derive(Clone)]
pub(crate) struct KvmHostService(pub Arc<KvmHostServices>);

/// Marker configuration published by the KVM service unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KvmServiceConfig {
    pub irqchip: bool,
    pub pit: bool,
}

impl Default for KvmServiceConfig {
    fn default() -> Self {
        Self {
            irqchip: true,
            pit: true,
        }
    }
}

/// Resolve the x86 machine host service from `services`.
pub(crate) fn resolve_host(
    services: &SharedServices,
    host_id: &str,
) -> OmniResult<Arc<KvmHostServices>> {
    services
        .get_typed::<KvmHostService>(&kvm_host_service_key(host_id))
        .map(|service| Arc::clone(&service.0))
        .ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "x86 device requires machine host '{host_id}' exposing KVM attach services"
            ))
        })
}

/// Shared state for PM timer / SMI / S5 / reset / power requests.
pub(crate) struct KvmSharedState {
    acpi_enabled: AtomicBool,
    pm_start: Mutex<Instant>,
    power_request: Mutex<Option<PioPowerAction>>,
}

impl KvmSharedState {
    pub(crate) fn new() -> Self {
        Self {
            acpi_enabled: AtomicBool::new(false),
            pm_start: Mutex::new(Instant::now()),
            power_request: Mutex::new(None),
        }
    }

    pub(crate) fn reset(&self) {
        self.acpi_enabled.store(false, Ordering::Relaxed);
        {
            let mut start = self.pm_start.lock_or_recover();
            *start = Instant::now();
        }
        {
            let mut request = self.power_request.lock_or_recover();
            *request = None;
        }
    }

    pub(crate) fn acpi_enabled(&self) -> bool {
        self.acpi_enabled.load(Ordering::Relaxed)
    }

    pub(crate) fn set_acpi_enabled(&self, enabled: bool) {
        self.acpi_enabled.store(enabled, Ordering::Relaxed);
    }

    pub(crate) fn pm_ticks(&self) -> u32 {
        let elapsed = self.pm_start.lock_or_recover().elapsed();
        (elapsed.as_nanos().saturating_mul(3_579_545) / 1_000_000_000) as u32
    }

    pub(crate) fn request_power(&self, action: PioPowerAction) {
        {
            let mut request = self.power_request.lock_or_recover();
            *request = Some(action);
        }
    }

    pub(crate) fn take_power_request(&self) -> Option<PioPowerAction> {
        self.power_request.lock_or_recover().take()
    }
}

/// Pending generic exit request exposed by a legacy x86 power/reset device.
#[derive(Default)]
pub(crate) struct DeviceExitSink {
    request: Mutex<Option<ExitRequest>>,
}

impl DeviceExitSink {
    pub(crate) fn request(&self, kind: ExitKind) {
        let mut slot = self.request.lock_or_recover();
        if slot.is_none() {
            *slot = Some(ExitRequest { kind, code: None });
        }
    }

    pub(crate) fn clear(&self) {
        *self.request.lock_or_recover() = None;
    }
}

impl ShutdownSink for DeviceExitSink {
    fn take_exit_request(&self) -> Option<ExitRequest> {
        self.request.lock_or_recover().take()
    }
}
