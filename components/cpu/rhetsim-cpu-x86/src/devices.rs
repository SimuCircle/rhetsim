//! x86 machine devices as real generator/ComponentClass units.
//!
//! The KVM machine core exposes a PIO bus and host attach service; every
//! legacy x86 device (COM1, CMOS/RTC, PM timer, SMI, S5, reset, fw_cfg, KVM
//! kernel service and the PCI host bridge) is a manifest-declared unit.

use crate::fwcfg::FwCfg;
use crate::kvm::KvmHostServices;
use crate::uart::Serial8250;
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::host::{ConsoleIo, ExitKind, ExitRequest, ShutdownSink};
use rhetsim_kit::pio::{IoPortDevice, PioHost, PioPowerAction};
use rhetsim_kit::rhetsim_core::irq::IrqSink;
use rhetsim_kit::service::SharedServices;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_kit::wake::WakeHook;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use rhetsim_pci::PciHost;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

pub const KVM_SERVICE_KIND: &str = "rhetsim-x86-kvm-service";
pub const COM1_KIND: &str = "rhetsim-x86-com1";
pub const CMOS_KIND: &str = "rhetsim-x86-cmos";
pub const PM_TIMER_KIND: &str = "rhetsim-x86-pm-timer";
pub const SMI_KIND: &str = "rhetsim-x86-smi";
pub const S5_KIND: &str = "rhetsim-x86-s5";
pub const RESET_KIND: &str = "rhetsim-x86-reset";
pub const FW_CFG_KIND: &str = "rhetsim-x86-fw-cfg";

const KVM_SERVICE_CONFIG_PREFIX: &str = "kvm.service:";

mod cmos;
mod com1;
mod common;
mod fw_cfg;
mod kvm_service;
mod pm_timer;
mod reset;
mod s5;
mod smi;
mod standalone;

pub(crate) use common::{
    default_host, resolve_host, DeviceExitSink, KvmHostService, KvmServiceConfig, KvmSharedState,
};
pub(crate) use standalone::install_standalone_devices;

rhetsim_kit::register_component!(com1::build_com1_class, X86_COM1_CLASS_REGISTRATION);
rhetsim_kit::register_component!(cmos::build_cmos_class, X86_CMOS_CLASS_REGISTRATION);
rhetsim_kit::register_component!(
    pm_timer::build_pm_timer_class,
    X86_PM_TIMER_CLASS_REGISTRATION
);
rhetsim_kit::register_component!(smi::build_smi_class, X86_SMI_CLASS_REGISTRATION);
rhetsim_kit::register_component!(s5::build_s5_class, X86_S5_CLASS_REGISTRATION);
rhetsim_kit::register_component!(reset::build_reset_class, X86_RESET_CLASS_REGISTRATION);
rhetsim_kit::register_component!(fw_cfg::build_fw_cfg_class, X86_FW_CFG_CLASS_REGISTRATION);
rhetsim_kit::register_component!(
    kvm_service::build_kvm_service_class,
    X86_KVM_SERVICE_CLASS_REGISTRATION
);

/// Read the KVM service configuration published for `host_id`.
pub(crate) fn service_config(services: &SharedServices, host_id: &str) -> Option<KvmServiceConfig> {
    services
        .get_typed::<KvmServiceConfig>(&format!("{KVM_SERVICE_CONFIG_PREFIX}{host_id}"))
        .map(|config| *config)
}
