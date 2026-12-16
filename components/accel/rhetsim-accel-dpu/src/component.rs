//! Component classes for the heterogeneous RISC-V PCIe endpoint.
//!
//! `rhetsim-accel-dpu` is the composite endpoint owner declared in the host
//! domain. It attaches one RISC-V SoC PCIe function (plus an optional
//! virtio-blk function) to the host PCIe root complex through the generic
//! `VirtioPciHost::attach_pcie_endpoint` interface. Composite expansion
//! creates the endpoint's child domain and `pcie_function` boundary; the
//! child side is anchored by a passive `rhetsim-accel-dpu-soc` unit.

use crate::{DpuRunGate, InnerOsBundle, RiscvSocDevice, RiscvSocOptions, VfNetConfig};
use rhetsim_component::class::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, CompositeClassDesc,
    CompositePortDesc, ModelDesc,
};
use rhetsim_component::rhetsim_core::backend::timing::FidelityLevel;
use rhetsim_component::rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_component::rhetsim_core::iommu::IommuAccess;
use rhetsim_component::rhetsim_core::mem::MemTarget;
use rhetsim_component::rhetsim_core::unit::{RealizeCtx, RunGate, Unit, UnitCaps, UnitId};
use rhetsim_component::BoundaryKind;
use rhetsim_component::ComponentBuildCtx;
use rhetsim_mem_dram::Dram;
use rhetsim_pci::PciFunction;
use rhetsim_virtio::VirtioPci;
use rhetsim_virtio_api::host::{
    find_virtio_pci_host, PcieEndpointAttach, PcieEndpointBuilder, PcieEndpointContext,
};
use rhetsim_virtio_api::iommu::{AccessPlatformBackend, IovaMap};
use rhetsim_virtio_api::{VirtioBackend, VirtioDesc};
use rhetsim_virtio_blk::{BlockDevice, VirtioBlk, SECTOR_SIZE};
use rhetsim_virtio_net::NetBackendKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Manifest kind of the PCIe endpoint composite owner.
pub const KIND: &str = "rhetsim-accel-dpu";
/// Manifest kind of the passive child-domain anchor unit.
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
        if NetBackendKind::parse(value).is_none() {
            return Err(format!(
                "invalid vf_net '{value}' (null, loopback, user/slirp, tap, socket-*)"
            ));
        }
    }
    Ok(())
}

/// Typed manifest configuration for the child-domain anchor.
#[derive(Debug, Clone, Default, serde::Deserialize, rhetsim_component::ComponentConfig)]
#[serde(deny_unknown_fields)]
pub struct DpuSocConfig {}

/// Passive unit anchoring the endpoint's child-domain PCIe side view.
pub struct DpuSocUnit {
    id: UnitId,
}

impl Unit for DpuSocUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        SOC_KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }
}

/// Child domain and `pcie_function` port generated for every endpoint owner.
pub fn composite_desc() -> CompositeClassDesc {
    CompositeClassDesc {
        child_domain: serde_json::json!({
            "execution": { "local": "free_running" },
            "units": [
                { "id": CHILD_VIEW_ID, "kind": SOC_KIND }
            ]
        }),
        ports: vec![CompositePortDesc {
            child_view: Some(CHILD_VIEW_ID.to_string()),
            ..CompositePortDesc::new(PCIE_PORT_SUFFIX, BoundaryKind::PcieFunction)
        }],
    }
}

/// Prepared endpoint inputs resolved once at component construction.
struct PreparedDpu {
    inner_os: Option<Arc<InnerOsBundle>>,
    inner_uart_log: Option<PathBuf>,
    inner_uart_input: Option<PathBuf>,
    firmware: Option<Arc<Vec<u8>>>,
    virtio_inner: bool,
    virtio_blk: bool,
    vf_net: Option<NetBackendKind>,
    flr_sink: Arc<dyn rhetsim_component::rhetsim_core::function_reset::FunctionResetSink>,
    timeline: Option<rhetsim_component::rhetsim_core::time::TimelineHandle>,
}

/// Composite PCIe endpoint owner unit.
pub struct DpuEndpointUnit {
    id: UnitId,
    host_id: String,
    iommu: Option<String>,
    prepared: Mutex<Option<PreparedDpu>>,
    gate: Arc<Mutex<Option<Arc<DpuRunGate>>>>,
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
        let gate = Arc::clone(&self.gate);
        let builder: PcieEndpointBuilder =
            Box::new(move |context| build_endpoint_functions(context, prepared, gate));
        host.attach_pcie_endpoint(
            self.id.as_str(),
            &PcieEndpointAttach {
                iommu: self.iommu.clone(),
            },
            builder,
        )?;
        Ok(())
    }

    fn run_gate(&self) -> Option<Arc<dyn RunGate>> {
        self.gate.lock().ok().and_then(|gate| {
            gate.as_ref()
                .map(|gate| Arc::clone(gate) as Arc<dyn RunGate>)
        })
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

/// Component class metadata and factory for the child-domain anchor unit.
pub fn dpu_soc_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(SOC_KIND, ComponentCategory::Accelerator)
        .version(env!("CARGO_PKG_VERSION"))
        .caps(UnitCaps::empty())
        .config::<DpuSocConfig>()
        .unit_factory(|ctx| Ok(Box::new(DpuSocUnit { id: ctx.id.clone() })))
        .build()
}

fn build_dpu_unit(ctx: &ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>> {
    let config = ctx.config::<DpuConfig>()?;
    let inner_os = match config.inner_os.as_deref() {
        Some(dir) => {
            let dir = resolve(ctx.manifest_dir, dir);
            Some(Arc::new(InnerOsBundle::load(&dir).map_err(|error| {
                OmniError::InvalidConfig(format!("inner OS bundle '{}': {error}", dir.display()))
            })?))
        }
        None => None,
    };
    let firmware = match config.firmware.as_deref() {
        Some(path) => {
            let path = resolve(ctx.manifest_dir, path);
            let data = std::fs::read(&path).map_err(|error| {
                OmniError::InvalidConfig(format!(
                    "read RISC-V SoC firmware '{}': {error}",
                    path.display()
                ))
            })?;
            Some(Arc::new(data))
        }
        None if inner_os.is_none() => match std::env::var_os("RHETSIM_RISCV_SOC_FIRMWARE") {
            Some(path) => {
                let path = PathBuf::from(path);
                let data = std::fs::read(&path).map_err(|error| {
                    OmniError::InvalidConfig(format!(
                        "read RISC-V SoC firmware '{}': {error}",
                        path.display()
                    ))
                })?;
                Some(Arc::new(data))
            }
            None => None,
        },
        None => None,
    };
    let inner_uart_log = config
        .inner_uart_log
        .as_deref()
        .map(|path| resolve(ctx.manifest_dir, path));
    let inner_uart_input = config
        .inner_uart_input
        .as_deref()
        .map(|path| resolve(ctx.manifest_dir, path));
    let vf_net = config.vf_net.as_deref().and_then(NetBackendKind::parse);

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
    let prepared = PreparedDpu {
        inner_os,
        inner_uart_log,
        inner_uart_input,
        firmware,
        virtio_inner,
        virtio_blk,
        vf_net,
        flr_sink,
        timeline: ctx.timeline.clone(),
    };
    Ok(Box::new(DpuEndpointUnit {
        id: ctx.id.clone(),
        host_id: config.host,
        iommu: config.iommu,
        prepared: Mutex::new(Some(prepared)),
        gate: Arc::new(Mutex::new(None)),
    }))
}

fn build_endpoint_functions(
    context: &PcieEndpointContext,
    prepared: PreparedDpu,
    gate_slot: Arc<Mutex<Option<Arc<DpuRunGate>>>>,
) -> OmniResult<Vec<Box<dyn PciFunction>>> {
    let bdf = context.bdf;
    let vf_net = prepared
        .vf_net
        .map(|kind| VfNetConfig::new(kind, Arc::clone(&context.rx_kicker)));
    let mut soc = RiscvSocDevice::new_with_options(
        bdf,
        Arc::clone(&context.msi),
        RiscvSocOptions {
            guest_mem: Some(Arc::clone(&context.guest_mem)),
            guest_size: context.guest_size,
            firmware: prepared.firmware,
            inner_os: prepared.inner_os,
            inner_uart_log: prepared.inner_uart_log,
            inner_uart_input: prepared.inner_uart_input,
            inner_virtio: prepared.virtio_inner,
            sriov_vfs: 1,
            vf_net,
            run_gate: None,
            flr_sink: Some(prepared.flr_sink),
        },
    )?;
    if let Ok(mut gate) = gate_slot.lock() {
        *gate = Some(soc.run_gate());
    }
    soc.attach_timeline(prepared.timeline);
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
        let fallback = VirtioBlk::with_device(Box::new(SramDisk::new(sram)));
        let iommu_map = context.iommu.as_ref().map(|iommu| Arc::clone(&iommu.map));
        let endpoint = context
            .iommu
            .as_ref()
            .map(|iommu| iommu.endpoint_id((bdf.0, 0, 1)));
        let backend: Box<dyn VirtioBackend> = if prepared.virtio_inner {
            let service = service.ok_or_else(|| {
                OmniError::InvalidConfig("inner virtio service was not created".into())
            })?;
            Box::new(InnerVirtioBlk::new(service, fallback, iommu_map, endpoint))
        } else {
            Box::new(fallback)
        };
        let backend: Box<dyn VirtioBackend> = if context.iommu.is_some() {
            Box::new(AccessPlatformBackend::new(backend))
        } else {
            backend
        };
        let mem = context.endpoint_memory((bdf.0, 0, 1));
        let mut function = VirtioPci::new((bdf.0, 0, 1), backend, mem, Arc::clone(&context.msi));
        function.set_multifunction();
        function.set_interrupt_line(u8::try_from(context.interrupt_line).map_err(|_| {
            OmniError::InvalidConfig(format!(
                "PCIe endpoint interrupt line {} exceeds 255",
                context.interrupt_line
            ))
        })?);
        functions.push(Box::new(function));
    }
    Ok(functions)
}

struct InnerVirtioBlk {
    service: Arc<crate::VirtioService>,
    fallback: VirtioBlk,
    iova_map: Option<Arc<IovaMap>>,
    endpoint: Option<u32>,
}

impl InnerVirtioBlk {
    fn new(
        service: Arc<crate::VirtioService>,
        fallback: VirtioBlk,
        iova_map: Option<Arc<IovaMap>>,
        endpoint: Option<u32>,
    ) -> Self {
        Self {
            service,
            fallback,
            iova_map,
            endpoint,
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
        mem: &dyn rhetsim_component::rhetsim_core::mem::GuestMem,
    ) -> OmniResult<Option<u32>> {
        if !self.service.ready() {
            return self.fallback.handle(queue, chain, mem);
        }
        let descs: Vec<crate::VirtioChainDesc> = chain
            .iter()
            .map(|desc| {
                let addr = match (&self.iova_map, self.endpoint) {
                    (Some(map), Some(endpoint)) => map
                        .translate_endpoint_access(
                            endpoint,
                            desc.addr,
                            u64::from(desc.len),
                            IommuAccess::Read,
                        )
                        .ok_or(OmniError::AddressNotMapped(desc.addr))?,
                    (Some(map), None) => map
                        .translate_access(desc.addr, u64::from(desc.len), IommuAccess::Read)
                        .ok_or(OmniError::AddressNotMapped(desc.addr))?,
                    (None, _) => desc.addr,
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
}

struct SramDisk {
    mem: Arc<Dram>,
    sectors: u64,
}

impl SramDisk {
    fn new(mem: Arc<Dram>) -> Self {
        let sectors = mem.size() / SECTOR_SIZE as u64;
        Self { mem, sectors }
    }
}

impl BlockDevice for SramDisk {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> OmniResult<()> {
        self.mem.read_bulk(offset, buf)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> OmniResult<()> {
        self.mem.write_bulk(offset, data)
    }

    fn flush(&mut self) -> OmniResult<()> {
        Ok(())
    }
}

rhetsim_component::register_component!(dpu_class, DPU_CLASS_REGISTRATION);
rhetsim_component::register_component!(dpu_soc_class, DPU_SOC_CLASS_REGISTRATION);

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_component::ComponentConfig;

    #[test]
    fn class_declares_child_domain_and_pci_function_port() {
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
        let child = &composite.child_domain;
        assert_eq!(
            child["execution"]["local"],
            serde_json::json!("free_running")
        );
        assert_eq!(child["units"][0]["id"], serde_json::json!(CHILD_VIEW_ID));
        assert_eq!(child["units"][0]["kind"], serde_json::json!(SOC_KIND));
        let soc = dpu_soc_class().expect("DPU child anchor class");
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
    fn sram_disk_roundtrip() {
        let mem = Arc::new(Dram::with_base("test-sram", 4096, 0x9400_0000));
        let mut disk = SramDisk::new(mem);
        assert_eq!(disk.sector_count(), 8);
        disk.write_at(512, b"endpoint").unwrap();
        let mut data = [0u8; 8];
        disk.read_at(512, &mut data).unwrap();
        assert_eq!(&data, b"endpoint");
        disk.flush().unwrap();
    }
}
