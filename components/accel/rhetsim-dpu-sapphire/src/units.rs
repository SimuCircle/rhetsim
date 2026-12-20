//! Child-domain units that bridge the PCIe endpoint to the inner SoC.
//!
//! `soc0` is the PCIe-function side view and bridge anchor; it publishes the
//! child DRAM/SRAM host memories, PLIC, CLINT time source and UART console to
//! the root endpoint. `service0` exposes the M5-D virtio command service,
//! `doorbell0` maps the inner doorbell page and `hostwin0` exposes the outer
//! guest-RAM aperture to the inner service.

use crate::bridge::{self, DpuBridge};
use crate::msix;
use crate::regs::*;
use crate::regs::{INNER_DOORBELL_COMPLETION_MSI, INNER_DOORBELL_HOST_VALUE};
use crate::regs::{
    INNER_DOORBELL_LEGACY_ACK, INNER_DOORBELL_QUEUE_ACK, INNER_DOORBELL_RING_MSI,
    PLIC_LEGACY_SOURCE, PLIC_QUEUE_SOURCE,
};
use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::behavior::ComponentBehavior;
use rhetsim_kit::class::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ModelDesc, ModelGuarantees,
};
use rhetsim_kit::error::{OmniError, OmniResult};
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::service::SharedServices;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use rhetsim_kit::ComponentBuildCtx;
use std::any::Any;
use std::io::Write;
use std::sync::Arc;

pub(crate) const SERVICE_KIND: &str = "rhetsim-dpu-sapphire-service";
pub(crate) const DOORBELL_KIND: &str = "rhetsim-dpu-sapphire-doorbell";
pub(crate) const HOSTWIN_KIND: &str = "rhetsim-dpu-sapphire-hostwin";

fn bridge_for(ctx: &ComponentBuildCtx<'_>) -> OmniResult<Arc<DpuBridge>> {
    let key = DpuBridge::service_key(ctx.domain.as_str());
    ctx.services.get_typed::<DpuBridge>(&key).ok_or_else(|| {
        OmniError::InvalidConfig(format!(
            "DPU child unit '{}' in domain '{}' has no composite bridge",
            ctx.id,
            ctx.domain.as_str()
        ))
    })
}

/// Bridge/anchor unit in the child domain (`soc0`).
pub struct DpuSocUnit {
    id: UnitId,
    bridge: Arc<DpuBridge>,
    services: SharedServices,
    domain: DomainPath,
    bound: bool,
}

impl Unit for DpuSocUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        super::DPU_SOC_KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }

    fn realize(&mut self, ctx: &mut RealizeCtx<'_>) -> OmniResult<()> {
        let domain = self.domain.as_str().to_string();
        let dram = bridge::DpuBridge::host_memory_for_domain(&self.services, &domain, "dram0")
            .ok_or_else(|| {
                OmniError::InvalidConfig(format!(
                    "DPU child domain '{}' has no dram0 host memory",
                    self.domain.as_str()
                ))
            })?;
        self.bridge.inner_mem.bind_host(dram)?;
        let sram =
            bridge::DpuBridge::host_memory_for_domain(&self.services, &domain, "virtio_sram0")
                .ok_or_else(|| {
                    OmniError::InvalidConfig(format!(
                        "DPU child domain '{}' has no virtio_sram0 host memory",
                        self.domain.as_str()
                    ))
                })?;
        self.bridge.virtio_sram.bind_host(sram)?;

        for id in ctx.registry.all_ids() {
            if id == self.id {
                continue;
            }
            let Some(unit) = ctx.registry.get(&id) else {
                continue;
            };
            let guard = unit.lock_or_recover();
            match guard.kind() {
                "rhetsim-intc-plic" => {
                    if let Some(sink) = guard.as_irq_sink() {
                        self.bridge.set_plic(sink);
                    }
                }
                "rhetsim-io-uart" => {
                    if let Some(console) = guard.console_io() {
                        self.bridge.set_uart(console);
                    }
                }
                "rhetsim-intc-clint" => {
                    if let Some(timer) = guard.as_timer_source() {
                        let timer = timer.clone();
                        self.bridge
                            .set_time_source(Arc::new(move || timer.time_ticks()));
                    }
                }
                _ => {}
            }
        }
        let has_uart = self.bridge.uart().is_some();
        if has_uart {
            self.bridge.start_uart_input();
        }
        self.bound = true;
        Ok(())
    }

    fn reset(&mut self) -> OmniResult<()> {
        if let Some(service) = self.bridge.service() {
            service.reset();
        }
        Ok(())
    }

    fn console_writer(&self) -> Option<Box<dyn Write + Send>> {
        if self.bound && self.bridge.os_mode {
            Some(self.bridge.console_writer())
        } else {
            None
        }
    }
}

/// Host-side M5-D virtio command service unit.
pub struct DpuServiceUnit {
    id: UnitId,
    bridge: Arc<DpuBridge>,
}

impl Unit for DpuServiceUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        SERVICE_KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }

    fn reset(&mut self) -> OmniResult<()> {
        if let Some(service) = self.bridge.service() {
            service.reset();
        }
        Ok(())
    }

    fn shared_handle(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        self.bridge
            .service()
            .map(|service| service as Arc<dyn Any + Send + Sync>)
    }
}

/// Inner doorbell-page MMIO target.
pub struct DpuDoorbellUnit {
    id: UnitId,
    bridge: Arc<DpuBridge>,
}

impl DpuDoorbellUnit {
    fn size_mask(size: MemAccessSize) -> u64 {
        match size {
            MemAccessSize::U8 => 0xff,
            MemAccessSize::U16 => 0xffff,
            MemAccessSize::U32 => 0xffff_ffff,
            MemAccessSize::U64 | MemAccessSize::U128 => u64::MAX,
        }
    }
}

impl Unit for DpuDoorbellUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        DOORBELL_KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self)
    }
}

impl MemTarget for DpuDoorbellUnit {
    fn target_id(&self) -> u32 {
        1
    }

    fn base(&self) -> u64 {
        DOORBELL_BASE
    }

    fn size(&self) -> u64 {
        DOORBELL_SIZE
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        if offset == INNER_DOORBELL_HOST_VALUE {
            let value = self
                .bridge
                .state()
                .map(|state| state.lock_or_recover().host_doorbell)
                .unwrap_or(0);
            Ok(u64::from(value) & Self::size_mask(size))
        } else {
            Ok(0)
        }
    }

    fn write(&self, offset: u64, _size: MemAccessSize, _val: u64) -> OmniResult<()> {
        match offset {
            INNER_DOORBELL_RING_MSI => {
                if let Some(state) = self.bridge.state() {
                    msix::queue_msi(&state, 0);
                }
            }
            INNER_DOORBELL_COMPLETION_MSI => {
                if let Some(state) = self.bridge.state() {
                    msix::queue_msi(&state, 1);
                }
            }
            INNER_DOORBELL_LEGACY_ACK => self.bridge.lower_plic(PLIC_LEGACY_SOURCE),
            at if (INNER_DOORBELL_QUEUE_ACK
                ..INNER_DOORBELL_QUEUE_ACK + JOB_QUEUE_COUNT as u64 * 4)
                .contains(&at) =>
            {
                let queue = ((at - INNER_DOORBELL_QUEUE_ACK) / 4) as u32;
                self.bridge.lower_plic(PLIC_QUEUE_SOURCE + queue);
            }
            _ => {}
        }
        Ok(())
    }
}

/// Outer guest RAM aperture mapped into the inner service address space.
pub struct DpuHostWindowUnit {
    id: UnitId,
    bridge: Arc<DpuBridge>,
    size: u64,
}

impl DpuHostWindowUnit {
    fn access_len(size: MemAccessSize) -> usize {
        match size {
            MemAccessSize::U8 => 1,
            MemAccessSize::U16 => 2,
            MemAccessSize::U32 => 4,
            MemAccessSize::U64 => 8,
            MemAccessSize::U128 => 16,
        }
    }
}

impl Unit for DpuHostWindowUnit {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        HOSTWIN_KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self)
    }
}

impl MemTarget for DpuHostWindowUnit {
    fn target_id(&self) -> u32 {
        2
    }

    fn base(&self) -> u64 {
        HOST_WINDOW_BASE
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let Some((guest, _)) = self.bridge.guest() else {
            return Err(OmniError::AddressNotMapped(HOST_WINDOW_BASE + offset));
        };
        let len = Self::access_len(size);
        let end = offset
            .checked_add(len as u64)
            .ok_or_else(|| OmniError::AddressNotMapped(HOST_WINDOW_BASE + offset))?;
        if end > self.size {
            return Err(OmniError::AddressNotMapped(HOST_WINDOW_BASE + offset));
        }
        let bytes = guest.read_guest(offset, len)?;
        Ok(u64::from_le_bytes(
            bytes
                .iter()
                .copied()
                .chain(std::iter::repeat(0))
                .take(8)
                .collect::<Vec<_>>()
                .try_into()
                .unwrap(),
        ))
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> OmniResult<()> {
        let Some((guest, _)) = self.bridge.guest() else {
            return Err(OmniError::AddressNotMapped(HOST_WINDOW_BASE + offset));
        };
        let len = Self::access_len(size);
        let end = offset
            .checked_add(len as u64)
            .ok_or_else(|| OmniError::AddressNotMapped(HOST_WINDOW_BASE + offset))?;
        if end > self.size {
            return Err(OmniError::AddressNotMapped(HOST_WINDOW_BASE + offset));
        }
        let bytes = val.to_le_bytes();
        if len > bytes.len() {
            let mut wide = [0u8; 16];
            wide[..bytes.len()].copy_from_slice(&bytes);
            guest.write_guest(offset, &wide[..len])
        } else {
            guest.write_guest(offset, &bytes[..len])
        }
    }
}

fn register_bridge_unit(
    kind: &str,
    caps: UnitCaps,
    roles: &[ComponentRole],
    build: fn(&ComponentBuildCtx<'_>) -> OmniResult<Box<dyn Unit>>,
) -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder(kind, ComponentCategory::Accelerator)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(ComponentBehavior::new().with_auxiliary())
        .caps(caps)
        .roles(roles)
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)
            .guarantees(ModelGuarantees::FUNCTIONAL)])
        .config::<crate::class::DpuSocConfig>()
        .unit_factory(build)
        .build()
}

/// Component class for the child-domain bridge anchor (`rhetsim-dpu-sapphire-soc`).
pub fn dpu_soc_class() -> Result<ComponentClass, ComponentError> {
    // Adapter-owned bridge anchor: no generic platform selection role.
    register_bridge_unit(super::DPU_SOC_KIND, UnitCaps::empty(), &[], |ctx| {
        let bridge = bridge_for(ctx)?;
        Ok(Box::new(DpuSocUnit {
            id: ctx.id.clone(),
            bridge,
            services: ctx.services.clone(),
            domain: ctx.domain.clone(),
            bound: false,
        }))
    })
}

/// Component class for the M5-D virtio service unit.
pub fn dpu_service_class() -> Result<ComponentClass, ComponentError> {
    // Adapter-owned service unit: exposes a shared handle, no MMIO role.
    register_bridge_unit(SERVICE_KIND, UnitCaps::empty(), &[], |ctx| {
        Ok(Box::new(DpuServiceUnit {
            id: ctx.id.clone(),
            bridge: bridge_for(ctx)?,
        }))
    })
}

/// Component class for the inner doorbell page.
pub fn dpu_doorbell_class() -> Result<ComponentClass, ComponentError> {
    register_bridge_unit(
        DOORBELL_KIND,
        UnitCaps::ADDRESSABLE,
        &[ComponentRole::MmioDevice],
        |ctx| {
            Ok(Box::new(DpuDoorbellUnit {
                id: ctx.id.clone(),
                bridge: bridge_for(ctx)?,
            }))
        },
    )
}

/// Component class for the outer guest RAM aperture.
pub fn dpu_hostwin_class() -> Result<ComponentClass, ComponentError> {
    register_bridge_unit(
        HOSTWIN_KIND,
        UnitCaps::ADDRESSABLE,
        &[ComponentRole::MmioDevice],
        |ctx| {
            let bridge = bridge_for(ctx)?;
            let size = bridge.guest().map(|(_, size)| size).unwrap_or(0);
            Ok(Box::new(DpuHostWindowUnit {
                id: ctx.id.clone(),
                bridge,
                size,
            }))
        },
    )
}
