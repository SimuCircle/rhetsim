//! K230 media pipeline models: CSI/VI, ISP and the DeWarp/VSE frame writer.
//!
//! The units are functional register files.  The VSE additionally observes
//! the output-channel buffer programming and writes deterministic synthetic
//! frames into the programmed VB buffers, raising the frame-done interrupt
//! the kernel uses to enqueue them.

pub mod csi;
pub mod dsi;
pub mod frame;
pub mod isp;
pub mod regfile;
pub mod vse;

pub use csi::K230Csi;
pub use dsi::K230Dsi;
pub use isp::{K230Isp, K230IspUnit};
pub use vse::{K230Vse, K230VseUnit};

use rhetsim_component::rhetsim_core::unit::UnitCaps;
use rhetsim_component::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use std::sync::Arc;
pub fn register() {}

/// Component class metadata and factory for the K230 CSI block.
pub fn csi_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-k230-csi", ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE)
        .roles(&[ComponentRole::MmioDevice])
        .unit_factory(|ctx| {
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x9000_9000);
            Ok(Box::new(K230Csi::new(ctx.id.as_str(), base)))
        })
        .build()
}

rhetsim_component::register_component!(csi_class, K230_CSI_CLASS_REGISTRATION);

/// Component class metadata and factory for the K230 ISP.
pub fn isp_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-k230-isp", ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
        .roles(&[ComponentRole::MmioDevice, ComponentRole::IrqSource])
        .unit_factory(|ctx| {
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x9000_0000);
            let isp = Arc::new(K230Isp::new(ctx.id.as_str(), base));
            let initiator = ctx
                .config
                .get("initiator_id")
                .and_then(|value| value.as_u64())
                .unwrap_or(5) as u32;
            isp.set_initiator(initiator);
            Ok(Box::new(K230IspUnit::new(isp)))
        })
        .build()
}

rhetsim_component::register_component!(isp_class, K230_ISP_CLASS_REGISTRATION);

/// Component class metadata and factory for the K230 VSE.
pub fn vse_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-k230-vse", ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE)
        .roles(&[ComponentRole::MmioDevice, ComponentRole::IrqSource])
        .unit_factory(|ctx| {
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x9000_8000);
            let vse = Arc::new(K230Vse::new(ctx.id.as_str(), base));
            let initiator = ctx
                .config
                .get("initiator_id")
                .and_then(|value| value.as_u64())
                .unwrap_or(4) as u32;
            vse.set_initiator(initiator);
            Ok(Box::new(K230VseUnit::new(vse)))
        })
        .build()
}

rhetsim_component::register_component!(vse_class, K230_VSE_CLASS_REGISTRATION);

/// Component class metadata and factory for the K230 DSI host.
pub fn dsi_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-k230-dsi", ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::ADDRESSABLE)
        .roles(&[ComponentRole::MmioDevice])
        .unit_factory(|ctx| {
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0x9085_0000);
            Ok(Box::new(K230Dsi::new(ctx.id.as_str(), base)))
        })
        .build()
}

rhetsim_component::register_component!(dsi_class, K230_DSI_CLASS_REGISTRATION);
