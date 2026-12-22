//! RiscvSocDevice core state, construction, and time/virtio accessors.

use super::bridge::DpuBridge;
use super::dma::{DmaContext, DmaRegs};
use super::memory::DpuMemory;
use super::options::RiscvSocOptions;
use super::regs::*;
use super::virtio_service::VirtioService;
use rhetsim_kit::boot::{AssetKind, BootContext};
use rhetsim_kit::checker::{Checker, CheckerMode, MemChecker};
use rhetsim_kit::function_reset::FunctionResetSink;
use rhetsim_kit::iommu::{Iommu, IrqRemapTable};
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::rhetsim_core::irq::MsiSender;
use rhetsim_kit::sync::MutexExt;
use rhetsim_kit::time::{ClockDomain, HostTimeBridge, TimelineHandle};
use rhetsim_pci::msix::MsixTable;
use rhetsim_pci::{PciConfig, MAX_VFS};
use rhetsim_virtio_api::host::PcieEndpointContext;
use rhetsim_virtio_api::{net_backend, virtio_function, VirtioPciFunction};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub(crate) struct State {
    pub(crate) config: PciConfig,
    pub(crate) host_doorbell: u32,
    pub(crate) msix: MsixTable,
    pub(crate) msi: Arc<dyn MsiSender>,
    pub(crate) dma: DmaRegs,
    /// Incremented on function reset to cancel in-flight DMA completions.
    pub(crate) dma_generation: u64,
    pub(crate) whitelist: [u8; WHITELIST_BYTES],
    /// PCI bus/device/function id used as the interrupt remap device id.
    pub(crate) device_id: u32,
    /// Host-side MSI-X remap table (E3); empty means "use the guest table".
    pub(crate) irq_remap: IrqRemapTable,
    /// Last PF/VF mailbox status and response (D1).
    pub(crate) mbox_status: u32,
    pub(crate) mbox_rx: u32,
    /// Per-VF IOMMU domains and their checker (D2).
    pub(crate) vf_iommu: Iommu,
    pub(crate) vf_checker: Arc<MemChecker>,
    /// DMA rule violations (checker v1); the DMA still returns status codes.
    pub(crate) dma_checker: Arc<MemChecker>,
    /// Device id each VF index is currently attached to, if any.
    pub(crate) vf_attached: [Option<u32>; MAX_VFS],
    /// Per-VF virtio-net functions (D3); `None` for generic VFs.
    pub(crate) vf_virtio: [Option<Box<dyn VirtioPciFunction>>; MAX_VFS],
}

/// A PCIe endpoint attached to the host root complex.
pub struct RiscvSocDevice {
    pub(super) bdf: (u8, u8, u8),
    pub(super) state: Arc<Mutex<State>>,
    pub inner_mem: Arc<DpuMemory>,
    pub(super) virtio_sram: Arc<DpuMemory>,
    pub(super) virtio_service: Option<Arc<VirtioService>>,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) dma: Arc<DmaContext>,
    pub(super) workers: Vec<JoinHandle<()>>,
    pub(super) host_bridge: HostTimeBridge,
    pub(super) timeline: Option<TimelineHandle>,
    pub(super) flr_sink: Option<Arc<dyn FunctionResetSink>>,
    pub(super) bridge: Option<Arc<DpuBridge>>,
    pub local_mtime: Arc<AtomicU64>,
}

struct BuildContext {
    bdf: (u8, u8, u8),
    msi: Arc<dyn MsiSender>,
    options: RiscvSocOptions,
    os_mode: bool,
    inner_mem: Arc<DpuMemory>,
    virtio_sram: Arc<DpuMemory>,
    bridge: Option<Arc<DpuBridge>>,
    timeline: Option<TimelineHandle>,
    /// Host-assigned INTx line for the endpoint's functions (VFs included).
    interrupt_line: Option<u32>,
}

impl RiscvSocDevice {
    /// Create a standalone device for tests (no child-domain bridge).
    pub fn new(bdf: (u8, u8, u8), msi: Arc<dyn MsiSender>) -> rhetsim_kit::error::RhetResult<Self> {
        Self::new_with_options(bdf, msi, RiscvSocOptions::default())
    }

    /// Create a standalone device, optionally wiring host guest-memory DMA.
    pub fn new_with_options(
        bdf: (u8, u8, u8),
        msi: Arc<dyn MsiSender>,
        options: RiscvSocOptions,
    ) -> rhetsim_kit::error::RhetResult<Self> {
        let os_mode = options.inner_os.is_some();
        let dram_size = if os_mode {
            INNER_OS_DRAM_SIZE
        } else {
            INNER_DRAM_SIZE
        };
        let inner_mem = Arc::new(DpuMemory::local(
            "riscv-soc-dram",
            INNER_DRAM_BASE,
            dram_size,
        ));
        let virtio_sram = Arc::new(DpuMemory::local(
            "riscv-soc-virtio-sram",
            VIRTIO_SRAM_BASE,
            VIRTIO_SRAM_SIZE,
        ));
        if let Some(ctx) = options.inner_os.as_deref() {
            load_inner_os_images(&inner_mem, ctx)?;
        } else if let Some(firmware) = options.firmware.as_deref() {
            inner_mem.write_bytes(0, firmware)?;
        } else if !os_mode {
            return Err(
                rhetsim_kit::error::RhetError::InvalidConfig(
                    "bare-metal RISC-V SoC endpoint requires firmware (set RHETSIM_RISCV_SOC_FIRMWARE or pass --riscv-soc-firmware)"
                        .into(),
                ),
            );
        }
        Self::build(BuildContext {
            bdf,
            msi,
            options,
            os_mode,
            inner_mem,
            virtio_sram,
            bridge: None,
            timeline: None,
            interrupt_line: None,
        })
    }

    pub(crate) fn new_platform(
        bdf: (u8, u8, u8),
        msi: Arc<dyn MsiSender>,
        context: &PcieEndpointContext,
        mut options: RiscvSocOptions,
        bridge: Arc<DpuBridge>,
        timeline: Option<TimelineHandle>,
    ) -> rhetsim_kit::error::RhetResult<Self> {
        let guest_mem: Arc<dyn GuestMem> = context.guest_mem.clone();
        options.guest_mem = Some(Arc::clone(&guest_mem));
        options.guest_size = context.guest_size;
        options.firmware = None;
        options.inner_os = None;
        let os_mode = bridge.os_mode;
        let inner_mem = Arc::clone(&bridge.inner_mem);
        let virtio_sram = Arc::clone(&bridge.virtio_sram);
        let mut device = Self::build(BuildContext {
            bdf,
            msi,
            options,
            os_mode,
            inner_mem,
            virtio_sram,
            bridge: Some(Arc::clone(&bridge)),
            timeline,
            interrupt_line: Some(context.interrupt_line),
        })?;
        bridge.set_guest(guest_mem, context.guest_size);
        if let Some(timeline) = device.timeline.take() {
            device.timeline = Some(timeline);
        }
        Ok(device)
    }

    fn build(args: BuildContext) -> rhetsim_kit::error::RhetResult<Self> {
        let BuildContext {
            bdf,
            msi,
            options,
            os_mode,
            inner_mem,
            virtio_sram,
            bridge,
            timeline,
            interrupt_line,
        } = args;
        let mut config = PciConfig::new_64(VENDOR_ID, DEVICE_ID, 1, CLASS_CODE, BAR_SIZE);
        let msix_table = MsixTable::new(MSIX_VECTORS, MSIX_TABLE_OFFSET, MSIX_PBA_OFFSET);
        {
            let data = config.data_mut();
            data[0x06] |= 0x10; // capabilities list
            data[0x34] = 0x40; // first capability
                               // PCIe capability: version 2, endpoint, link up at 5 GT/s x1.
            data[0x50] = 0x10;
            data[0x51] = 0x00;
            data[0x52] = 0x02;
            data[0x5c..0x60].copy_from_slice(&0x12u32.to_le_bytes());
            data[0x62..0x64].copy_from_slice(&0x2012u16.to_le_bytes());
        }
        msix_table.write_capability(&mut config, 0x40, 0x50);
        config.enable_flr(0x50)?;
        let RiscvSocOptions {
            guest_mem,
            guest_size,
            firmware: _,
            inner_os: _,
            inner_uart_log: _,
            inner_uart_input: _,
            inner_virtio,
            sriov_vfs,
            vf_net,
            flr_sink,
        } = options;
        let vf_virtio_active = vf_net.is_some() && guest_mem.is_some();
        let vf_device_id = if vf_virtio_active {
            VIRTIO_NET_VF_DEVICE_ID
        } else {
            VF_DEVICE_ID
        };
        if sriov_vfs > 0 {
            config.enable_sriov_with_layout(bdf, sriov_vfs, vf_device_id, VF_BAR0_SIZE, 2, 2)?;
        }
        let vf_interrupt_line = match interrupt_line {
            Some(line) => Some(u8::try_from(line).map_err(|_| {
                rhetsim_kit::error::RhetError::InvalidConfig(format!(
                    "PCIe endpoint interrupt line {line} exceeds 255"
                ))
            })?),
            None => None,
        };
        let mut vf_virtio: [Option<Box<dyn VirtioPciFunction>>; MAX_VFS] =
            std::array::from_fn(|_| None);
        if let (Some(vf_net), Some(mem)) = (vf_net.as_ref(), guest_mem.as_ref()) {
            for (index, slot) in vf_virtio.iter_mut().enumerate() {
                let Some(vf_bdf) = config.sriov_vf_layout_bdf(index) else {
                    break;
                };
                let mac = [0x52, 0x54, 0x00, 0x01, 0x00, (index + 1) as u8];
                let backend = net_backend(mac, &vf_net.kind, Arc::clone(&vf_net.kicker))?;
                let mut function =
                    virtio_function(vf_bdf, backend, Arc::clone(mem), Arc::clone(&msi))?;
                if let Some(line) = vf_interrupt_line {
                    function.set_interrupt_line(line);
                }
                *slot = Some(function);
            }
        }
        let dma_inner_size = if os_mode {
            INNER_OS_DMA_INNER_SIZE
        } else {
            DMA_INNER_SIZE
        };
        let vf_checker = Arc::new(MemChecker::new(CheckerMode::Warn));
        let checker: Arc<dyn Checker> = Arc::clone(&vf_checker) as Arc<dyn Checker>;
        let dma_checker = Arc::new(MemChecker::new(CheckerMode::Warn));
        let state = Arc::new(Mutex::new(State {
            config,
            host_doorbell: 0,
            msix: msix_table,
            msi,
            dma: DmaRegs {
                inner_size: dma_inner_size,
                ..DmaRegs::default()
            },
            dma_generation: 0,
            whitelist: [0u8; WHITELIST_BYTES],
            device_id: (u32::from(bdf.0) << 8) | (u32::from(bdf.1) << 3) | u32::from(bdf.2),
            irq_remap: IrqRemapTable::with_checker(Arc::clone(&checker)),
            mbox_status: 0,
            mbox_rx: 0,
            vf_iommu: Iommu::with_checker(checker),
            vf_checker,
            dma_checker,
            vf_attached: [None; MAX_VFS],
            vf_virtio,
        }));
        let virtio_service = if inner_virtio {
            let mut service = VirtioService::new(Arc::clone(&inner_mem), SHARED_DRAM_OFFSET);
            if let Some(bridge) = &bridge {
                let bridge = Arc::clone(bridge);
                service = service.with_time_source(Arc::new(move || {
                    bridge
                        .inner_ticks()
                        .map(|ticks| ticks.saturating_mul(1_000_000_000 / Self::INNER_TIMEBASE_HZ))
                        .unwrap_or(0)
                }));
            }
            Some(Arc::new(service))
        } else {
            None
        };
        if let Some(bridge) = &bridge {
            bridge.set_state(Arc::clone(&state));
            if let Some(service) = &virtio_service {
                bridge.set_service(Arc::clone(service));
            }
            if let Some(guest) = &guest_mem {
                bridge.set_guest(Arc::clone(guest), guest_size);
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let dma = DmaContext::new(
            Arc::clone(&state),
            Arc::clone(&inner_mem),
            guest_mem,
            guest_size,
            Arc::clone(&stop),
        );
        let workers = vec![dma.spawn()];
        Ok(Self {
            bdf,
            state,
            inner_mem,
            virtio_sram,
            virtio_service,
            stop,
            dma,
            workers,
            host_bridge: HostTimeBridge::new(0),
            timeline,
            flr_sink,
            bridge,
            local_mtime: Arc::new(AtomicU64::new(0)),
        })
    }

    /// Inner SoC timebase in Hz (matches the inner device tree).
    pub const INNER_TIMEBASE_HZ: u64 = 10_000_000;

    /// Current inner SoC time in nanoseconds.
    pub fn inner_time_ns(&self) -> u64 {
        let ticks = self
            .bridge
            .as_ref()
            .and_then(|bridge| bridge.inner_ticks())
            .unwrap_or_else(|| self.local_mtime.load(Ordering::Relaxed));
        ticks.saturating_mul(1_000_000_000 / Self::INNER_TIMEBASE_HZ)
    }

    /// Attach the E2 timeline; inner/outer bridge samples are then recorded.
    pub fn attach_timeline(&mut self, timeline: Option<TimelineHandle>) {
        self.timeline = timeline;
    }

    /// PCI bus/device/function id used as the interrupt remap device id.
    pub fn device_id(&self) -> u32 {
        self.state.lock_or_recover().device_id
    }

    /// Sample the inner clock against the host-driven outer clock.
    pub fn sample_time_bridge(&self, tag: &str) -> rhetsim_kit::error::RhetResult<u64> {
        let outer_ns = self.host_bridge.sim_now_ns();
        let inner_ns = self.inner_time_ns();
        if let Some(timeline) = &self.timeline {
            let mut timeline = timeline.lock_or_recover();
            timeline.record_observed_domain_sample(
                outer_ns,
                ClockDomain::Inner,
                inner_ns,
                "inner.sample",
                format!("tag={tag} outer_ns={outer_ns} inner_ns={inner_ns}"),
            )?;
        }
        Ok(inner_ns)
    }

    /// Endpoint-local SRAM used by an attached virtio-blk function.
    pub fn virtio_sram(&self) -> Arc<DpuMemory> {
        Arc::clone(&self.virtio_sram)
    }

    /// Host-side command channel for the inner Linux virtio service.
    pub fn virtio_service(&self) -> Option<Arc<VirtioService>> {
        self.virtio_service.as_ref().map(Arc::clone)
    }

    /// Mark function 0 as part of a multifunction PCIe device.
    pub fn set_multifunction(&mut self) {
        let mut state = self.state.lock_or_recover();
        state.config.set_multifunction();
    }
}

impl Drop for RiscvSocDevice {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.dma.stop();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn load_inner_os_images(dram: &DpuMemory, ctx: &BootContext) -> rhetsim_kit::error::RhetResult<()> {
    let mut images = Vec::with_capacity(4);
    for (name, kind) in [
        ("firmware", AssetKind::FIRMWARE),
        ("kernel", AssetKind::KERNEL),
        ("DTB", AssetKind::DTB),
        ("initrd", AssetKind::INITRD),
    ] {
        let asset = ctx.asset(kind).ok_or_else(|| {
            rhetsim_kit::error::RhetError::InvalidConfig(format!(
                "inner OS {name} boot asset is missing"
            ))
        })?;
        images.push((name, asset.addr, asset.data.as_slice()));
    }
    let dram_end = INNER_DRAM_BASE + INNER_OS_DRAM_SIZE as u64;
    let window_end = SHARED_WINDOW_BASE + SHARED_WINDOW_SIZE;
    for (name, addr, data) in &images {
        if data.is_empty() {
            return Err(rhetsim_kit::error::RhetError::InvalidConfig(format!(
                "inner OS {name} image is empty"
            )));
        }
        let end = addr.checked_add(data.len() as u64).ok_or_else(|| {
            rhetsim_kit::error::RhetError::InvalidConfig(format!(
                "inner OS {name} image range overflows"
            ))
        })?;
        if *addr < INNER_DRAM_BASE || end > dram_end {
            return Err(rhetsim_kit::error::RhetError::InvalidConfig(format!(
                "inner OS {name} image {addr:#x}..{end:#x} is outside inner DRAM"
            )));
        }
        if ranges_overlap(*addr, end, SHARED_WINDOW_BASE, window_end) {
            return Err(rhetsim_kit::error::RhetError::InvalidConfig(format!(
                "inner OS {name} image overlaps the shared window"
            )));
        }
    }
    for (index, (first_name, first_addr, first)) in images.iter().enumerate() {
        let first_end = *first_addr + first.len() as u64;
        for (second_name, second_addr, second) in images.iter().skip(index + 1) {
            let second_end = *second_addr + second.len() as u64;
            if ranges_overlap(*first_addr, first_end, *second_addr, second_end) {
                return Err(rhetsim_kit::error::RhetError::InvalidConfig(format!(
                    "inner OS images {first_name} and {second_name} overlap"
                )));
            }
        }
    }
    for (name, addr, data) in images {
        dram.write_bytes(addr - INNER_DRAM_BASE, data)
            .map_err(|error| {
                rhetsim_kit::error::RhetError::Internal(format!(
                    "load inner OS {name} image into DRAM: {error}"
                ))
            })?;
    }
    Ok(())
}

fn ranges_overlap(first_start: u64, first_end: u64, second_start: u64, second_end: u64) -> bool {
    first_start < second_end && second_start < first_end
}
