//! Per-boot root machine assembly (devices, CPUs and firmware loading).

use super::hotplug::BootSlotService;
use crate::boot::arch::riscv::config::{RootConfig, RootRuntime};
use crate::boot::child::ChildMachine;
use crate::boot::console::ConsoleState;
use crate::mttcg::MttcgMode;
use crate::*;
use rhetsim_bus_pci::ROOT_PORT_GSI_BASE;
use rhetsim_core::bus::timing_coordinator::TimingCoordinator;
use rhetsim_io_k230_media::{K230Isp, K230Vse};
use rhetsim_manifest::ExpandedUnit;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// The assembled root machine for one boot.
pub(crate) struct RootMachine {
    pub(crate) cpus: Vec<rhetsim_cpu_riscv::RiscvCpu>,
    pub(crate) clint: Arc<rhetsim_intc_clint::Clint>,
    pub(crate) plic: Arc<rhetsim_intc_plic::Plic>,
    pub(crate) aux_uart: Option<Arc<dyn ConsoleIo>>,
    pub(crate) boot_stop: Arc<AtomicBool>,
    pub(crate) finisher: Arc<SiFiveTest>,
    pub(crate) child_machines: Vec<Option<ChildMachine>>,
    pub(crate) net_mmios: Vec<Arc<VirtioMmio>>,
    pub(crate) pci_host: Option<Arc<Mutex<PciHost>>>,
    pub(crate) slot_service: Option<BootSlotService>,
    pub(crate) timing: TimingCoordinator,
    pub(crate) kpu_unit: Option<KpuUnit>,
    pub(crate) kpu_config: serde_json::Value,
    pub(crate) ai2d_unit: Option<Ai2dUnit>,
    pub(crate) ai2d_config: serde_json::Value,
    pub(crate) vse_unit: Option<Arc<K230Vse>>,
    pub(crate) isp_unit: Option<Arc<K230Isp>>,
    pub(crate) mttcg_mode: MttcgMode,
}

/// Assemble a fresh root machine for one boot (including boundary, child and
/// boot-sequence state resets).
pub(crate) fn assemble_machine<'a>(
    cfg: &RootConfig<'a>,
    rt: &mut RootRuntime<'a>,
) -> Result<RootMachine, cli::CliError> {
    let view = &cfg.view;
    let manifest_dir = cfg.manifest_dir.as_path();
    let root_views: &[BootBoundaryViewHandle] = &cfg.root_views;
    let devices: &[VirtioBlkSpec] = &cfg.devices;
    let net_kind = cfg.net_kind.clone();
    let pci_devices: &[PciDeviceSpec] = &cfg.pci_devices;
    let slot_specs = &cfg.slot_specs;
    let slot_templates = &cfg.slot_templates;
    let slot_actions = cfg.slot_actions.clone();
    let net_base = cfg.net_base;
    let net_irq = cfg.net_irq;
    let boot = &cfg.boot;
    let fw_data: &[u8] = &cfg.fw_data;
    let kernel_data: &[u8] = &cfg.kernel_data;
    let dtb_data: &[u8] = &cfg.dtb_data;
    let initrd_data = &cfg.initrd_data;
    let big_core_data = &cfg.big_core_data;
    let fw_addr = cfg.fw_addr;
    let kernel_addr = cfg.kernel_addr;
    let dtb_addr = cfg.dtb_addr;
    let initrd_addr = cfg.initrd_addr;
    let big_core_addr = cfg.big_core_addr;
    let dram_size = cfg.dram_size;
    let dram_base = cfg.dram_base;
    let clint_harts = cfg.clint_harts;
    let clint_base = cfg.clint_base;
    let plic_base = cfg.plic_base;
    let plic_sources = cfg.plic_sources;
    let plic_contexts = cfg.plic_contexts;
    let plic_auto_complete = cfg.plic_auto_complete;
    let local_core_view = cfg.local_core_view;
    let num_harts = cfg.num_harts;
    let test_base = cfg.test_base;
    let jit_disabled = cfg.jit_disabled;
    let mttcg_active = cfg.mttcg_active;
    let mttcg = &cfg.mttcg;
    let interactive = cfg.interactive;
    let aux_uart_id: &str = &cfg.aux_uart_id;
    let uart_base = cfg.uart_base;
    let uart_irq = cfg.uart_irq;
    let frame_limit = cfg.frame_limit;

    let dram_desc = view
        .first_of_kind("rhetsim-mem-dram")
        .expect("boot_view guarantees a DRAM unit");
    let clint_desc = view
        .first_of_kind("rhetsim-intc-clint")
        .expect("boot_view guarantees a CLINT unit");
    let plic_desc = view
        .first_of_kind("rhetsim-intc-plic")
        .expect("boot_view guarantees a PLIC unit");
    let npu_desc = view.first_of_kind("rhetsim-accel-npu");
    let cpu_descs: Vec<&ExpandedUnit> = view.units_of_kind("rhetsim-cpu-riscv").collect();

    let RootRuntime {
        boundaries,
        power,
        child_scopes,
        active_children,
        child_logs,
        hooks,
        console,
        all_output,
        reboots,
        dump_dram,
        dump_base,
        ..
    } = rt;
    let ConsoleState {
        boot_uart,
        console_out,
        aux_console_out,
        stop_slot,
        aux_uart_slot,
        ..
    } = console;

    hooks.begin_boot();
    reset_boot_boundaries(boundaries.as_mut_slice()).map_err(cli::CliError::runtime)?;
    boot::power::publish_power_states(boundaries.as_mut_slice(), power);
    let boot_stop = Arc::new(AtomicBool::new(false));
    if interactive {
        if let Ok(mut slot) = stop_slot.lock() {
            *slot = boot_stop.clone();
        }
    }
    let finisher = Arc::new(SiFiveTest::with_stop(boot_stop.clone()));

    let (dram_target, dram_host) = build_boot_dram(
        dram_desc,
        dram_size,
        dram_base,
        &rhetsim_component::DomainPath::root(),
        manifest_dir,
    )
    .map_err(|error| cli::CliError::runtime(format!("cannot build DRAM: {error}")))?;
    *dump_dram = Some(Arc::clone(&dram_host));
    *dump_base = dram_base;
    let clint = Arc::new(rhetsim_intc_clint::Clint::new(
        &clint_desc.id,
        clint_harts,
        clint_base,
    ));
    clint.set_local_core_view(local_core_view);
    let plic = Arc::new(rhetsim_intc_plic::Plic::new(
        &plic_desc.id,
        plic_sources,
        plic_contexts,
        plic_base,
    ));
    plic.set_auto_complete_claims(plic_auto_complete);
    plic.set_local_core_view(local_core_view);
    let mut bus = MemBus::new("sys-bus");
    bus.map(Arc::clone(&dram_target), dram_base, MemAttrs::rw(), None)
        .unwrap();
    bus.map(
        clint.clone() as Arc<dyn MemTarget>,
        clint_base,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus.map(
        plic.clone() as Arc<dyn MemTarget>,
        plic_base,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    bus.map(boot_uart.target.clone(), uart_base, MemAttrs::rw(), None)
        .unwrap();

    // Second UART for the big-core console (K230 uart3). It is only
    // instantiated when its output is captured, so single-console boots
    // keep the same device set.
    let aux_uart: Option<Arc<dyn ConsoleIo>> = if aux_console_out.is_some() {
        let shift = view.unit_config_u64(aux_uart_id, "reg_shift", 0) as u32;
        let base = view.target_base(aux_uart_id).unwrap_or(0x9140_3000);
        let aux = build_boot_uart(
            view.unit(aux_uart_id),
            aux_uart_id,
            shift,
            &rhetsim_component::DomainPath::root(),
            manifest_dir,
        )
        .map_err(|err| cli::CliError::runtime(format!("failed to build {aux_uart_id}: {err}")))?;
        if let Some(irq) = view.irq_number(aux_uart_id) {
            aux.realize_irq(plic.clone() as Arc<dyn IrqSink>, irq)
                .map_err(|err| {
                    cli::CliError::runtime(format!("failed to realize {aux_uart_id}: {err}"))
                })?;
        }
        bus.map(aux.target.clone(), base, MemAttrs::rw(), None)
            .unwrap();
        info!(target: "boot", "  AUX UART @ 0x{:08X}  ({})", base, aux_uart_id);
        if let Ok(mut slot) = aux_uart_slot.lock() {
            *slot = Some(Arc::clone(&aux.console));
        }
        Some(Arc::clone(&aux.console))
    } else {
        None
    };

    // Optional SDHCI host. The SD card is backed by an in-memory copy of
    // the image passed with --sd-image (guest writes do not reach the
    // file); without the flag the slot is empty.
    if let Some(desc) = view.first_of_kind("rhetsim-io-sdhci") {
        let sd_base = view.target_base(&desc.id).unwrap_or(0x9158_0000);
        let sd_irq = view.irq_number(&desc.id).unwrap_or(142);
        let disk: Option<Box<dyn rhetsim_disk_image::BlockDevice>> = match cfg.sd_image.as_deref() {
            Some(path) => {
                let data = std::fs::read(path).map_err(|error| {
                    cli::CliError::runtime(format!("Failed to read SD image '{path}': {error}"))
                })?;
                Some(Box::new(rhetsim_disk_image::MemoryDisk::new(data)))
            }
            None => None,
        };
        let sdhci = Arc::new(rhetsim_io_sdhci::Sdhci::new(&desc.id, sd_base, disk));
        sdhci.set_irq_line(IrqLine::new(plic.clone() as Arc<dyn IrqSink>, sd_irq));
        bus.map(
            sdhci.clone() as Arc<dyn MemTarget>,
            sd_base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        info!(target: "boot", "  SDHCI   @ 0x{:08X}  (IRQ {})", sd_base, sd_irq);
    }

    // ISP register file. Built before the I2C controllers so the OV5647
    // stream-enable write can be used as the synthetic frame clock.
    let mut isp_unit = None;
    if let Some(desc) = view.first_of_kind("rhetsim-io-k230-isp") {
        let base = view.target_base(&desc.id).unwrap_or(0x9000_0000);
        let isp = Arc::new(rhetsim_io_k230_media::K230Isp::new(&desc.id, base));
        isp.set_initiator(cfg_u64(&desc.config, "initiator_id", 5) as u32);
        for (port, default_irq) in [("mi", 127u32), ("fe", 128), ("irq", 129)] {
            let irq = view
                .irq_number_for_port(&desc.id, port)
                .unwrap_or(default_irq);
            isp.attach_irq_port(port, IrqLine::new(plic.clone() as Arc<dyn IrqSink>, irq));
        }
        bus.map(
            isp.clone() as Arc<dyn MemTarget>,
            base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        info!(target: "boot", "  ISP     @ 0x{:08X}  (IRQ 127..129)", base);
        isp_unit = Some(isp);
    }

    // DesignWare I2C controllers with their attached register-file
    // slaves (the media path probes OV5647 on i2c3 and LT9611 on i2c4).
    for desc in view.units_of_kind("rhetsim-io-i2c-dw") {
        let base = view
            .target_base(&desc.id)
            .or_else(|| desc.config.get("base").and_then(|value| value.as_u64()))
            .unwrap_or(0x9140_5000);
        let i2c = build_i2c(&desc.id, &desc.config, base, isp_unit.as_ref());
        if let Some(irq) = view.irq_number(&desc.id) {
            i2c.set_irq_line(IrqLine::new(plic.clone() as Arc<dyn IrqSink>, irq));
        }
        let i2c = Arc::new(i2c);
        bus.map(
            i2c.clone() as Arc<dyn MemTarget>,
            base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        info!(target: "boot", "  I2C     @ 0x{:08X}  ({})", base, desc.id);
    }

    // GPIO banks and the CMU/RMU/SYSCTL window used by the media path.
    for desc in view.units_of_kind("rhetsim-io-gpio-k230") {
        let base = view.target_base(&desc.id).unwrap_or(0x9140_B000);
        let gpio = Arc::new(rhetsim_misc_k230::K230Gpio::new(&desc.id, base));
        bus.map(
            gpio.clone() as Arc<dyn MemTarget>,
            base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        info!(target: "boot", "  GPIO    @ 0x{:08X}  ({})", base, desc.id);
    }
    if let Some(desc) = view.first_of_kind("rhetsim-misc-k230-sysctl") {
        let base = view.target_base(&desc.id).unwrap_or(0x9110_0000);
        let sysctl = Arc::new(rhetsim_misc_k230::K230Sysctl::new(&desc.id, base));
        bus.map(
            sysctl.clone() as Arc<dyn MemTarget>,
            base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        info!(target: "boot", "  SYSCTL  @ 0x{:08X}", base);
    }

    // Optional K230 mailbox / IPCM doorbell. Four interrupt groups map to
    // PLIC sources 109..112; both cores share each group's line.
    if let Some(desc) = view.first_of_kind("rhetsim-io-mailbox") {
        let base = view.target_base(&desc.id).unwrap_or(0x9110_4000);
        let mailbox = Arc::new(rhetsim_io_mailbox::Mailbox::new(&desc.id, base));
        for group in 0..rhetsim_io_mailbox::MAILBOX_GROUPS {
            let port = format!("irq{group}");
            let irq = view
                .irq_number_for_port(&desc.id, &port)
                .unwrap_or(109 + group as u32);
            mailbox.set_irq_line(group, IrqLine::new(plic.clone() as Arc<dyn IrqSink>, irq));
        }
        bus.map(
            mailbox.clone() as Arc<dyn MemTarget>,
            base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        info!(
            target: "boot",
            "  MAILBOX @ 0x{:08X}  (IRQ 109..112)",
            base
        );
    }

    // K230 TRNG. The model existed but the boot path never mapped it, so
    // the kernel's hwrng read zeroes through the unmapped window.
    if let Some(desc) = view.first_of_kind("rhetsim-io-rng") {
        let base = view.target_base(&desc.id).unwrap_or(0x9121_3000);
        let rng = Arc::new(rhetsim_io_rng::Rng::new(&desc.id, base));
        bus.map(rng as Arc<dyn MemTarget>, base, MemAttrs::rw(), None)
            .unwrap();
        info!(target: "boot", "  RNG     @ 0x{:08X}", base);
    }

    // K230 register windows with no modelled behaviour (VO, PDMA, timers,
    // WDT/tsensor, PUF/RSA, NOC, ADC, USB). Mapping them completes the
    // boot path's address map and keeps the unmapped-MMIO trace quiet;
    // the default reads as zero, matching the previous unmapped behaviour.
    for desc in view.units_of_kind("rhetsim-misc-k230-regs") {
        let base = view
            .target_base(&desc.id)
            .or_else(|| desc.config.get("base").and_then(|value| value.as_u64()))
            .unwrap_or(0);
        let size = cfg_u64(&desc.config, "size", 0x1000);
        let readback = cfg_bool(&desc.config, "readback", false);
        let regs = Arc::new(rhetsim_misc_k230::K230Regs::new(
            &desc.id, base, size, readback,
        ));
        bus.map(regs as Arc<dyn MemTarget>, base, MemAttrs::rw(), None)
            .unwrap();
        info!(target: "boot", "  REGS    @ 0x{:08X}  ({})", base, desc.id);
    }

    let mut npu_unit: Option<BootNpu> = None;
    if let Some(desc) = npu_desc {
        let npu_base = view
            .target_base(&desc.id)
            .or_else(|| desc.config.get("base").and_then(|value| value.as_u64()))
            .unwrap_or(0x1000_1000);
        let npu_irq = view.irq_number(&desc.id).unwrap_or(11);
        let npu = build_boot_npu(desc, npu_base, npu_irq, manifest_dir)
            .map_err(|err| cli::CliError::runtime(format!("failed to build NPU: {err}")))?;
        bus.map(npu.target.clone(), npu_base, MemAttrs::rw(), None)
            .unwrap();
        info!(
            target: "boot",
            "  NPU     @ 0x{:08X}  (IRQ {})",
            npu_base, npu_irq
        );
        npu_unit = Some(npu);
    }

    // K230 KPU L2 and shared SRAM windows. The nncase runtime and the
    // KPU use these as work memory; they are mapped like DRAM so guest
    // `/dev/mem` mappings and device DMA both resolve.
    for desc in view.units_of_kind("rhetsim-mem-sram") {
        let base = view
            .target_base(&desc.id)
            .or_else(|| desc.config.get("base").and_then(|value| value.as_u64()))
            .unwrap_or(0);
        let size = cfg_usize(&desc.config, "size", 4096);
        let sram = Arc::new(rhetsim_mem_sram::Sram::with_base(&desc.id, size, base));
        bus.map(sram as Arc<dyn MemTarget>, base, MemAttrs::rw(), None)
            .unwrap();
        info!(
            target: "boot",
            "  SRAM    @ 0x{:08X}  ({} KiB)",
            base,
            size / 1024
        );
    }

    // K230 KPU and AI2D. Both are programmed through /dev/mem MMIO; the
    // vendor kernel drivers only poll and acknowledge interrupts. Timed
    // devices share one platform clock; the timing coordinator advances it
    // with the CLINT time base.
    let ns_per_tick = 1_000_000_000 / TIMEBASE_HZ;
    let device_clock = Clock::manual();
    let mut kpu_unit: Option<KpuUnit> = None;
    let mut kpu_config = serde_json::Value::Null;
    if let Some(desc) = view.first_of_kind("rhetsim-accel-kpu") {
        kpu_config = desc.config.clone();
        let base = view
            .target_base(&desc.id)
            .or_else(|| desc.config.get("base").and_then(|value| value.as_u64()))
            .unwrap_or(0x8040_0000);
        let irq = view.irq_number(&desc.id).unwrap_or(189);
        let fidelity = boot_unit_fidelity(desc)
            .map_err(|error| cli::CliError::runtime(format!("KPU fidelity: {error}")))?;
        match fidelity {
            FidelityLevel::Functional => {
                let mut kpu = rhetsim_accel_kpu::Kpu::new(&desc.id, base);
                kpu.set_initiator(cfg_u64(&desc.config, "initiator_id", 2) as u32);
                kpu.attach_irq(IrqLine::new(plic.clone() as Arc<dyn IrqSink>, irq));
                let kpu = Arc::new(kpu);
                bus.map(
                    kpu.clone() as Arc<dyn MemTarget>,
                    base,
                    MemAttrs::rw(),
                    None,
                )
                .unwrap();
                kpu_unit = Some(KpuUnit::Functional(kpu));
            }
            level => {
                let timing = rhetsim_perf_kpu::timing::KpuTiming::for_fidelity(level)
                    .expect("timed fidelity level")
                    .with_config(&desc.config);
                let mut kpu = rhetsim_perf_kpu::KpuPerf::with_clock(
                    &desc.id,
                    base,
                    timing,
                    device_clock.clone(),
                    ns_per_tick,
                    TimingKind::Loose,
                );
                kpu.set_initiator(cfg_u64(&desc.config, "initiator_id", 2) as u32);
                kpu.attach_irq(IrqLine::new(plic.clone() as Arc<dyn IrqSink>, irq));
                let kpu = Arc::new(kpu);
                bus.map(
                    kpu.clone() as Arc<dyn MemTarget>,
                    base,
                    MemAttrs::rw(),
                    None,
                )
                .unwrap();
                kpu_unit = Some(KpuUnit::Performance(kpu));
            }
        }
        info!(
            target: "boot",
            "  KPU     @ 0x{:08X}  (IRQ {}, model={})",
            base,
            irq,
            kpu_unit.as_ref().map(|kpu| kpu.model_name()).unwrap_or("none")
        );
    }

    let mut ai2d_unit: Option<Ai2dUnit> = None;
    let mut ai2d_config = serde_json::Value::Null;
    if let Some(desc) = view.first_of_kind("rhetsim-accel-ai2d") {
        ai2d_config = desc.config.clone();
        let base = view
            .target_base(&desc.id)
            .or_else(|| desc.config.get("base").and_then(|value| value.as_u64()))
            .unwrap_or(0x8040_0C00);
        let irq = view.irq_number(&desc.id).unwrap_or(191);
        let fidelity = boot_unit_fidelity(desc)
            .map_err(|error| cli::CliError::runtime(format!("AI2D fidelity: {error}")))?;
        match fidelity {
            FidelityLevel::Functional => {
                let mut ai2d = rhetsim_accel_ai2d::Ai2d::new(&desc.id, base);
                ai2d.set_initiator(cfg_u64(&desc.config, "initiator_id", 3) as u32);
                ai2d.attach_irq(IrqLine::new(plic.clone() as Arc<dyn IrqSink>, irq));
                let ai2d = Arc::new(ai2d);
                bus.map(
                    ai2d.clone() as Arc<dyn MemTarget>,
                    base,
                    MemAttrs::rw(),
                    None,
                )
                .unwrap();
                ai2d_unit = Some(Ai2dUnit::Functional(ai2d));
            }
            level => {
                let timing = rhetsim_perf_ai2d::Ai2dTiming::for_fidelity(level)
                    .expect("timed fidelity level")
                    .with_config(&desc.config);
                let mut ai2d = rhetsim_perf_ai2d::Ai2dPerf::with_clock(
                    &desc.id,
                    base,
                    timing,
                    device_clock.clone(),
                    ns_per_tick,
                    TimingKind::Loose,
                );
                ai2d.set_initiator(cfg_u64(&desc.config, "initiator_id", 3) as u32);
                ai2d.attach_irq(IrqLine::new(plic.clone() as Arc<dyn IrqSink>, irq));
                let ai2d = Arc::new(ai2d);
                bus.map(
                    ai2d.clone() as Arc<dyn MemTarget>,
                    base,
                    MemAttrs::rw(),
                    None,
                )
                .unwrap();
                ai2d_unit = Some(Ai2dUnit::Performance(ai2d));
            }
        }
        info!(
            target: "boot",
            "  AI2D    @ 0x{:08X}  (IRQ {}, model={})",
            base,
            irq,
            ai2d_unit
                .as_ref()
                .map(|ai2d| ai2d.model_name())
                .unwrap_or("none")
        );
    }

    let timing = TimingCoordinator::new("boot-timing");
    if let Some(kpu) = &kpu_unit {
        kpu.add_timing(&timing).map_err(|error| {
            cli::CliError::runtime(format!("cannot register KPU timing: {error}"))
        })?;
    }
    if let Some(ai2d) = &ai2d_unit {
        ai2d.add_timing(&timing).map_err(|error| {
            cli::CliError::runtime(format!("cannot register AI2D timing: {error}"))
        })?;
    }

    // Media pipeline: CSI/VI and ISP register files plus the DeWarp/VSE
    // frame writer. The VSE injects deterministic frames into the VB
    // buffers programmed by the kernel and raises IRQ 204.
    if let Some(desc) = view.first_of_kind("rhetsim-io-k230-csi") {
        let base = view.target_base(&desc.id).unwrap_or(0x9000_9000);
        let csi = Arc::new(rhetsim_io_k230_media::K230Csi::new(&desc.id, base));
        bus.map(
            csi.clone() as Arc<dyn MemTarget>,
            base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        info!(target: "boot", "  CSI     @ 0x{:08X}", base);
    }
    let mut vse_unit = None;
    if let Some(desc) = view.first_of_kind("rhetsim-io-k230-vse") {
        let base = view.target_base(&desc.id).unwrap_or(0x9000_8000);
        let vse = Arc::new(rhetsim_io_k230_media::K230Vse::new(&desc.id, base));
        vse.set_initiator(cfg_u64(&desc.config, "initiator_id", 4) as u32);
        for (port, default_irq) in [("dwe", 130u32), ("irq", 204)] {
            let irq = view
                .irq_number_for_port(&desc.id, port)
                .unwrap_or(default_irq);
            vse.attach_irq_port(port, IrqLine::new(plic.clone() as Arc<dyn IrqSink>, irq));
        }
        bus.map(
            vse.clone() as Arc<dyn MemTarget>,
            base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        info!(target: "boot", "  VSE     @ 0x{:08X}  (IRQ 204)", base);
        vse_unit = Some(vse);
    }
    if let Some(desc) = view.first_of_kind("rhetsim-io-k230-dsi") {
        let base = view.target_base(&desc.id).unwrap_or(0x9085_0000);
        let dsi = Arc::new(rhetsim_io_k230_media::K230Dsi::new(&desc.id, base));
        bus.map(
            dsi.clone() as Arc<dyn MemTarget>,
            base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        info!(target: "boot", "  DSI     @ 0x{:08X}", base);
    }

    // The finisher inherits the QEMU virt address, which some boards use
    // for real devices (the K230 vendor IPCM shared zone lives at
    // 0x100000). Platforms that own that window get the relocated syscon
    // window selected above.
    if test_base != 0 {
        bus.map(
            finisher.clone() as Arc<dyn MemTarget>,
            test_base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
    }

    for device in devices {
        let backend = VirtioBlk::from_path(Path::new(&device.disk)).map_err(|err| {
            cli::CliError::runtime(format!(
                "cannot open virtio-blk disk '{}': {err}",
                device.disk
            ))
        })?;
        let guest_mem: Arc<dyn GuestMem> = Arc::new(DramGuestMem::new(
            Arc::clone(&dram_host),
            dram_base,
            dram_size as u64,
        ));
        let irq = IrqLine::new(plic.clone() as Arc<dyn IrqSink>, device.irq);
        let mmio = Arc::new(VirtioMmio::new(
            device.base,
            device.size,
            Box::new(backend),
            guest_mem,
            irq,
        ));
        bus.map(
            mmio as Arc<dyn MemTarget>,
            device.base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        info!(
            target: "boot",
            "  virtio-blk @ 0x{:08X} (IRQ {}) <- {}",
            device.base, device.irq, device.disk
        );
    }

    let mut net_mmios: Vec<Arc<VirtioMmio>> = Vec::new();
    if let Some(kind) = net_kind.clone() {
        let backend =
            VirtioNet::with_kind(VIRTIO_NET_MAC, kind, Arc::new(NullKicker)).map_err(|err| {
                cli::CliError::runtime(format!("cannot create virtio-net backend: {err}"))
            })?;
        let guest_mem: Arc<dyn GuestMem> = Arc::new(DramGuestMem::new(
            Arc::clone(&dram_host),
            dram_base,
            dram_size as u64,
        ));
        let irq = IrqLine::new(plic.clone() as Arc<dyn IrqSink>, net_irq);
        let mmio = Arc::new(VirtioMmio::new(
            net_base,
            VIRTIO_MMIO_SIZE,
            Box::new(backend),
            guest_mem,
            irq,
        ));
        bus.map(
            mmio.clone() as Arc<dyn MemTarget>,
            net_base,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        net_mmios.push(mmio);
        info!(target: "boot", "  virtio-net @ 0x{:08X} (IRQ {})", net_base, net_irq);
    }

    let mut pci_host: Option<Arc<Mutex<PciHost>>> = None;
    if !pci_devices.is_empty() || !slot_specs.is_empty() {
        let pci = Arc::new(Mutex::new(PciHost::with_ecam_base(PCI_ECAM_BASE)));
        for (index, spec) in pci_devices.iter().enumerate() {
            let mut host = pci
                .lock()
                .map_err(|_| cli::CliError::runtime("PCI host bridge lock poisoned"))?;
            let bdf = host
                .next_bdf()
                .ok_or_else(|| cli::CliError::runtime("no free PCIe root port"))?;
            drop(host);
            let guest_mem: Arc<dyn GuestMem> = Arc::new(DramGuestMem::new(
                Arc::clone(&dram_host),
                dram_base,
                dram_size as u64,
            ));
            let irq_base = PCI_INTX_IRQ_BASE + index as u32 * PCI_INTX_LINES_PER_PORT;
            let irq = IrqLine::new(plic.clone() as Arc<dyn IrqSink>, irq_base);
            let (label, backend): (&str, Box<dyn VirtioBackend>) = match spec {
                PciDeviceSpec::Blk { disk } => {
                    let blk = VirtioBlk::from_path(Path::new(disk)).map_err(|err| {
                        cli::CliError::runtime(format!(
                            "cannot open PCIe virtio-blk disk '{disk}': {err}"
                        ))
                    })?;
                    ("virtio-blk", Box::new(blk))
                }
                PciDeviceSpec::Net { kind } => {
                    let net = VirtioNet::with_kind(
                        VIRTIO_PCI_NET_MAC,
                        kind.clone(),
                        Arc::new(NullKicker),
                    )
                    .map_err(|err| {
                        cli::CliError::runtime(format!(
                            "cannot create PCIe virtio-net backend: {err}"
                        ))
                    })?;
                    ("virtio-net", Box::new(net))
                }
            };
            let mut device = VirtioPci::new(bdf, backend, guest_mem, Arc::new(NullMsiSender));
            device.set_intx_line(irq);
            let mut host = pci
                .lock()
                .map_err(|_| cli::CliError::runtime("PCI host bridge lock poisoned"))?;
            host.add_device(Box::new(device)).map_err(|err| {
                cli::CliError::runtime(format!("cannot attach PCIe {label}: {err}"))
            })?;
            info!(
                target: "boot",
                "  pci {label} @ {:02x}:{:02x}.{} (INTx IRQ {})",
                bdf.0, bdf.1, bdf.2, irq_base
            );
        }
        {
            let mut host = pci
                .lock()
                .map_err(|_| cli::CliError::runtime("PCI host bridge lock poisoned"))?;
            for slot in slot_specs {
                let bdf = slot
                    .bdf
                    .ok_or_else(|| cli::CliError::runtime("slot is missing a fixed BDF"))?;
                host.declare_slot(
                    (bdf.bus, bdf.device, bdf.function),
                    slot.window.map(|window| (window.base, window.size)),
                    slot.guest_requests,
                )
                .map_err(|error| cli::CliError::runtime(format!("slot '{}': {error}", slot.id)))?;
                info!(
                    target: "boot",
                    "  pci slot '{}' @ {:02x}:{:02x}.{} window={:?} guest_requests={}",
                    slot.id,
                    bdf.bus,
                    bdf.device,
                    bdf.function,
                    slot.window.map(|window| (window.base, window.size)),
                    slot.guest_requests
                );
            }
            let endpoint_sink = plic.clone() as Arc<dyn IrqSink>;
            host.set_endpoint_irq_sink(endpoint_sink);
            let irq_sink = plic.clone() as Arc<dyn IrqSink>;
            host.set_root_port_irq_handler(Box::new(move |gsi, level| {
                let port = u32::from(gsi.saturating_sub(ROOT_PORT_GSI_BASE));
                // Slot root ports advertise INTB (pin 2) so pciehp has its
                // own PLIC source apart from endpoint INTA (pin 1).
                let irq = PCI_INTX_IRQ_BASE + port * PCI_INTX_LINES_PER_PORT + 1;
                let _ = if level {
                    irq_sink.raise(irq)
                } else {
                    irq_sink.lower(irq)
                };
            }));
        }
        if !slot_specs.is_empty() {
            // Slot completion service needs the root memory bus for child DMA
            // views; those mappings are added below before boot starts.
            info!(
                target: "boot",
                "  pci hotplug slots: {} (initial presence configured by manifest)",
                slot_specs.len()
            );
        }
        bus.map(
            Arc::new(PciEcamTarget {
                pci: pci.clone(),
                base: PCI_ECAM_BASE,
                size: PCI_ECAM_SIZE,
            }) as Arc<dyn MemTarget>,
            PCI_ECAM_BASE,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        bus.map(
            Arc::new(PciMmioTarget {
                pci: pci.clone(),
                base: PCI_MMIO_BASE,
                size: PCI_MMIO_SIZE,
            }) as Arc<dyn MemTarget>,
            PCI_MMIO_BASE,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        pci_host = Some(pci);
    }
    install_root_boundary_views(
        root_views,
        &mut bus,
        Arc::clone(&plic),
        &plic_desc.id,
        dram_base,
        dram_size as u64,
    )
    .map_err(cli::CliError::runtime)?;
    arm_boot_boundaries(boundaries.as_mut_slice()).map_err(cli::CliError::runtime)?;
    let mut child_machines = boot::power::prepare_boot_children(
        active_children.as_slice(),
        child_scopes.as_mut_slice(),
        power,
        manifest_dir,
        !jit_disabled,
        *reboots > 0,
    )
    .map_err(cli::CliError::runtime)?;
    if !boot.sequence.is_empty() {
        let mut backend = boot::sequence::CliBootBackend {
            children: active_children.as_slice(),
            machines: &mut child_machines,
            scopes: child_scopes.as_mut_slice(),
            power: &mut *power,
            boundaries: boundaries.as_mut_slice(),
            logs: child_logs.as_mut_slice(),
            console_out: &mut *console_out,
            all_output: &mut *all_output,
            manifest_dir,
            jit: !jit_disabled,
            root_released: false,
        };
        rhetsim_runtime::BootSequencer::run(&mut backend, &boot.sequence)
            .map_err(|error| cli::CliError::runtime(format!("boot sequence: {error}")))?;
        info!(
            target: "boot",
            "boot sequence: {} step(s) complete (root_released={})",
            boot.sequence.len(),
            backend.root_released
        );
    }
    let bus = Arc::new(bus);
    let slot_service = if slot_specs.is_empty() {
        None
    } else {
        let host = pci_host
            .as_ref()
            .cloned()
            .ok_or_else(|| cli::CliError::runtime("slot controller has no PCI host"))?;
        Some(
            BootSlotService::new(
                slot_specs,
                slot_templates,
                host,
                Arc::clone(&bus),
                manifest_dir,
                slot_actions,
            )
            .map_err(cli::CliError::runtime)?,
        )
    };
    if let Some(npu) = &npu_unit {
        realize_boot_unit(
            &npu.unit,
            Some(Arc::clone(&bus)),
            Some((plic.clone() as Arc<dyn IrqSink>, npu.irq)),
        )
        .map_err(|err| cli::CliError::runtime(format!("failed to realize NPU: {err}")))?;
    }
    if let Some(kpu) = &kpu_unit {
        kpu.set_bus(Arc::clone(&bus));
    }
    if let Some(ai2d) = &ai2d_unit {
        ai2d.set_bus(Arc::clone(&bus));
    }
    if let Some(vse) = &vse_unit {
        vse.set_bus(Arc::clone(&bus));
        if let Some(limit) = frame_limit {
            vse.set_frame_limit(limit);
        }
    }
    if let Some(isp) = &isp_unit {
        isp.set_bus(Arc::clone(&bus));
        if let Some(limit) = frame_limit {
            isp.set_frame_limit(limit);
        }
    }

    // The UART IRQ comes from the manifest (QEMU virt uses source 10; the
    // K230 uses source 16). Per hart, PLIC context 2*hart is the M-mode
    // output (MEIP) and 2*hart+1 is the S-mode output (SEIP).
    boot_uart
        .realize_irq(plic.clone() as Arc<dyn IrqSink>, uart_irq)
        .map_err(|err| cli::CliError::runtime(format!("failed to realize UART0: {err}")))?;

    let mut cpus: Vec<rhetsim_cpu_riscv::RiscvCpu> = Vec::with_capacity(num_harts);
    for (hart, desc) in cpu_descs.iter().enumerate() {
        let cpu_config = rhetsim_cpu_riscv::RiscvCpuConfig::from_json(&desc.config)
            .map_err(cli::CliError::runtime)?;
        let mut cpu = cpu_config
            .build(&desc.id, Some(bus.clone()), dram_base)
            .map_err(cli::CliError::runtime)?;
        let time_clint = clint.clone();
        cpu.set_time_source(Arc::new(move || time_clint.mtime()));
        cpu.set_hartid(if local_core_view { 0 } else { hart as u64 });
        cpu.set_initiator(hart as u32);
        cpu.set_irq_line(
            RiscvIrqLine::MTimer,
            Arc::new(ClintLine::new(clint.clone(), hart, true)),
        );
        cpu.set_irq_line(
            RiscvIrqLine::MSoft,
            Arc::new(ClintLine::new(clint.clone(), hart, false)),
        );
        cpu.set_irq_line(
            RiscvIrqLine::MExt,
            Arc::new(PlicContextLine::new(plic.clone(), hart * 2)),
        );
        cpu.set_irq_line(
            RiscvIrqLine::SExt,
            Arc::new(PlicContextLine::new(plic.clone(), hart * 2 + 1)),
        );
        // K230-style supervisor CLINT windows (sip/stimecmp). On other
        // platforms the compare registers stay at their reset value and
        // the lines never assert.
        cpu.set_irq_line(
            RiscvIrqLine::SSoft,
            Arc::new(ClintLine::new_supervisor_soft(clint.clone(), hart)),
        );
        cpu.set_irq_line(
            RiscvIrqLine::STimer,
            Arc::new(ClintLine::new_supervisor_timer(clint.clone(), hart)),
        );
        cpus.push(cpu);
    }

    // Per-instruction trace must not run through cached JIT basic blocks.
    if cfg.trace_jit_disabled {
        info!(target: "boot", "instruction trace enabled; JIT disabled");
        for cpu in &mut cpus {
            cpu.set_jit_enabled(false);
        }
    }
    if cfg.no_jit {
        info!(target: "boot", "JIT disabled by --no-jit");
        for cpu in &mut cpus {
            cpu.set_jit_enabled(false);
        }
    }

    let mut mttcg_mode = if mttcg_active {
        mttcg.effective_mode(!jit_disabled)
    } else {
        mttcg::MttcgMode::Safe
    };
    if mttcg_active && mttcg_mode == mttcg::MttcgMode::Fast && !cfg!(target_arch = "x86_64") {
        warn!(
            target: "boot",
            "MTTCG fast mode is only validated on x86-64; using safe mode"
        );
        mttcg_mode = mttcg::MttcgMode::Safe;
    }

    // Firmware, kernel and DTB are shared in DRAM; load them through hart 0.
    let fw_result = load_image(&mut cpus[0], fw_data, fw_addr, dram_base, "Firmware")?;
    let _kernel_result = load_image(&mut cpus[0], kernel_data, kernel_addr, dram_base, "Kernel")?;
    cpus[0].load_binary(dtb_data, dtb_addr - dram_base);
    info!(target: "loader", "  DTB       {:>8} bytes -> 0x{:08X} (raw)", dtb_data.len(), dtb_addr);
    trace!(target: trace_cat::LOADER, addr = format_args!("0x{:08X}", dtb_addr), size = dtb_data.len(), "load dtb raw");

    if let Some(data) = initrd_data.as_ref() {
        cpus[0].load_binary(data, initrd_addr - dram_base);
        info!(target: "loader", "  Initrd    {:>8} bytes -> 0x{:08X} (raw)", data.len(), initrd_addr);
        trace!(target: trace_cat::LOADER, addr = format_args!("0x{:08X}", initrd_addr), size = data.len(), "load initrd raw");
    }

    let entry_pc = fw_result.entry.unwrap_or(fw_addr);

    // Big-core firmware (K230 RT-Smart): loaded next to the little-core
    // image and started on the harts the little-core DTB does not cover.
    let big_entry = if let Some(data) = big_core_data.as_deref() {
        let loaded = load_image(&mut cpus[0], data, big_core_addr, dram_base, "Big core")?;
        loaded.entry.unwrap_or(big_core_addr)
    } else {
        0
    };

    // MTTCG safe mode routes every guest access through the locked bus, so
    // the direct-DRAM fast path is disabled there. Fast mode uses a raw
    // shared DRAM buffer plus the direct pointer.
    if mttcg_active && mttcg_mode == mttcg::MttcgMode::Fast {
        match dram_host.enable_mttcg_raw() {
            Some(dm) => info!(
                target: "boot",
                "MTTCG fast mode: raw DRAM at 0x{:08X} ({} MiB)",
                dm.base(),
                dm.size() / (1024 * 1024)
            ),
            None => {
                warn!(
                    target: "boot",
                    "DRAM buffer is not 8-byte aligned; falling back to MTTCG safe mode"
                );
                mttcg_mode = mttcg::MttcgMode::Safe;
            }
        }
    }
    let use_direct_dram = !mttcg_active || mttcg_mode == mttcg::MttcgMode::Fast;
    let direct_dram = if use_direct_dram {
        Some(dram_host.host_info())
    } else {
        None
    };
    for (hart, cpu) in cpus.iter_mut().enumerate() {
        if let Some((dram_ptr, dram_host_base, dram_sz)) = direct_dram {
            cpu.set_dram_direct(dram_ptr, dram_host_base, dram_sz);
        }
        cpu.set_reg(10, if local_core_view { 0 } else { hart as u64 }); // a0 = hartid
        if hart > 0 && big_core_data.is_some() {
            // The big-core image carries its own FW_FDT; a1 is unused.
            cpu.set_reg(11, 0);
            cpu.set_pc(big_entry);
        } else {
            cpu.set_reg(11, dtb_addr); // a1 = DTB
            cpu.set_pc(entry_pc);
        }
    }
    info!(target: "boot", "  Entry PC  0x{:08X} ({} harts)", entry_pc, num_harts);
    if big_core_data.is_some() {
        info!(
            target: "boot",
            "  Big core  0x{:08X} (harts 1..{})",
            big_entry, num_harts
        );
    }

    Ok(RootMachine {
        cpus,
        clint,
        plic,
        aux_uart,
        boot_stop,
        finisher,
        child_machines,
        net_mmios,
        pci_host,
        slot_service,
        timing,
        kpu_unit,
        kpu_config,
        ai2d_unit,
        ai2d_config,
        vse_unit,
        isp_unit,
        mttcg_mode,
    })
}
