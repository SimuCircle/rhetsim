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

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::ComponentClassBuilder;
use rhetsim_kit::class::ModelDesc;
use rhetsim_kit::{ComponentCategory, ComponentClass, ComponentError, ComponentRole};
use std::sync::Arc;

/// Typed manifest configuration for the K230 CSI block.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct CsiConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
}

/// Typed manifest configuration for the K230 ISP block.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct IspConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
    /// DMA initiator id (defaults to 5).
    #[serde(default)]
    pub initiator_id: Option<u32>,
}

/// Typed manifest configuration for the K230 VSE/Dewarp block.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct VseConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
    /// DMA initiator id (defaults to 4).
    #[serde(default)]
    pub initiator_id: Option<u32>,
}

/// Typed manifest configuration for the K230 DSI host.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct DsiConfig {
    /// Legacy address hint; the memory map owns placement.
    #[serde(default)]
    pub base: Option<u64>,
}

fn functional_class(
    kind: &str,
    category: ComponentCategory,
    roles: &[ComponentRole],
) -> ComponentClassBuilder {
    ComponentClass::builder(kind, category)
        .version(env!("CARGO_PKG_VERSION"))
        .roles(roles)
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)])
}

/// Component class metadata and factory for the K230 CSI block.
pub fn csi_class() -> Result<ComponentClass, ComponentError> {
    functional_class(
        "rhetsim-io-k230-csi",
        ComponentCategory::Io,
        &[ComponentRole::MmioDevice],
    )
    .unit_caps::<K230Csi>()
    .config::<CsiConfig>()
    .unit_factory(|ctx| {
        let config = ctx.config::<CsiConfig>()?;
        let base = config.base.unwrap_or(0x9000_9000);
        Ok(Box::new(K230Csi::new(ctx.id.as_str(), base)))
    })
    .build()
}

rhetsim_kit::register_component!(csi_class, K230_CSI_CLASS_REGISTRATION);

/// Component class metadata and factory for the K230 ISP.
pub fn isp_class() -> Result<ComponentClass, ComponentError> {
    functional_class(
        "rhetsim-io-k230-isp",
        ComponentCategory::Io,
        &[ComponentRole::MmioDevice, ComponentRole::IrqSource],
    )
    .unit_caps::<K230IspUnit>()
    .config::<IspConfig>()
    .unit_factory(|ctx| {
        let config = ctx.config::<IspConfig>()?;
        let base = config.base.unwrap_or(0x9000_0000);
        let isp = Arc::new(K230Isp::new(ctx.id.as_str(), base));
        isp.set_initiator(config.initiator_id.unwrap_or(5));
        Ok(Box::new(K230IspUnit::new(isp)))
    })
    .build()
}

rhetsim_kit::register_component!(isp_class, K230_ISP_CLASS_REGISTRATION);

/// Component class metadata and factory for the K230 VSE.
pub fn vse_class() -> Result<ComponentClass, ComponentError> {
    functional_class(
        "rhetsim-io-k230-vse",
        ComponentCategory::Io,
        &[ComponentRole::MmioDevice, ComponentRole::IrqSource],
    )
    .unit_caps::<K230VseUnit>()
    .config::<VseConfig>()
    .unit_factory(|ctx| {
        let config = ctx.config::<VseConfig>()?;
        let base = config.base.unwrap_or(0x9000_8000);
        let vse = Arc::new(K230Vse::new(ctx.id.as_str(), base));
        vse.set_initiator(config.initiator_id.unwrap_or(4));
        Ok(Box::new(K230VseUnit::new(vse)))
    })
    .build()
}

rhetsim_kit::register_component!(vse_class, K230_VSE_CLASS_REGISTRATION);

/// Component class metadata and factory for the K230 DSI host.
pub fn dsi_class() -> Result<ComponentClass, ComponentError> {
    functional_class(
        "rhetsim-io-k230-dsi",
        ComponentCategory::Io,
        &[ComponentRole::MmioDevice],
    )
    .unit_caps::<K230Dsi>()
    .config::<DsiConfig>()
    .unit_factory(|ctx| {
        let config = ctx.config::<DsiConfig>()?;
        let base = config.base.unwrap_or(0x9085_0000);
        Ok(Box::new(K230Dsi::new(ctx.id.as_str(), base)))
    })
    .build()
}

rhetsim_kit::register_component!(dsi_class, K230_DSI_CLASS_REGISTRATION);
