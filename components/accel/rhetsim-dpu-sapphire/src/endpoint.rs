//! PCIe endpoint unit and function assembly for `rhetsim-dpu-sapphire`.
//!
//! The composite class and child-domain factory live in `class.rs`; this
//! module owns the endpoint unit realized against the host PCIe host and the
//! virtio functions attached to it.

use crate::blk::SramVirtioBlk;
use crate::bridge::DpuBridge;
use crate::class::KIND;
use crate::{RiscvSocDevice, RiscvSocOptions, VfNetConfig};
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::function_reset::FunctionResetSink;
use rhetsim_kit::iommu::IommuAccess;
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use rhetsim_pci::PciFunction;
use rhetsim_virtio_api::host::{find_virtio_pci_host, PcieEndpointAttach, PcieEndpointContext};
use rhetsim_virtio_api::iommu::AccessPlatformBackend;
use rhetsim_virtio_api::{
    validate_negotiated_features, virtio_function, VirtioBackend, VirtioDesc, VirtioPciFunction,
    VIRTIO_F_ACCESS_PLATFORM,
};
const VIRTQ_DESC_F_WRITE: u16 = 2;
use std::sync::{Arc, Mutex};

/// Prepared endpoint inputs resolved once at component construction.
pub(crate) struct PreparedDpu {
    virtio_inner: bool,
    virtio_blk: bool,
    vf_net: Option<rhetsim_virtio_api::NetBackendKind>,
    flr_sink: Arc<dyn FunctionResetSink>,
    timeline: Option<rhetsim_kit::time::TimelineHandle>,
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

    fn realize(&mut self, ctx: &mut RealizeCtx<'_>) -> RhetResult<()> {
        let prepared = self.prepared.lock_or_recover().take().ok_or_else(|| {
            RhetError::InvalidState(format!("PCIe endpoint '{}' was already realized", self.id))
        })?;
        let host = find_virtio_pci_host(ctx.registry, &self.host_id).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "PCIe endpoint '{}': host unit '{}' does not expose a PCIe host interface",
                self.id, self.host_id
            ))
        })?;
        host.prepare_host_io();
        let dma_port = if self.iommu.is_some() {
            let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "PCIe endpoint '{}': iommu requires a boundary DmaPort",
                    self.id
                ))
            })?;
            Some(rhetsim_kit::rhetsim_core::dma_port::DmaPortGuestMem::new(
                lookup,
                format!("{}.dma", self.id),
                rhetsim_kit::security::SecurityWorld::Normal,
            ))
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

unit_capabilities! {
    DpuEndpointUnit {
        composite,
    }
}

impl PreparedDpu {
    pub(crate) fn new(
        virtio_inner: bool,
        virtio_blk: bool,
        vf_net: Option<rhetsim_virtio_api::NetBackendKind>,
        flr_sink: Arc<dyn FunctionResetSink>,
        timeline: Option<rhetsim_kit::time::TimelineHandle>,
        bridge: Arc<DpuBridge>,
    ) -> Self {
        Self {
            virtio_inner,
            virtio_blk,
            vf_net,
            flr_sink,
            timeline,
            bridge,
        }
    }
}

impl DpuEndpointUnit {
    pub(crate) fn new(
        id: UnitId,
        host_id: String,
        iommu: Option<String>,
        prepared: PreparedDpu,
    ) -> Self {
        Self {
            id,
            host_id,
            iommu,
            prepared: Mutex::new(Some(prepared)),
        }
    }
}

fn build_endpoint_functions(
    context: &PcieEndpointContext,
    prepared: PreparedDpu,
) -> RhetResult<Vec<Box<dyn PciFunction>>> {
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
                RhetError::InvalidConfig("inner virtio service was not created".into())
            })?;
            Box::new(InnerVirtioBlk::new(service, fallback, translation))
        } else {
            Box::new(fallback)
        };
        let backend: Box<dyn VirtioBackend> = if context.translation.is_some() {
            // A platform IOMMU always translates this function's DMA; never
            // fall back to identity memory when ACCESS_PLATFORM is unnegotiated.
            Box::new(AccessPlatformBackend::new(backend))
        } else {
            backend
        };
        let mem: Arc<dyn GuestMem> = context.endpoint_memory((bdf.0, 0, 1))?;
        let mut function: Box<dyn VirtioPciFunction> =
            virtio_function((bdf.0, 0, 1), backend, mem, Arc::clone(&context.msi))?;
        function.set_multifunction();
        function.set_interrupt_line(u8::try_from(context.interrupt_line).map_err(|_| {
            RhetError::InvalidConfig(format!(
                "PCIe endpoint interrupt line {} exceeds 255",
                context.interrupt_line
            ))
        })?);
        functions.push(function);
    }
    Ok(functions)
}

/// Translate a descriptor chain through the platform IOMMU. Translation is
/// mandatory whenever a platform translation is configured, regardless of the
/// negotiated `VIRTIO_F_ACCESS_PLATFORM` bit; device-writable descriptors use
/// write permission and all others use read permission.
fn translate_chain(
    chain: &[VirtioDesc],
    translation: Option<&(Arc<dyn rhetsim_kit::iommu::IommuProgram>, u32)>,
) -> RhetResult<Vec<crate::VirtioChainDesc>> {
    chain
        .iter()
        .map(|desc| {
            let addr = if let Some((program, endpoint)) = translation {
                let access = if desc.flags & VIRTQ_DESC_F_WRITE != 0 {
                    IommuAccess::Write
                } else {
                    IommuAccess::Read
                };
                program.translate(*endpoint, desc.addr, u64::from(desc.len), access)?
            } else {
                desc.addr
            };
            Ok(crate::VirtioChainDesc {
                addr,
                len: desc.len,
                flags: u32::from(desc.flags),
            })
        })
        .collect()
}

struct InnerVirtioBlk {
    service: Arc<crate::VirtioService>,
    fallback: SramVirtioBlk,
    translation: Option<(Arc<dyn rhetsim_kit::iommu::IommuProgram>, u32)>,
}

impl InnerVirtioBlk {
    fn new(
        service: Arc<crate::VirtioService>,
        fallback: SramVirtioBlk,
        translation: Option<(Arc<dyn rhetsim_kit::iommu::IommuProgram>, u32)>,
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
        let base = self.fallback.features();
        if self.translation.is_some() {
            base | VIRTIO_F_ACCESS_PLATFORM
        } else {
            base
        }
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
    ) -> RhetResult<Option<u32>> {
        if self.service.has_pending() {
            return self.service.poll();
        }
        if !self.service.ready() {
            return self.fallback.handle(queue, chain, mem);
        }
        let descs = translate_chain(chain, self.translation.as_ref())?;
        match self.service.submit(queue, &descs)? {
            crate::VirtioSubmit::Complete(used) => Ok(Some(used)),
            crate::VirtioSubmit::Pending => Ok(None),
        }
    }

    fn has_pending(&self) -> bool {
        self.service.has_pending()
    }

    fn negotiate_features(&mut self, features: u64) -> RhetResult<()> {
        validate_negotiated_features(self.features(), features)?;
        Ok(())
    }

    fn reset(&mut self) {
        self.service.reset();
        self.fallback.reset();
    }

    fn stats(&self) -> Option<rhetsim_virtio_api::BackendStats> {
        self.fallback.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_kit::iommu::{DomainId, IommuPerms, IommuProgram, TranslationState};

    fn chain() -> Vec<VirtioDesc> {
        vec![
            VirtioDesc {
                addr: 0x1000,
                len: 16,
                flags: 0,
            },
            VirtioDesc {
                addr: 0x1100,
                len: 8,
                flags: VIRTQ_DESC_F_WRITE,
            },
        ]
    }

    fn map(
        state: &TranslationState,
        domain: DomainId,
        start: u64,
        end: u64,
        phys: u64,
        read: bool,
        write: bool,
    ) {
        IommuProgram::map(state, domain, start, end, phys, IommuPerms { read, write }).unwrap();
    }

    #[test]
    fn translate_chain_is_mandatory_and_direction_aware() {
        let state = Arc::new(TranslationState::new());
        state.attach(7, DomainId(1)).unwrap();
        // Write-only mapping: the read descriptor must fail.
        map(&state, DomainId(1), 0x1000, 0x2000, 0x8000, false, true);
        let program: Arc<dyn IommuProgram> = state.clone();
        let translation = (program, 7);
        let error = translate_chain(&chain(), Some(&translation)).unwrap_err();
        assert!(
            matches!(error, RhetError::PermissionDenied(_)),
            "read descriptor on write-only mapping must fail: {error:?}"
        );

        // Read+write mapping translates both descriptors and keeps flags.
        map(&state, DomainId(2), 0x1000, 0x2000, 0xa000, true, true);
        state.attach(7, DomainId(2)).unwrap();
        let translated = translate_chain(&chain(), Some(&translation)).unwrap();
        assert_eq!(translated[0].addr, 0xa000);
        assert_eq!(translated[1].addr, 0xa100);
        assert_eq!(translated[1].flags, u32::from(VIRTQ_DESC_F_WRITE));

        // Without translation the helper keeps identity addresses.
        let identity = translate_chain(&chain(), None).unwrap();
        assert_eq!(identity[0].addr, 0x1000);
        assert_eq!(identity[1].addr, 0x1100);
    }

    #[test]
    fn translate_chain_requires_write_permission_for_writable_descriptor() {
        let state = Arc::new(TranslationState::new());
        state.attach(3, DomainId(2)).unwrap();
        map(&state, DomainId(2), 0x4000, 0x5000, 0x9000, true, false);
        let program: Arc<dyn IommuProgram> = state;
        let translation = (program, 3);
        let descs = vec![
            VirtioDesc {
                addr: 0x4000,
                len: 8,
                flags: 0,
            },
            VirtioDesc {
                addr: 0x4010,
                len: 8,
                flags: VIRTQ_DESC_F_WRITE,
            },
        ];
        let error = translate_chain(&descs, Some(&translation)).unwrap_err();
        assert!(
            matches!(error, RhetError::PermissionDenied(_)),
            "writable descriptor on read-only mapping must fail: {error:?}"
        );
        let read_only = translate_chain(&descs[..1], Some(&translation)).unwrap();
        assert_eq!(read_only[0].addr, 0x9000);
    }
}
