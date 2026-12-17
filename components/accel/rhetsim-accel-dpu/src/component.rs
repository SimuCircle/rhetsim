//! Component classes for the heterogeneous RISC-V PCIe endpoint.
//!
//! `rhetsim-accel-dpu` is the composite endpoint owner declared in the host
//! domain. Its Rust composite factory generates the child domain with real
//! CPU, DRAM, CLINT, PLIC, UART, virtio SRAM and bridge/service units from the
//! instance's `DpuConfig`. The root endpoint attaches its PCIe functions to
//! the host root complex and reaches child resources through [`DpuBridge`].

use crate::blk::SramVirtioBlk;
use crate::bridge::DpuBridge;
use crate::regs::*;
use crate::units::{DOORBELL_KIND, HOSTWIN_KIND, SERVICE_KIND};
use crate::{RiscvSocDevice, RiscvSocOptions, VfNetConfig};
use rhetsim_component::class::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, CompositeClassDesc,
    CompositeExpandCtx, CompositePortDesc, ModelDesc,
};
use rhetsim_component::rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_component::rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_component::rhetsim_core::function_reset::FunctionResetSink;
use rhetsim_component::rhetsim_core::iommu::IommuAccess;
use rhetsim_component::rhetsim_core::mem::GuestMem;
use rhetsim_component::rhetsim_core::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_component::BoundaryKind;
use rhetsim_component::ComponentBuildCtx;
use rhetsim_component::ComponentConfig;
use rhetsim_pci::PciFunction;
use rhetsim_virtio_api::host::{find_virtio_pci_host, PcieEndpointAttach, PcieEndpointContext};
use rhetsim_virtio_api::iommu::AccessPlatformBackend;
use rhetsim_virtio_api::{virtio_function, VirtioBackend, VirtioDesc, VirtioPciFunction};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub use crate::units::{
    dpu_doorbell_class, dpu_hostwin_class, dpu_service_class, dpu_soc_class, DpuDoorbellUnit,
    DpuHostWindowUnit, DpuServiceUnit, DpuSocUnit,
};

/// Manifest kind of the PCIe endpoint composite owner.
pub const KIND: &str = "rhetsim-accel-dpu";
/// Manifest kind of the child-domain bridge anchor unit.
pub const SOC_KIND: &str = "rhetsim-accel-dpu-soc";

/// Port suffix of the composite-owned `pcie_function` boundary.
const PCIE_PORT_SUFFIX: &str = "pf";
/// Child-domain unit id used as the PCIe function side view.
const CHILD_VIEW_ID: &str = "soc0";

/// Typed manifest configuration for the PCIe endpoint owner.
#[derive(Debug, Clone, serde::Deserialize, rhetsim_component::ComponentConfig)]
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
        return Err("rhetsim-accel-dpu requires a non-empty host".to_string());
    }
    if config.iommu.as_deref().is_some_and(str::is_empty) {
        return Err("rhetsim-accel-dpu iommu must not be empty".to_string());
    }
    if config.inner_os.as_deref().is_some_and(str::is_empty) {
        return Err("rhetsim-accel-dpu inner_os must not be empty".to_string());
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

fn parse_dpu_config(value: &serde_json::Value) -> OmniResult<DpuConfig> {
    let empty = serde_json::Value::Object(serde_json::Map::new());
    let raw = if value.is_null() { &empty } else { value };
    let config: DpuConfig = serde_json::from_value(raw.clone())
        .map_err(|error| OmniError::InvalidConfig(format!("invalid DPU config: {error}")))?;
    config.validate().map_err(OmniError::InvalidConfig)?;
    Ok(config)
}

/// Typed manifest configuration for the child-domain bridge units (empty).
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_component::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct DpuSocConfig {}

fn boot_assets_json(config: &DpuConfig) -> OmniResult<serde_json::Value> {
    if let Some(dir) = &config.inner_os {
        let dir = Path::new(dir);
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
        return Ok(serde_json::json!({
            "firmware": path("fw_jump.bin"),
            "firmware_addr": INNER_OS_FW_ADDR,
            "kernel": path("Image"),
            "kernel_addr": INNER_OS_KERNEL_ADDR,
            "dtb": path("inner.dtb"),
            "dtb_addr": INNER_OS_DTB_ADDR,
            "initrd": path("initramfs.cpio"),
            "initrd_addr": INNER_OS_INITRD_ADDR,
        }));
    }
    let firmware = config.firmware.clone().or_else(|| {
        std::env::var_os("RHETSIM_RISCV_SOC_FIRMWARE")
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
pub fn dpu_child_domain(ctx: &CompositeExpandCtx<'_>) -> OmniResult<serde_json::Value> {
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

/// Prepared endpoint inputs resolved once at component construction.
struct PreparedDpu {
    virtio_inner: bool,
    virtio_blk: bool,
    vf_net: Option<rhetsim_virtio_api::NetBackendKind>,
    flr_sink: Arc<dyn FunctionResetSink>,
    timeline: Option<rhetsim_component::rhetsim_core::time::TimelineHandle>,
    bridge: Arc<DpuBridge>,
}

/// Composite PCIe endpoint owner unit.
pub struct DpuEndpointUnit {
    id: UnitId,
    host_id: String,
    iommu: Option<String>,
    prepared: Mutex<Option<PreparedDpu>>,
}

impl Unit for DpuEndpointUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::COMPOSITE
    }

    fn realize(&mut self, ctx: &mut RealizeCtx<'_>) -> OmniResult<()> {
        let prepared = self
            .prepared
            .lock()
            .map_err(|_| OmniError::Internal("dpu endpoint lock poisoned".into()))?
            .take()
            .ok_or_else(|| {
                OmniError::InvalidState(format!("PCIe endpoint '{}' was already realized", self.id))
            })?;
        let host = find_virtio_pci_host(ctx.registry, &self.host_id).ok_or_else(|| {
            OmniError::InvalidConfig(format!(
                "PCIe endpoint '{}': host unit '{}' does not expose a PCIe host interface",
                self.id, self.host_id
            ))
        })?;
        host.prepare_host_io();
        let dma_port = if self.iommu.is_some() {
            let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                OmniError::InvalidConfig(format!(
                    "PCIe endpoint '{}': iommu requires a boundary DmaPort",
                    self.id
                ))
            })?;
            Some(
                rhetsim_component::rhetsim_core::dma_port::DmaPortGuestMem::new(
                    lookup,
                    format!("{}.dma", self.id),
                    rhetsim_component::rhetsim_core::security::SecurityWorld::Normal,
                ),
            )
        } else {
            None
        };
        let builder: rhetsim_virtio_api::host::PcieEndpointBuilder =
            Box::new(move |context| build_endpoint_functions(context, prepared));
        host.attach_pcie_endpoint(
            self.id.as_str(),
            &PcieEndpointAttach {
                iommu: self.iommu.clone(),
                dma_port,
            },
            builder,
        )?;
        Ok(())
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

fn composite_child_id(domain: &rhetsim_component::registry::DomainPath, unit: &str) -> String {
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
        .caps(UnitCaps::COMPOSITE)
        .roles(&[ComponentRole::Composite])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)])
        .config::<DpuConfig>()
        .composite(composite_desc())
        .unit_factory(build_dpu_unit)
        .build()
}

fn build_dpu_unit(ctx: &ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>> {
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
        OmniError::InvalidConfig(format!(
            "PCIe endpoint '{}': platform function-reset routing is unavailable",
            ctx.id
        ))
    })?;
    let flr_sink = lookup.function_reset(&boundary_id).ok_or_else(|| {
        OmniError::InvalidConfig(format!(
            "PCIe endpoint '{}': pcie_function boundary '{boundary_id}' was not realized",
            ctx.id
        ))
    })?;
    let virtio_inner = config.virtio_inner || config.vdpa;
    let virtio_blk = config.virtio_blk || virtio_inner;
    let bridge = Arc::new(DpuBridge::new(inner_os, inner_uart_log, inner_uart_input));
    ctx.services
        .replace_typed(DpuBridge::service_key(&child_id), Arc::clone(&bridge))?;
    let prepared = PreparedDpu {
        virtio_inner,
        virtio_blk,
        vf_net,
        flr_sink,
        timeline: ctx.timeline.clone(),
        bridge,
    };
    Ok(Box::new(DpuEndpointUnit {
        id: ctx.id.clone(),
        host_id: config.host,
        iommu: config.iommu,
        prepared: Mutex::new(Some(prepared)),
    }))
}

fn build_endpoint_functions(
    context: &PcieEndpointContext,
    prepared: PreparedDpu,
) -> OmniResult<Vec<Box<dyn PciFunction>>> {
    let bdf = context.bdf;
    let bridge = Arc::clone(&prepared.bridge);
    let guest_mem: Arc<dyn GuestMem> = context.guest_mem.clone();
    bridge.set_guest(Arc::clone(&guest_mem), context.guest_size);
    let vf_net = prepared
        .vf_net
        .map(|kind| VfNetConfig::new(kind, Arc::clone(&context.rx_kicker)));
    let mut soc = RiscvSocDevice::new_platform(
        bdf,
        Arc::clone(&context.msi),
        context,
        RiscvSocOptions {
            guest_mem: Some(Arc::clone(&guest_mem)),
            guest_size: context.guest_size,
            firmware: None,
            inner_os: None,
            inner_uart_log: None,
            inner_uart_input: None,
            inner_virtio: prepared.virtio_inner,
            sriov_vfs: 1,
            vf_net,
            flr_sink: Some(prepared.flr_sink),
        },
        bridge,
        prepared.timeline,
    )?;
    let sram = soc.virtio_sram();
    let service = if prepared.virtio_inner {
        soc.virtio_service()
    } else {
        None
    };
    if prepared.virtio_blk {
        soc.set_multifunction();
    }
    let mut functions: Vec<Box<dyn PciFunction>> = vec![Box::new(soc)];
    if prepared.virtio_blk {
        let fallback = SramVirtioBlk::new(Arc::clone(&sram));
        let translation = context.translation.as_ref().map(|translation| {
            (
                Arc::clone(&translation.program),
                translation.endpoint_id((bdf.0, 0, 1)),
            )
        });
        let backend: Box<dyn VirtioBackend> = if prepared.virtio_inner {
            let service = service.ok_or_else(|| {
                OmniError::InvalidConfig("inner virtio service was not created".into())
            })?;
            Box::new(InnerVirtioBlk::new(service, fallback, translation))
        } else {
            Box::new(fallback)
        };
        let backend: Box<dyn VirtioBackend> = if context.translation.is_some() {
            Box::new(AccessPlatformBackend::new(backend))
        } else {
            backend
        };
        let mem: Arc<dyn GuestMem> = context.endpoint_memory((bdf.0, 0, 1))?;
        let mut function: Box<dyn VirtioPciFunction> =
            virtio_function((bdf.0, 0, 1), backend, mem, Arc::clone(&context.msi))?;
        function.set_multifunction();
        function.set_interrupt_line(u8::try_from(context.interrupt_line).map_err(|_| {
            OmniError::InvalidConfig(format!(
                "PCIe endpoint interrupt line {} exceeds 255",
                context.interrupt_line
            ))
        })?);
        functions.push(function);
    }
    Ok(functions)
}

struct InnerVirtioBlk {
    service: Arc<crate::VirtioService>,
    fallback: SramVirtioBlk,
    translation: Option<(
        Arc<dyn rhetsim_component::rhetsim_core::iommu::IommuProgram>,
        u32,
    )>,
}

impl InnerVirtioBlk {
    fn new(
        service: Arc<crate::VirtioService>,
        fallback: SramVirtioBlk,
        translation: Option<(
            Arc<dyn rhetsim_component::rhetsim_core::iommu::IommuProgram>,
            u32,
        )>,
    ) -> Self {
        Self {
            service,
            fallback,
            translation,
        }
    }
}

impl VirtioBackend for InnerVirtioBlk {
    fn device_type(&self) -> u16 {
        self.fallback.device_type()
    }

    fn class_code(&self) -> u32 {
        self.fallback.class_code()
    }

    fn features(&self) -> u64 {
        self.fallback.features()
    }

    fn num_queues(&self) -> u16 {
        self.fallback.num_queues()
    }

    fn config_read(&self, offset: u64) -> u8 {
        self.fallback.config_read(offset)
    }

    fn handle(
        &mut self,
        queue: u16,
        chain: &[VirtioDesc],
        mem: &dyn GuestMem,
    ) -> OmniResult<Option<u32>> {
        if !self.service.ready() {
            return self.fallback.handle(queue, chain, mem);
        }
        let descs: Vec<crate::VirtioChainDesc> = chain
            .iter()
            .map(|desc| {
                let addr = match &self.translation {
                    Some((program, endpoint)) => program.translate(
                        *endpoint,
                        desc.addr,
                        u64::from(desc.len),
                        IommuAccess::Read,
                    )?,
                    None => desc.addr,
                };
                Ok(crate::VirtioChainDesc {
                    addr,
                    len: desc.len,
                    flags: u32::from(desc.flags),
                })
            })
            .collect::<OmniResult<Vec<_>>>()?;
        self.service.submit(queue, &descs).map(Some)
    }

    fn reset(&mut self) {
        self.fallback.reset();
    }

    fn stats(&self) -> Option<rhetsim_virtio_api::BackendStats> {
        self.fallback.stats()
    }
}

rhetsim_component::register_component!(dpu_class, DPU_CLASS_REGISTRATION);
rhetsim_component::register_component!(dpu_soc_class, DPU_SOC_CLASS_REGISTRATION);
rhetsim_component::register_component!(dpu_service_class, DPU_SERVICE_CLASS_REGISTRATION);
rhetsim_component::register_component!(dpu_doorbell_class, DPU_DOORBELL_CLASS_REGISTRATION);
rhetsim_component::register_component!(dpu_hostwin_class, DPU_HOSTWIN_CLASS_REGISTRATION);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DpuMemory;

    #[test]
    fn class_declares_factory_child_domain_and_pci_function_port() {
        let class = dpu_class().expect("DPU class");
        assert_eq!(class.kind, KIND);
        assert!(class.caps.contains(UnitCaps::COMPOSITE));
        let composite = class.composite.as_ref().expect("composite descriptor");
        assert_eq!(composite.ports.len(), 1);
        assert_eq!(composite.ports[0].kind, BoundaryKind::PcieFunction);
        assert_eq!(
            composite.ports[0].child_view.as_deref(),
            Some(CHILD_VIEW_ID)
        );
        assert_eq!(composite.ports[0].suffix, PCIE_PORT_SUFFIX);
        assert!(composite.child_domain_factory.is_some());
        let config = serde_json::json!({"host": "cpu0", "virtio_inner": false});
        let child = dpu_child_domain(&CompositeExpandCtx {
            parent_domain: "root",
            unit_id: "dpu",
            kind: KIND,
            config: &config,
        })
        .expect("child domain");
        assert_eq!(
            child["execution"]["local"],
            serde_json::json!("free_running")
        );
        let units = child["units"].as_array().expect("units");
        assert!(units
            .iter()
            .any(|unit| unit["id"] == CHILD_VIEW_ID && unit["kind"] == SOC_KIND));
        assert!(units
            .iter()
            .any(|unit| unit["id"] == "dram0" && unit["kind"] == "rhetsim-mem-dram"));
        assert!(units
            .iter()
            .any(|unit| unit["id"] == "cpu0" && unit["kind"] == "rhetsim-cpu-riscv"));
        assert!(units.iter().any(|unit| unit["id"] == "cpu3"));
        assert!(units.iter().any(|unit| unit["id"] == "clint0"));
        assert!(units.iter().any(|unit| unit["id"] == "plic0"));
        assert!(units.iter().any(|unit| unit["id"] == "uart0"));
        assert!(units
            .iter()
            .any(|unit| unit["id"] == "virtio_sram0" && unit["kind"] == "rhetsim-mem-sram"));
        assert!(units.iter().any(|unit| unit["id"] == "service0"));
        let soc = dpu_soc_class().expect("DPU child class");
        assert_eq!(soc.kind, SOC_KIND);
        assert!(soc.composite.is_none());
    }

    #[test]
    fn config_validation_enforces_endpoint_requirements() {
        let valid = DpuConfig {
            host: "cpu0".to_string(),
            inner_os: None,
            inner_uart_log: None,
            inner_uart_input: None,
            firmware: Some("hetero.bin".to_string()),
            virtio_inner: false,
            virtio_blk: false,
            vdpa: false,
            iommu: None,
            vf_net: None,
        };
        assert!(valid.validate().is_ok());

        let mut missing_iommu = valid.clone();
        missing_iommu.inner_os = Some("os".to_string());
        missing_iommu.vdpa = true;
        let error = missing_iommu.validate().expect_err("vdpa needs iommu");
        assert!(
            error.contains("vdpa requires a virtio-iommu binding"),
            "{error}"
        );

        let mut missing_inner = valid.clone();
        missing_inner.virtio_inner = true;
        let error = missing_inner
            .validate()
            .expect_err("virtio_inner needs inner_os");
        assert!(error.contains("virtio_inner requires inner_os"), "{error}");

        let mut stray_iommu = valid.clone();
        stray_iommu.iommu = Some("virtio-iommu0".to_string());
        let error = stray_iommu.validate().expect_err("iommu needs a backend");
        assert!(error.contains("iommu requires"), "{error}");

        let mut bad_vf = valid;
        bad_vf.vf_net = Some("bogus".to_string());
        let error = bad_vf.validate().expect_err("invalid vf_net");
        assert!(error.contains("invalid vf_net"), "{error}");
    }

    #[test]
    fn sram_virtio_backend_roundtrip() {
        let mem = Arc::new(DpuMemory::local("test-sram", VIRTIO_SRAM_BASE, 4096));
        let blk = SramVirtioBlk::new(mem);
        assert_eq!(blk.sector_capacity(), 8);
    }
}
