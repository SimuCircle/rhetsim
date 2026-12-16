//! Per-boot root machine assembly: architecture-specific CPU, firmware and
//! MTTCG wiring around the generic `Realizer` platform prepared by
//! [`crate::boot::root::prepare_root_platform`].

use super::child::ChildMachine;
use crate::boot::arch::riscv::config::{RootConfig, RootRuntime};
use crate::boot::find_shared;
use crate::boot::hotplug::BootSlotService;
use crate::boot::root::prepare_root_platform;
use crate::mttcg::MttcgMode;
use crate::*;
use rhetsim_core::bus::timing_coordinator::TimingCoordinator;
use rhetsim_core::unit::UnitId;
use rhetsim_intc_clint::Clint;
use rhetsim_intc_plic::Plic;
use rhetsim_misc_sifive_test::SiFiveTest;
use rhetsim_realizer::DomainRuntime;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// The assembled root machine for one boot.
pub(crate) struct RootMachine {
    /// Root runtime realized by the generic `Realizer`; keeps all device
    /// units, IRQ routers and host memory alive for the boot loop.
    pub(crate) _root_domain: DomainRuntime,
    pub(crate) cpus: Vec<rhetsim_cpu_riscv::RiscvCpu>,
    pub(crate) clint: Arc<rhetsim_intc_clint::Clint>,
    pub(crate) plic: Arc<rhetsim_intc_plic::Plic>,
    pub(crate) uart: Arc<dyn ConsoleIo>,
    pub(crate) aux_uart: Option<Arc<dyn ConsoleIo>>,
    pub(crate) boot_stop: Arc<AtomicBool>,
    pub(crate) finisher: Arc<SiFiveTest>,
    pub(crate) child_machines: Vec<Option<ChildMachine>>,
    pub(crate) poll_units: Vec<Arc<Mutex<Box<dyn Unit>>>>,
    pub(crate) slot_service: Option<BootSlotService>,
    pub(crate) timing: Arc<TimingCoordinator>,
    pub(crate) kpu_unit: Option<KpuUnit>,
    pub(crate) kpu_config: serde_json::Value,
    pub(crate) ai2d_unit: Option<Ai2dUnit>,
    pub(crate) ai2d_config: serde_json::Value,
    pub(crate) metrics_units: Vec<Arc<Mutex<Box<dyn Unit>>>>,
    pub(crate) mttcg_mode: MttcgMode,
}

/// Assemble a fresh root machine for one boot.
pub(crate) fn assemble_machine<'a>(
    cfg: &RootConfig<'a>,
    rt: &mut RootRuntime<'a>,
) -> Result<RootMachine, cli::CliError> {
    let view = &cfg.view;
    let big_core_data = cfg.big_core_data.as_deref();
    let big_core_addr = cfg.big_core_addr;
    let dtb_data: &[u8] = &cfg.dtb_data;
    let dtb_addr = cfg.dtb_addr;
    let local_core_view = cfg.local_core_view;
    let num_harts = cfg.num_harts;
    let dram_base = cfg.dram_base;
    let jit_disabled = cfg.jit_disabled;
    let mttcg_active = cfg.mttcg_active;
    let mttcg = &cfg.mttcg;

    let crate::boot::root::RootPlatform {
        domain: mut root,
        uart: uart_console,
        aux_uart,
        boot_stop,
        dram_host,
        child_machines,
        poll_units,
        slot_service,
        timing,
        kpu_unit,
        kpu_config,
        ai2d_unit,
        ai2d_config,
        metrics_units,
    } = prepare_root_platform(cfg, rt)?;
    let clint: Arc<Clint> = find_shared(&root)
        .ok_or_else(|| cli::CliError::runtime("root machine requires a RISC-V CLINT unit"))?;
    let plic: Arc<Plic> = find_shared(&root)
        .ok_or_else(|| cli::CliError::runtime("root machine requires a RISC-V PLIC unit"))?;
    let finisher: Arc<SiFiveTest> = find_shared(&root).ok_or_else(|| {
        cli::CliError::runtime("root machine requires a SiFive test finisher unit")
    })?;
    finisher.set_stop(boot_stop.clone());

    // Architecture-specific CPU wiring: time source, interrupt lines and
    // hart ids. CPUs were constructed by the RISC-V ComponentClass.
    let cpu_descs: Vec<_> = view.units_of_kind("rhetsim-cpu-riscv").collect();
    let mut cpus: Vec<rhetsim_cpu_riscv::RiscvCpu> = Vec::with_capacity(num_harts);
    for desc in cpu_descs.iter() {
        let mut cpu = {
            let unit = root
                .units
                .take(&UnitId::new(desc.id.clone()))
                .ok_or_else(|| {
                    cli::CliError::runtime(format!(
                        "CPU unit '{}' is missing after realization",
                        desc.id
                    ))
                })?;
            let any = unit.into_any().ok_or_else(|| {
                cli::CliError::runtime(format!("CPU unit '{}' cannot be extracted", desc.id))
            })?;
            let boxed = any.downcast::<rhetsim_cpu_riscv::RiscvCpu>().map_err(|_| {
                cli::CliError::runtime(format!("CPU unit '{}' has an unexpected type", desc.id))
            })?;
            *boxed
        };
        // Per-hart interrupt lines and the time source are wired by the CPU
        // during realize through the HartIrqProvider contract.
        if local_core_view {
            cpu.set_hartid(0);
        }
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
        MttcgMode::Safe
    };
    if mttcg_active && mttcg_mode == MttcgMode::Fast && !cfg!(target_arch = "x86_64") {
        warn!(
            target: "boot",
            "MTTCG fast mode is only validated on x86-64; using safe mode"
        );
        mttcg_mode = MttcgMode::Safe;
    }

    // Firmware, kernel, DTB and initrd are materialized and the standard
    // a0/a1/pc handoff applied by the CPU itself during realize (BootProtocol
    // prepare_boot). The CLI-composed big-core image and the patched DTB
    // (bootargs/initrd/board nodes) are still loaded here: the realizer reads
    // the raw file, and DTB patching moves into the platform in a later step.
    cpus[0].load_binary(dtb_data, dtb_addr - dram_base);
    info!(target: "loader", "  DTB       {:>8} bytes -> 0x{:08X} (raw)", dtb_data.len(), dtb_addr);

    // Optional big-core firmware: loaded next to the primary image and started
    // on the harts the primary DTB does not cover.
    let big_entry = if let Some(data) = big_core_data {
        let loaded = load_image(&mut cpus[0], data, big_core_addr, dram_base, "Big core")?;
        loaded.entry.unwrap_or(big_core_addr)
    } else {
        0
    };

    // MTTCG safe mode routes every guest access through the locked bus, so
    // the direct-DRAM fast path is disabled there. Fast mode uses a raw
    // shared DRAM buffer plus the direct pointer.
    if mttcg_active && mttcg_mode == MttcgMode::Fast {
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
                mttcg_mode = MttcgMode::Safe;
            }
        }
    }
    let use_direct_dram = !mttcg_active || mttcg_mode == MttcgMode::Fast;
    let direct_dram = if use_direct_dram {
        Some(dram_host.host_info())
    } else {
        None
    };
    for (hart, cpu) in cpus.iter_mut().enumerate() {
        if let Some((dram_ptr, dram_host_base, dram_sz)) = direct_dram {
            cpu.set_dram_direct(dram_ptr, dram_host_base, dram_sz);
        }
        if local_core_view {
            cpu.set_reg(10, 0); // a0 = 0 in the shared hart-id namespace
        }
        if hart > 0 && big_core_data.is_some() {
            // The big-core image carries its own FW_FDT; a1 is unused.
            cpu.set_reg(11, 0);
            cpu.set_pc(big_entry);
        }
    }
    info!(target: "boot", "  {} hart(s) wired; entry set at realize", num_harts);
    if big_core_data.is_some() {
        info!(
            target: "boot",
            "  Big core  0x{:08X} (harts 1..{})",
            big_entry, num_harts
        );
    }

    Ok(RootMachine {
        _root_domain: root,
        cpus,
        clint,
        plic,
        uart: uart_console,
        aux_uart,
        boot_stop,
        finisher,
        child_machines,
        poll_units,
        slot_service,
        timing,
        kpu_unit,
        kpu_config,
        ai2d_unit,
        ai2d_config,
        metrics_units,
        mttcg_mode,
    })
}
