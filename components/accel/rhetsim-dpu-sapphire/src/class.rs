//! Component classes for the heterogeneous RISC-V PCIe endpoint.
//!
//! `rhetsim-dpu-sapphire` is the composite endpoint owner declared in the host
//! domain. Its Rust composite factory generates the child domain with real
//! CPU, DRAM, CLINT, PLIC, UART, virtio SRAM and bridge/service units from the
//! instance's `DpuConfig`. The root endpoint attaches its PCIe functions to
//! the host root complex and reaches child resources through [`DpuBridge`].

use crate::bridge::DpuBridge;
use crate::endpoint::{DpuEndpointUnit, PreparedDpu};
use crate::regs::*;
use crate::units::{DOORBELL_KIND, HOSTWIN_KIND, SERVICE_KIND};
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::class::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, CompositeClassDesc,
    CompositeExpandCtx, CompositePortDesc, ModelDesc,
};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::unit::Unit;
use rhetsim_kit::BoundaryKind;
use rhetsim_kit::ComponentBuildCtx;
use rhetsim_kit::ComponentConfig;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use crate::units::{
    dpu_doorbell_class, dpu_hostwin_class, dpu_service_class, dpu_soc_class, DpuDoorbellUnit,
    DpuHostWindowUnit, DpuServiceUnit, DpuSocUnit,
};

/// Manifest kind of the PCIe endpoint composite owner.
pub const KIND: &str = "rhetsim-dpu-sapphire";
/// Manifest kind of the child-domain bridge anchor unit.
pub const SOC_KIND: &str = "rhetsim-dpu-sapphire-soc";

/// Port suffix of the composite-owned `pcie_function` boundary.
pub const PCIE_PORT_SUFFIX: &str = "pf";
/// Child-domain unit id used as the PCIe function side view.
pub const CHILD_VIEW_ID: &str = "soc0";

/// Files in an inner OS bundle directory.
const INNER_OS_FW_FILE: &str = "fw_jump.bin";
const INNER_OS_KERNEL_FILE: &str = "Image";
const INNER_OS_DTB_FILE: &str = "inner.dtb";
const INNER_OS_INITRD_FILE: &str = "initramfs.cpio";

/// Typed manifest configuration for the PCIe endpoint owner.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
#[config(validate = "validate_dpu_config")]
pub struct DpuConfig {
    /// Machine-core host unit id.
    pub host: String,
    /// Inner OpenSBI/Linux bundle directory.
    #[serde(default)]
    pub inner_os: Option<String>,
    /// Inner UART log path (default: stdout).
    #[serde(default)]
    pub inner_uart_log: Option<String>,
    /// FIFO for host keyboard input to the inner UART.
    #[serde(default)]
    pub inner_uart_input: Option<String>,
    /// Bare-metal inner firmware path.
    #[serde(default)]
    pub firmware: Option<String>,
    /// Back the endpoint virtio-blk function with the inner Linux service.
    #[serde(default)]
    pub virtio_inner: bool,
    /// Attach the endpoint virtio-blk function (SRAM-backed by default).
    #[serde(default)]
    pub virtio_blk: bool,
    /// Give the endpoint to vp-vdpa/virtio_vdpa (implies inner, blk, iommu).
    #[serde(default)]
    pub vdpa: bool,
    /// Optional virtio-iommu unit id bound to the endpoint.
    #[serde(default)]
    pub iommu: Option<String>,
    /// Virtio-net backend for the SR-IOV VFs.
    #[serde(default)]
    pub vf_net: Option<String>,
}

fn validate_dpu_config(config: &DpuConfig) -> Result<(), String> {
    if config.host.is_empty() {
        return Err("rhetsim-dpu-sapphire requires a non-empty host".to_string());
    }
    if config.iommu.as_deref().is_some_and(str::is_empty) {
        return Err("rhetsim-dpu-sapphire iommu must not be empty".to_string());
    }
    if config.inner_os.as_deref().is_some_and(str::is_empty) {
        return Err("rhetsim-dpu-sapphire inner_os must not be empty".to_string());
    }
    if config.inner_uart_input.is_some() && config.inner_os.is_none() {
        return Err("inner_uart_input requires inner_os".to_string());
    }
    if config.inner_uart_log.is_some() && config.inner_os.is_none() {
        return Err("inner_uart_log requires inner_os".to_string());
    }
    if config.virtio_inner && config.inner_os.is_none() {
        return Err("virtio_inner requires inner_os".to_string());
    }
    if config.vdpa && config.inner_os.is_none() {
        return Err("vdpa requires inner_os".to_string());
    }
    if config.vdpa && config.iommu.is_none() {
        return Err("vdpa requires a virtio-iommu binding (`iommu = \"...\"`)".to_string());
    }
    let effective_virtio_blk = config.virtio_blk || config.virtio_inner || config.vdpa;
    if config.iommu.is_some() && !effective_virtio_blk {
        return Err("iommu requires virtio_blk, virtio_inner or vdpa on the endpoint".to_string());
    }
    if let Some(value) = &config.vf_net {
        if rhetsim_virtio_api::NetBackendKind::parse(value).is_none() {
            return Err(format!(
                "invalid vf_net '{value}' (null, loopback, user/slirp, tap, socket-*)"
            ));
        }
    }
    Ok(())
}

fn parse_dpu_config(value: &serde_json::Value) -> RhetResult<DpuConfig> {
    let empty = serde_json::Value::Object(serde_json::Map::new());
    let raw = if value.is_null() { &empty } else { value };
    let config: DpuConfig = serde_json::from_value(raw.clone())
        .map_err(|error| RhetError::InvalidConfig(format!("invalid DPU config: {error}")))?;
    config.validate().map_err(RhetError::InvalidConfig)?;
    Ok(config)
}

/// Typed manifest configuration for the child-domain bridge units (empty).
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct DpuSocConfig {}

fn boot_assets_json(config: &DpuConfig) -> RhetResult<serde_json::Value> {
    if let Some(dir) = &config.inner_os {
        let dir = Path::new(dir);
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
        return Ok(serde_json::json!({
            "firmware": path(INNER_OS_FW_FILE),
            "firmware_addr": INNER_OS_FW_ADDR,
            "kernel": path(INNER_OS_KERNEL_FILE),
            "kernel_addr": INNER_OS_KERNEL_ADDR,
            "dtb": path(INNER_OS_DTB_FILE),
            "dtb_addr": INNER_OS_DTB_ADDR,
            "initrd": path(INNER_OS_INITRD_FILE),
            "initrd_addr": INNER_OS_INITRD_ADDR,
        }));
    }
    let firmware = config.firmware.clone().or_else(|| {
        std::env::var_os(rhetsim_kit::diag::env::RISCV_SOC_FIRMWARE)
            .map(|p| PathBuf::from(p).to_string_lossy().into_owned())
    });
    match firmware {
        Some(firmware) => Ok(serde_json::json!({
            "firmware": firmware,
            "firmware_addr": INNER_DRAM_BASE,
        })),
        None => Ok(serde_json::Value::Null),
    }
}

/// Rust factory generating the real-unit child domain from `DpuConfig`.
pub fn dpu_child_domain(ctx: &CompositeExpandCtx<'_>) -> RhetResult<serde_json::Value> {
    let config = parse_dpu_config(ctx.config)?;
    let inner_os = config.inner_os.is_some();
    let dram_size = if inner_os {
        INNER_OS_DRAM_SIZE as u64
    } else {
        INNER_DRAM_SIZE as u64
    };
    let virtio_inner = config.virtio_inner || config.vdpa;
    let mut units = vec![
        serde_json::json!({ "id": CHILD_VIEW_ID, "kind": SOC_KIND }),
        serde_json::json!({ "id": "service0", "kind": SERVICE_KIND }),
        serde_json::json!({ "id": "doorbell0", "kind": DOORBELL_KIND }),
        serde_json::json!({
            "id": "dram0",
            "kind": "rhetsim-mem-dram",
            "config": { "base": INNER_DRAM_BASE, "size": dram_size }
        }),
        serde_json::json!({
            "id": "clint0",
            "kind": "rhetsim-intc-clint",
            "config": { "base": CLINT_BASE, "num_harts": HART_COUNT }
        }),
        serde_json::json!({
            "id": "plic0",
            "kind": "rhetsim-intc-plic",
            "config": {
                "base": PLIC_BASE,
                "num_sources": PLIC_SOURCES,
                "num_contexts": PLIC_CONTEXTS
            }
        }),
        serde_json::json!({ "id": "uart0", "kind": "rhetsim-io-uart" }),
        serde_json::json!({
            "id": "virtio_sram0",
            "kind": "rhetsim-mem-sram",
            "config": { "base": VIRTIO_SRAM_BASE, "size": VIRTIO_SRAM_SIZE as u64 }
        }),
    ];
    for hart in 0..HART_COUNT {
        units.push(serde_json::json!({
            "id": format!("cpu{hart}"),
            "kind": "rhetsim-cpu-riscv",
            "config": { "mem_base": INNER_DRAM_BASE }
        }));
    }
    let mut targets = vec![
        serde_json::json!({ "unit": "dram0", "base": INNER_DRAM_BASE, "size": dram_size }),
        serde_json::json!({ "unit": "clint0", "base": CLINT_BASE, "size": serde_json::Value::Null }),
        serde_json::json!({ "unit": "plic0", "base": PLIC_BASE, "size": serde_json::Value::Null }),
        serde_json::json!({ "unit": "uart0", "base": UART_BASE, "size": serde_json::Value::Null }),
        serde_json::json!({ "unit": "virtio_sram0", "base": VIRTIO_SRAM_BASE, "size": VIRTIO_SRAM_SIZE as u64 }),
        serde_json::json!({ "unit": "doorbell0", "base": DOORBELL_BASE, "size": DOORBELL_SIZE }),
    ];
    if virtio_inner {
        units.push(serde_json::json!({ "id": "hostwin0", "kind": HOSTWIN_KIND }));
        targets.push(serde_json::json!({
            "unit": "hostwin0",
            "base": HOST_WINDOW_BASE,
            "size": serde_json::Value::Null
        }));
    }
    let initiators: Vec<String> = (0..HART_COUNT).map(|hart| format!("cpu{hart}")).collect();
    let boot = boot_assets_json(&config)?;
    let mut domain = serde_json::json!({
        "execution": { "local": "free_running" },
        "units": units,
        "buses": [
            {
                "kind": "mem",
                "id": "soc-bus",
                "overlap": false,
                "initiators": initiators,
                "targets": targets
            },
            {
                "kind": "irq",
                "id": "soc-irq",
                "connections": [
                    { "from": "uart0", "to": "plic0", "port": "irq", "irq": UART_PLIC_IRQ }
                ]
            }
        ]
    });
    if !boot.is_null() {
        domain["boot"] = boot;
    }
    Ok(domain)
}

/// Child domain and `pcie_function` port generated for every endpoint owner.
pub fn composite_desc() -> CompositeClassDesc {
    CompositeClassDesc {
        child_domain: serde_json::Value::Null,
        child_domain_factory: Some(Arc::new(dpu_child_domain)),
        ports: vec![CompositePortDesc {
            child_view: Some(CHILD_VIEW_ID.to_string()),
            ..CompositePortDesc::new(PCIE_PORT_SUFFIX, BoundaryKind::PcieFunction)
        }],
    }
}

fn resolve(manifest_dir: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        manifest_dir.join(path)
    }
}

fn composite_child_id(domain: &rhetsim_kit::registry::DomainPath, unit: &str) -> String {
    if domain.is_root() {
        unit.to_string()
    } else {
        format!("{}.{}", domain.as_str(), unit)
    }
}

/// Component class metadata and factory for the composite endpoint owner.
pub fn dpu_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(KIND, ComponentCategory::Accelerator)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<DpuEndpointUnit>()
        .roles(&[ComponentRole::Composite])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)])
        .config::<DpuConfig>()
        .composite(composite_desc())
        .unit_factory(build_dpu_unit)
        .build()
}

fn build_dpu_unit(ctx: &ComponentBuildCtx<'_>) -> RhetResult<Box<dyn Unit>> {
    let config = parse_dpu_config(ctx.config)?;
    let inner_os = config.inner_os.is_some();
    let inner_uart_log = config
        .inner_uart_log
        .as_deref()
        .map(|path| resolve(ctx.manifest_dir, path));
    let inner_uart_input = config
        .inner_uart_input
        .as_deref()
        .map(|path| resolve(ctx.manifest_dir, path));
    let vf_net = config
        .vf_net
        .as_deref()
        .and_then(rhetsim_virtio_api::NetBackendKind::parse);
    let child_id = composite_child_id(ctx.domain, ctx.id.as_str());
    let boundary_id = format!("{child_id}.{PCIE_PORT_SUFFIX}");
    let lookup = ctx.function_reset.as_ref().ok_or_else(|| {
        RhetError::InvalidConfig(format!(
            "PCIe endpoint '{}': platform function-reset routing is unavailable",
            ctx.id
        ))
    })?;
    let flr_sink = lookup.function_reset(&boundary_id).ok_or_else(|| {
        RhetError::InvalidConfig(format!(
            "PCIe endpoint '{}': pcie_function boundary '{boundary_id}' was not realized",
            ctx.id
        ))
    })?;
    let virtio_inner = config.virtio_inner || config.vdpa;
    let virtio_blk = config.virtio_blk || virtio_inner;
    let bridge = Arc::new(DpuBridge::new(inner_os, inner_uart_log, inner_uart_input));
    ctx.services
        .replace_typed(DpuBridge::service_key(&child_id), Arc::clone(&bridge))?;
    let prepared = PreparedDpu::new(
        virtio_inner,
        virtio_blk,
        vf_net,
        flr_sink,
        ctx.timeline.clone(),
        bridge,
    );
    Ok(Box::new(DpuEndpointUnit::new(
        ctx.id.clone(),
        config.host,
        config.iommu,
        prepared,
    )))
}

rhetsim_kit::register_component!(dpu_class, DPU_CLASS_REGISTRATION);
rhetsim_kit::register_component!(dpu_soc_class, DPU_SOC_CLASS_REGISTRATION);
rhetsim_kit::register_component!(dpu_service_class, DPU_SERVICE_CLASS_REGISTRATION);
rhetsim_kit::register_component!(dpu_doorbell_class, DPU_DOORBELL_CLASS_REGISTRATION);
rhetsim_kit::register_component!(dpu_hostwin_class, DPU_HOSTWIN_CLASS_REGISTRATION);
