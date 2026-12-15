//! Root boot configuration and cross-boot runtime state.

use super::hotplug::{parse_slot_actions, BootSlotAction};
use crate::boot::console::ConsoleState;
use crate::cli::args::ParsedArgs;
use crate::mttcg::MttcgConfig;
use crate::*;
use rhetsim_hotplug::SlotSpec;
use rhetsim_manifest::{
    BootDesc, Boundary, DomainView, ExecutionScope, PowerManager, SlotTemplateDesc,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Static configuration for the root machine, resolved once before the reboot loop.
pub(crate) struct RootConfig<'a> {
    pub(crate) view: DomainView<'a>,
    pub(crate) root_views: Vec<BootBoundaryViewHandle>,
    pub(crate) manifest_dir: PathBuf,
    pub(crate) devices: Vec<VirtioBlkSpec>,
    pub(crate) net_kind: Option<NetBackendKind>,
    pub(crate) pci_devices: Vec<PciDeviceSpec>,
    /// Predeclared hotplug slots for the boot path.
    pub(crate) slot_specs: Vec<SlotSpec>,
    /// Slot templates used by the boot hotplug controller.
    pub(crate) slot_templates: Vec<SlotTemplateDesc>,
    /// Scheduled test-only slot actions (`--slot-action-at`).
    pub(crate) slot_actions: Vec<BootSlotAction>,
    pub(crate) net_base: u64,
    pub(crate) net_irq: u32,
    pub(crate) boot: BootDesc,
    pub(crate) fw_data: Vec<u8>,
    pub(crate) kernel_data: Vec<u8>,
    pub(crate) dtb_data: Vec<u8>,
    pub(crate) initrd_data: Option<Vec<u8>>,
    pub(crate) big_core_data: Option<Vec<u8>>,
    pub(crate) fw_addr: u64,
    pub(crate) kernel_addr: u64,
    pub(crate) dtb_addr: u64,
    pub(crate) initrd_addr: u64,
    pub(crate) big_core_addr: u64,
    pub(crate) dram_size: usize,
    pub(crate) dram_base: u64,
    pub(crate) clint_harts: usize,
    pub(crate) clint_base: u64,
    pub(crate) plic_base: u64,
    pub(crate) plic_sources: usize,
    pub(crate) plic_contexts: usize,
    pub(crate) plic_auto_complete: bool,
    pub(crate) local_core_view: bool,
    pub(crate) num_harts: usize,
    pub(crate) test_base: u64,
    pub(crate) mem_dumps: Vec<(u64, usize)>,
    pub(crate) mem_bin_dumps: Vec<(u64, usize, String)>,
    pub(crate) max_steps: u64,
    pub(crate) interactive: bool,
    pub(crate) frame_limit: Option<u64>,
    pub(crate) jit_disabled: bool,
    pub(crate) trace_jit_disabled: bool,
    pub(crate) no_jit: bool,
    pub(crate) no_init_early_stop: bool,
    pub(crate) sd_image: Option<String>,
    pub(crate) mttcg: MttcgConfig,
    pub(crate) mttcg_active: bool,
    pub(crate) uart_base: u64,
    pub(crate) uart_irq: u32,
    pub(crate) aux_uart_id: String,
    pub(crate) max_reboots: u64,
}

/// Mutable state shared across root reboots.
pub(crate) struct RootRuntime<'a> {
    pub(crate) boundaries: Vec<Box<dyn Boundary>>,
    pub(crate) power: PowerManager,
    pub(crate) child_scopes: Vec<ExecutionScope>,
    pub(crate) active_children: Vec<ActiveChildSpec<'a>>,
    pub(crate) child_logs: Vec<Option<std::fs::File>>,
    pub(crate) hooks: Box<dyn profiles::BootHooks>,
    pub(crate) console: ConsoleState,
    pub(crate) all_output: Vec<u8>,
    pub(crate) steps_total: u64,
    pub(crate) idle_ticks_total: u64,
    pub(crate) reboots: u64,
    pub(crate) poweroff: bool,
    pub(crate) guest_failure: bool,
    pub(crate) reset_exhausted: bool,
    pub(crate) child_stop_completed: bool,
    pub(crate) exit_time_ns: u64,
    pub(crate) timeline_base_ns: u64,
    pub(crate) last_pc: u64,
    pub(crate) last_mode: u8,
    pub(crate) last_halted: bool,
    pub(crate) dump_dram: Option<Arc<dyn HostMemory>>,
    pub(crate) dump_base: u64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare<'a>(
    plan: &mut BootPlan<'a>,
    manifest_dir: &Path,
    parsed: &ParsedArgs,
    max_steps: u64,
    interactive: bool,
    diag: &cli::logging::Options,
    em1: Option<&composition::adapters::em1::Em1Binding>,
) -> Result<(RootConfig<'a>, RootRuntime<'a>), cli::CliError> {
    let root_views = prepare_boundary_views(std::mem::take(&mut plan.children.root_views));
    let boundaries = std::mem::take(&mut plan.children.boundaries);
    let power = std::mem::take(&mut plan.children.power);
    let child_scopes = std::mem::take(&mut plan.children.scopes);
    let mut boot_domains = std::mem::take(&mut plan.children.boot_domains);

    let view = plan.root.clone();
    info!(
        target: "boot",
        "boot asset plan: {} domain(s)",
        plan.boot_assets.domains.len()
    );
    let profile = profiles::resolve(view.profile()).map_err(cli::CliError::usage)?;
    if profile.name() != "generic" {
        info!(target: "boot", "machine profile: {}", profile.name());
    }
    let hooks = profile.hooks(parsed).map_err(cli::CliError::runtime)?;
    let frame_limit = hooks.frame_limit();
    if !boundaries.is_empty() {
        info!(
            target: "boot",
            "boundaries: {} ({} root side views)",
            boundaries.len(),
            root_views.len()
        );
        for boundary in &boundaries {
            info!(
                target: "boot",
                "  {} kind={} state={} sides={}",
                boundary.id(),
                boundary.kind().name(),
                boundary.state().name(),
                boundary.sides().len()
            );
        }
    }
    let mut always_on = usize::from(power.is_always_on(&rhetsim_component::DomainPath::root()));
    for child in &plan.child_views {
        always_on += usize::from(power.is_always_on(child.path()));
    }
    info!(
        target: "boot",
        "Power: {} grants, {} always_on",
        power.grants().len(),
        always_on
    );
    let passive_children: Vec<_> = plan
        .child_views
        .iter()
        .filter(|child| {
            !boot_domains
                .iter()
                .any(|booted| &booted.path == child.path())
        })
        .collect();
    if !passive_children.is_empty() {
        info!(
            target: "boot",
            "passive child domains: {} (realized, not executed)",
            passive_children.len()
        );
        for child in passive_children {
            info!(
                target: "boot",
                "  {}  units={}  boot=passive",
                child.path().as_str(),
                child.units().len()
            );
        }
    }
    if !boot_domains.is_empty() {
        info!(
            target: "boot",
            "active child domains: {} (executed in dedicated scopes)",
            boot_domains.len()
        );
        for child in &boot_domains {
            info!(
                target: "boot",
                "  {}  scope={}",
                child.path.as_str(),
                child.execution.scope.map(|id| id.to_string()).unwrap_or_else(|| "-".to_string())
            );
        }
    }
    for warning in &plan.children.warnings {
        warn!(target: "boot", "child domain warning: {warning}");
    }

    let boot = view.boot().cloned().unwrap_or_default();
    let slot_specs = plan.slots.clone();
    let slot_templates = plan.slot_templates.clone();
    for slot in &slot_specs {
        match slot.domain.as_deref() {
            Some("root") => {}
            Some(other) => {
                return Err(cli::CliError::runtime(format!(
                    "boot path hotplug slot '{}' uses domain '{other}'; only the root domain is supported",
                    slot.id
                )));
            }
            None => {
                return Err(cli::CliError::runtime(format!(
                    "boot path hotplug slot '{}' must declare domain = \"root\"",
                    slot.id
                )));
            }
        }
        let Some(bdf) = slot.bdf else {
            return Err(cli::CliError::runtime(format!(
                "boot path hotplug slot '{}' requires a fixed BDF",
                slot.id
            )));
        };
        if bdf.device != 0 || bdf.function > 7 {
            return Err(cli::CliError::runtime(format!(
                "boot path hotplug slot '{}' BDF {:02x}:{:02x}.{} must use device 0 and function 0..7",
                slot.id, bdf.bus, bdf.device, bdf.function
            )));
        }
    }
    let mem_dumps = parse_mem_dumps(parsed)?;
    let mem_bin_dumps = parse_mem_bin_dumps(parsed)?;
    let mttcg = mttcg::config_from_args(parsed).map_err(cli::CliError::usage)?;

    let assets = boot::assets::load_boot_assets(&boot, parsed, manifest_dir)?;
    let boot::assets::BootAssets {
        firmware: fw_data,
        kernel: kernel_data,
        dtb: mut dtb_data,
        initrd: initrd_data,
        timebase_hz,
    } = assets;

    let active = boot::children::prepare_active_children(plan, &mut boot_domains, parsed)?;
    let active_children = active.specs;
    let child_logs = active.logs;
    let memory_size = memory_override_size(parsed)?;
    // Quick mode materializes `--virtio-blk` into manifest units; prefer the
    // manifest so a quick-mode boot does not attach every disk twice.
    let mut devices = manifest_virtio_blk_specs(&view, manifest_dir);
    if devices.is_empty() {
        devices = cli_virtio_blk_specs(parsed, manifest_dir);
    }
    let net_backend = parsed.str("--net-backend");
    let net_kind = if parsed.flag("--virtio-net") {
        let spec = net_backend.as_deref().unwrap_or("user");
        match NetBackendKind::parse(spec) {
            Some(kind) => Some(kind),
            None => {
                return Err(cli::CliError::usage(format!(
                    "unknown --net-backend '{spec}' (expected null, loopback, user/slirp, \
                     socket-connect:HOST:PORT, socket-listen:HOST:PORT or tap[:NAME])"
                )));
            }
        }
    } else {
        if net_backend.is_some() {
            return Err(cli::CliError::usage("--net-backend requires --virtio-net"));
        }
        None
    };
    let pci_net_kind = if parsed.flag("--pci-virtio-net") {
        let spec = parsed
            .str("--pci-net-backend")
            .or_else(|| net_backend.clone())
            .unwrap_or_else(|| "user".to_string());
        match NetBackendKind::parse(&spec) {
            Some(kind) => Some(kind),
            None => {
                return Err(cli::CliError::usage(format!(
                    "unknown --pci-net-backend '{spec}' (expected null, loopback, user/slirp, \
                     socket-connect:HOST:PORT, socket-listen:HOST:PORT or tap[:NAME])"
                )));
            }
        }
    } else {
        if parsed.str("--pci-net-backend").is_some() {
            return Err(cli::CliError::usage(
                "--pci-net-backend requires --pci-virtio-net",
            ));
        }
        None
    };
    // Block disks first, then the NIC; each function gets its own root port.
    let mut pci_devices: Vec<PciDeviceSpec> = Vec::new();
    for disk in parsed.str_all("--pci-virtio-blk") {
        pci_devices.push(PciDeviceSpec::Blk {
            disk: resolve_disk(&disk, manifest_dir),
        });
    }
    if let Some(kind) = pci_net_kind.clone() {
        pci_devices.push(PciDeviceSpec::Net { kind });
    }
    let mut pci_ports = pci_devices.len() as u32;
    for slot in &slot_specs {
        if let Some(bdf) = slot.bdf {
            pci_ports = pci_ports.max(u32::from(bdf.bus));
        }
    }
    let pci_spec = if pci_ports == 0 {
        None
    } else {
        Some(PciDtSpec::qemu_virt(pci_ports))
    };
    let slot_actions = parse_slot_actions(parsed, timebase_hz, &slot_specs)?;
    // Place the NIC after the block devices in the virtio-mmio window.
    let mut net_base = VIRTIO_MMIO_FIRST_BASE;
    let mut net_irq = VIRTIO_MMIO_FIRST_IRQ;
    for device in &devices {
        net_base = net_base.max(device.base + device.size);
        net_irq = net_irq.max(device.irq + 1);
    }
    let bootargs = parsed
        .str("--append")
        .or_else(|| parsed.str("-append"))
        .or_else(|| boot.append.clone());

    let dram_desc = view
        .first_of_kind("rhetsim-mem-dram")
        .expect("boot_view guarantees a DRAM unit");
    let clint_desc = view
        .first_of_kind("rhetsim-intc-clint")
        .expect("boot_view guarantees a CLINT unit");
    let plic_desc = view
        .first_of_kind("rhetsim-intc-plic")
        .expect("boot_view guarantees a PLIC unit");
    let cpu_descs: Vec<&ExpandedUnit> = view.units_of_kind("rhetsim-cpu-riscv").collect();
    if cpu_descs.is_empty() {
        return Err(cli::CliError::runtime(
            "boot requires at least one rhetsim-cpu-riscv unit",
        ));
    }
    let num_harts = cpu_descs.len();
    // Optional big-core firmware: the extra harts boot their own image (K230:
    // big-core OpenSBI with an RT-Smart payload) instead of the little-core
    // OpenSBI payload. The big-core image uses its embedded FW_FDT. An EM-1
    // manifest supplies the image through its `big` domain boot description;
    // an explicit --big-core-firmware still wins. Resolve it before the DTB
    // hart check so the manifest-supplied image is accounted for.
    if let Some(binding) = em1 {
        info!(
            target: "boot",
            "EM-1 adapter: little={} big={} boundary={} big-core-firmware={} @ 0x{:08X}",
            binding.little,
            binding.big,
            binding.boundary_id,
            binding.big_firmware.display(),
            binding.big_addr
        );
    }
    let big_core_fw_path = parsed
        .str("--big-core-firmware")
        .or_else(|| em1.map(|binding| binding.big_firmware.display().to_string()));
    let dtb_harts = match rhetsim_manifest::dtb::count_cpu_nodes_bytes(&dtb_data) {
        Ok(count) => Some(count),
        Err(err) => {
            warn!(target: "boot", "could not count CPUs in the DTB: {err}");
            None
        }
    };
    if let Some(dtb_harts) = dtb_harts {
        if dtb_harts < num_harts {
            // A big-core firmware boots its own hart(s) with an embedded FDT;
            // the little-core DTB then describes only the Linux CPUs.
            if big_core_fw_path.is_some() {
                info!(
                    target: "boot",
                    "DTB describes {dtb_harts} CPUs; the other {} hart(s) run the big-core firmware",
                    num_harts - dtb_harts
                );
            } else {
                return Err(cli::CliError::runtime(format!(
                    "DTB describes {dtb_harts} CPUs but the manifest has {num_harts} harts; \
                     regenerate the DTB with `rhetsim-cli -machine ... -smp {num_harts} --dtb-out <file>` \
                     or fix the manifest"
                )));
            }
        }
        if dtb_harts > num_harts {
            warn!(
                target: "boot",
                "DTB describes {dtb_harts} CPUs but the manifest has only {num_harts} harts; \
                 the guest may try to start missing harts"
            );
        }
    }

    let dram_size = memory_size.map(|size| size as usize).unwrap_or_else(|| {
        cfg_usize(
            &dram_desc.config,
            "size",
            cfg_usize(&dram_desc.config, "size_mb", 64) * 1024 * 1024,
        )
    });
    let dram_base = cfg_u64(&dram_desc.config, "base", 0x8000_0000);
    let clint_harts = cfg_usize(&clint_desc.config, "num_harts", num_harts).max(num_harts);
    let clint_base = cfg_u64(&clint_desc.config, "base", 0x0200_0000);
    let plic_base = cfg_u64(&plic_desc.config, "base", 0x0c00_0000);
    let plic_sources = cfg_usize(&plic_desc.config, "num_sources", 64);
    let plic_contexts =
        cfg_usize(&plic_desc.config, "num_contexts", num_harts * 2).max(num_harts * 2);
    // The K230 PLIC auto-completes a claim read: the vendor RT-Smart handler
    // claims in a loop and never writes the completion register.
    let plic_auto_complete = cfg_bool(&plic_desc.config, "auto_complete_claims", false);
    // Some platforms give each core subsystem its own hart-id namespace; the
    // profile decides whether the manifest's local_core_view flags apply. The
    // arrangement only holds when the extra hart runs its own firmware; a
    // standard multi-hart cluster booting one OpenSBI image keeps distinct
    // hartids 0..N-1.
    let local_core_view = big_core_fw_path.is_some()
        && profile.local_core_view(&clint_desc.config, &plic_desc.config);
    let big_core_addr = if parsed.flag("--big-core-addr") {
        parsed.addr_checked("--big-core-addr", 0x0020_0000u64)?
    } else if let Some(binding) = em1 {
        binding.big_addr
    } else {
        0x0020_0000u64
    };
    let big_core_data = match big_core_fw_path.as_deref() {
        Some(path) => Some(std::fs::read(path).map_err(|error| {
            cli::CliError::runtime(format!(
                "Failed to read big-core firmware '{path}': {error}"
            ))
        })?),
        None => None,
    };
    if big_core_data.is_some() && num_harts < 2 {
        return Err(cli::CliError::runtime(
            "big-core firmware requires at least two harts",
        ));
    }

    let fw_addr = boot.firmware_addr.unwrap_or(dram_base);
    let kernel_addr = parsed.addr_checked(
        "--kernel-addr",
        boot.kernel_addr.unwrap_or(dram_base + 0x0020_0000),
    )?;
    let dtb_addr = parsed.addr_checked(
        "--dtb-addr",
        boot.dtb_addr.unwrap_or(dram_base + 0x0200_0000),
    )?;
    let initrd_addr = parsed.addr_checked(
        "--initrd-addr",
        boot.initrd_addr.unwrap_or(dram_base + 0x0300_0000),
    )?;

    let initrd_range = if let Some(data) = initrd_data.as_ref() {
        let initrd_end = initrd_addr
            .checked_add(data.len() as u64)
            .ok_or_else(|| cli::CliError::runtime("initrd address overflow"))?;
        if initrd_addr < dram_base || initrd_end > dram_base + dram_size as u64 {
            return Err(cli::CliError::runtime(format!(
                "initrd 0x{:08X}..0x{:08X} does not fit DRAM 0x{:08X}..0x{:08X}",
                initrd_addr,
                initrd_end,
                dram_base,
                dram_base + dram_size as u64
            )));
        }
        info!(target: "boot", "  Initrd  @ 0x{:08X}  ({} bytes)", initrd_addr, data.len());
        Some((initrd_addr, initrd_end))
    } else {
        None
    };
    let mut virtio_nodes: Vec<(u64, u64, u32)> = devices
        .iter()
        .map(|device| (device.base, device.size, device.irq))
        .collect();
    if net_kind.is_some() {
        virtio_nodes.push((net_base, VIRTIO_MMIO_SIZE, net_irq));
    }
    // The finisher normally lives at the QEMU virt address. Platforms whose
    // memory map owns that window (the K230 IPCM sits inside DRAM at
    // 0x100000) get a relocated syscon node and MMIO window instead.
    let test_base = if !view.targets_overlap(SIFIVE_TEST_BASE, SIFIVE_TEST_SIZE) {
        SIFIVE_TEST_BASE
    } else if !view.targets_overlap(SIFIVE_TEST_BASE_ALT, SIFIVE_TEST_SIZE) {
        SIFIVE_TEST_BASE_ALT
    } else {
        0
    };
    let boundary_dt: Vec<BoundaryDtSpec<'_>> = root_views
        .iter()
        .map(|view| BoundaryDtSpec {
            base: view.window_base,
            size: view.window_size,
            irq: view.irq,
            boundary_id: &view.boundary_id,
            side: view.side.name(),
        })
        .collect();
    dtb_data = patch_boot_dtb(
        &dtb_data,
        bootargs.as_deref(),
        initrd_range,
        memory_size,
        &virtio_nodes,
        &boundary_dt,
        pci_spec.as_ref(),
        (test_base != 0).then_some(test_base),
    )
    .map_err(|err| cli::CliError::runtime(format!("failed to patch DTB: {err}")))?;

    info!(target: "boot", "Boot layout:");
    info!(target: "boot", "  DRAM    @ 0x{:08X}  ({} MiB)", dram_base, dram_size / (1024 * 1024));
    info!(target: "boot", "  CLINT   @ 0x{:08X}  ({} harts)", clint_base, clint_harts);
    info!(target: "boot", "  PLIC    @ 0x{:08X}  ({} sources, {} contexts)", plic_base, plic_sources, plic_contexts);
    match dtb_harts {
        Some(dtb_harts) => info!(target: "boot", "  HARTs   {} (DTB {})", num_harts, dtb_harts),
        None => info!(target: "boot", "  HARTs   {}", num_harts),
    }
    info!(target: "boot", "  TEST    @ 0x{:08X}  ({})", test_base,
    if test_base == 0 {
        "not mapped: a platform target owns both windows"
    } else if test_base == SIFIVE_TEST_BASE {
        "poweroff/reboot"
    } else {
        "poweroff/reboot (relocated syscon)"
    });
    if net_kind.is_some() {
        info!(target: "boot", "  NET     @ 0x{:08X}  (IRQ {})", net_base, net_irq);
    }
    if pci_spec.is_some() {
        info!(
            target: "boot",
            "  PCIe    @ 0x{:08X}  (ECAM), MMIO @ 0x{:08X}  (IRQ {})",
            PCI_ECAM_BASE, PCI_MMIO_BASE, PCI_INTX_IRQ_BASE
        );
    }

    let max_reboots = parsed.num_checked("--max-reboots", 0)?;

    // MTTCG policy is static across reboots; the per-boot mode is recomputed
    // once the DRAM buffer exists.
    let jit_disabled = diag.trace_enabled(TraceCategory::Exec)
        || diag.trace_enabled(TraceCategory::Cpu)
        || parsed.flag("--no-jit");
    let mttcg_active = mttcg.enabled
        && num_harts > 1
        && active_children.is_empty()
        && slot_specs.is_empty()
        && slot_actions.is_empty()
        && parsed.str("--aux-uart-log").is_none()
        && parsed.str("--uart-input").is_none()
        && parsed.str("--aux-uart-input").is_none()
        && parsed.str_all("--uart-input-at").is_empty()
        && parsed.str_all("--aux-uart-input-at").is_empty()
        && !diag.trace_enabled(TraceCategory::Exec)
        && !diag.trace_enabled(TraceCategory::Cpu);
    if mttcg.enabled && !active_children.is_empty() {
        warn!(
            target: "boot",
            "active child domains force the sequential boot loop; MTTCG disabled"
        );
    }
    if mttcg.enabled && !mttcg_active {
        warn!(
            target: "boot",
            "MTTCG requires at least two harts, no exec/cpu trace, no --aux-uart-log \
             and no scripted UART input; using the sequential loop"
        );
    }

    let console = boot::console::prepare_console(
        &view,
        parsed,
        interactive,
        timebase_hz,
        &active_children,
        manifest_dir,
        profile.aux_uart_id(),
    )?;
    let uart_base = console.uart_base;
    let uart_irq = console.uart_irq;
    let aux_uart_id = console.aux_uart_id.clone();
    let no_jit = parsed.flag("--no-jit");
    let trace_jit_disabled =
        diag.trace_enabled(TraceCategory::Exec) || diag.trace_enabled(TraceCategory::Cpu);
    let sd_image = parsed.str("--sd-image");
    let no_init_early_stop = parsed.flag("--no-init-early-stop");

    let config = RootConfig {
        view,
        root_views,
        manifest_dir: manifest_dir.to_path_buf(),
        devices,
        net_kind,
        pci_devices,
        slot_specs,
        slot_templates,
        slot_actions,
        net_base,
        net_irq,
        boot,
        fw_data,
        kernel_data,
        dtb_data,
        initrd_data,
        big_core_data,
        fw_addr,
        kernel_addr,
        dtb_addr,
        initrd_addr,
        big_core_addr,
        dram_size,
        dram_base,
        clint_harts,
        clint_base,
        plic_base,
        plic_sources,
        plic_contexts,
        plic_auto_complete,
        local_core_view,
        num_harts,
        test_base,
        mem_dumps,
        mem_bin_dumps,
        max_steps,
        interactive,
        frame_limit,
        jit_disabled,
        trace_jit_disabled,
        no_jit,
        no_init_early_stop,
        sd_image,
        mttcg,
        mttcg_active,
        uart_base,
        uart_irq,
        aux_uart_id,
        max_reboots,
    };

    let runtime = RootRuntime {
        boundaries,
        power,
        child_scopes,
        active_children,
        child_logs,
        hooks,
        console,
        all_output: Vec::new(),
        steps_total: 0,
        idle_ticks_total: 0,
        reboots: 0,
        poweroff: false,
        guest_failure: false,
        reset_exhausted: false,
        child_stop_completed: false,
        exit_time_ns: 0,
        timeline_base_ns: 0,
        last_pc: fw_addr,
        last_mode: 0,
        last_halted: false,
        dump_dram: None,
        dump_base: 0,
    };
    Ok((config, runtime))
}
