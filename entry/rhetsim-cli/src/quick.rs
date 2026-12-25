//! QEMU-style quick mode: flags → flat manifest → generated DTB → boot.
//!
//! This is a preset layer over the same manifest/FDT/boot path used by
//! manifest mode. `-machine` selects a board, `-cpu/-m/-smp` override the
//! preset, and the DTB is generated from the resulting manifest unless the
//! user supplies one with `-dtb`.

use crate::cli::args::ParsedArgs;
use rhetsim_core::error::OrchestrationError;
use rhetsim_fdt::{ChosenPatch, Fdt};
use rhetsim_manifest::manifest::{BusDesc, Manifest};
use rhetsim_manifest::ManifestDocument;
use rhetsim_realizer::count_cpu_nodes;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct QuickConfig {
    pub machine: String,
    pub arch: Option<String>,
    pub cpu: Option<String>,
    pub memory: Option<u64>,
    pub smp: Option<usize>,
    /// Optional socket count for a generated `/cpus/cpu-map`; `None` keeps
    /// the flat topology (no cpu-map node).
    pub sockets: Option<usize>,
    pub firmware: Option<String>,
    pub kernel: Option<String>,
    pub initrd: Option<String>,
    pub dtb: Option<String>,
    pub append: Option<String>,
    /// Disk images attached through virtio-mmio block devices.
    pub virtio_blk: Vec<String>,
    pub nographic: bool,
    pub dtb_out: Option<String>,
    pub print_manifest: bool,
    pub print_dtb: bool,
    /// OpenSBI/Linux boot bundle for the inner RISC-V SoC (`--riscv-soc`).
    pub inner_os: Option<String>,
    /// File for the inner SoC UART; stdout when omitted.
    pub inner_uart_log: Option<String>,
    /// FIFO for host keyboard input to the inner SoC UART.
    pub inner_uart_input: Option<String>,
    /// Attach the endpoint's virtio-blk function.
    pub riscv_soc_virtio_blk: bool,
    /// Use the inner OpenSBI/Linux service for virtio-blk.
    pub riscv_soc_virtio_inner: bool,
    /// Attach a virtio-iommu and route endpoint DMA through IOVA translation.
    pub riscv_soc_iommu: bool,
    /// Put the endpoint on the host Linux vDPA subsystem (implies the inner
    /// service and virtio-iommu).
    pub riscv_soc_vdpa: bool,
    /// Virtio-net backend for the endpoint's SR-IOV VFs.
    pub riscv_soc_vf_net: Option<String>,
}

impl Default for QuickConfig {
    fn default() -> Self {
        Self {
            machine: rhetsim_control::builtin_presets::default_machine()
                .as_str()
                .to_string(),
            arch: None,
            cpu: None,
            memory: None,
            smp: None,
            sockets: None,
            firmware: None,
            kernel: None,
            initrd: None,
            dtb: None,
            append: None,
            virtio_blk: Vec::new(),
            nographic: false,
            dtb_out: None,
            print_manifest: false,
            print_dtb: false,
            inner_os: None,
            inner_uart_log: None,
            inner_uart_input: None,
            riscv_soc_virtio_blk: false,
            riscv_soc_virtio_inner: false,
            riscv_soc_iommu: false,
            riscv_soc_vdpa: false,
            riscv_soc_vf_net: None,
        }
    }
}

impl QuickConfig {
    pub fn to_overrides(&self) -> rhetsim_control::Overrides {
        rhetsim_control::Overrides {
            cpu: self.cpu.clone(),
            memory: self.memory,
            smp: self.smp,
            sockets: self.sockets,
            firmware: self.firmware.as_ref().map(PathBuf::from),
            kernel: self.kernel.as_ref().map(PathBuf::from),
            initrd: self.initrd.as_ref().map(PathBuf::from),
            dtb: self.dtb.as_ref().map(PathBuf::from),
            append: self.append.clone(),
            virtio_blk: self.virtio_blk.iter().map(PathBuf::from).collect(),
            backend: None,
            fidelity: None,
            machine: Default::default(),
        }
    }
}

pub fn parse(args: &[String]) -> Result<QuickConfig, OrchestrationError> {
    parse_parsed(&ParsedArgs::parse(args)?)
}

/// Build the quick-mode configuration from an already parsed command line.
/// Scalars keep the last occurrence, matching the historical quick parser.
fn parse_parsed(parsed: &ParsedArgs) -> Result<QuickConfig, OrchestrationError> {
    if let Some(other) = parsed.positionals().first() {
        return Err(format!("unexpected argument '{other}' in quick mode").into());
    }
    let mut config = QuickConfig::default();
    let arch_arg = parsed.str_last("--arch");
    if let Some(arch) = arch_arg {
        let canonical = rhetsim_control::builtin_presets::normalize_arch(&arch)?;
        config.arch = Some(canonical.to_string());
    }
    match parsed.str_last("-machine") {
        Some(machine) => {
            if let Some(arch) = config.arch.as_deref() {
                if let Some(machine_arch) = rhetsim_control::builtin_presets::machine_arch(&machine)
                {
                    if machine_arch != arch {
                        return Err(format!(
                            "architecture '{arch}' does not match machine '{machine}' ({machine_arch})"
                        ).into());
                    }
                }
            }
            config.machine = machine;
        }
        None => {
            let Some(arch) = config.arch.as_deref() else {
                return Err(
                    "missing architecture: specify --arch <riscv64|x86_64> or -machine <name>"
                        .into(),
                );
            };
            config.machine = rhetsim_control::builtin_presets::default_machine_for_arch(arch)
                .ok_or_else(|| format!("no default machine for architecture '{arch}'"))?
                .to_string();
        }
    }
    if let Some(value) = parsed.str_last("-cpu") {
        config.cpu = Some(value);
    }
    if let Some(value) = parsed.str_last("-m") {
        config.memory = Some(parse_size(&value)?);
    }
    if let Some(value) = parsed.str_last("-smp") {
        let (smp, sockets) = parse_smp(&value)?;
        config.smp = Some(smp);
        config.sockets = sockets;
    }
    if let Some(value) = parsed.str_last("--firmware") {
        config.firmware = Some(value);
    }
    if let Some(value) = parsed.str_last("--kernel") {
        config.kernel = Some(value);
    }
    if let Some(value) = parsed.str_last("--initrd") {
        config.initrd = Some(value);
    }
    if let Some(value) = parsed.str_last("--dtb") {
        config.dtb = Some(value);
    }
    if let Some(value) = parsed.str_last("-append") {
        config.append = Some(value);
    }
    config.virtio_blk = parsed.str_all("--virtio-blk");
    config.nographic = parsed.flag("-nographic");
    if let Some(value) = parsed.str_last("--dtb-out") {
        config.dtb_out = Some(value);
    }
    config.print_manifest = parsed.flag("--print-manifest");
    config.print_dtb = parsed.flag("--print-dtb");
    if let Some(value) = parsed.str_last("--inner-os") {
        config.inner_os = Some(value);
    }
    if let Some(value) = parsed.str_last("--inner-uart-log") {
        config.inner_uart_log = Some(value);
    }
    if let Some(value) = parsed.str_last("--inner-uart-input") {
        config.inner_uart_input = Some(value);
    }
    config.riscv_soc_virtio_blk = parsed.flag("--riscv-soc-virtio-blk");
    config.riscv_soc_virtio_inner = parsed.flag("--riscv-soc-virtio-inner");
    config.riscv_soc_iommu = parsed.flag("--riscv-soc-iommu");
    config.riscv_soc_vdpa = parsed.flag("--riscv-soc-vdpa");
    if let Some(value) = parsed.str_last("--riscv-soc-vf-net") {
        config.riscv_soc_vf_net = Some(value);
    }
    Ok(config)
}

pub fn parse_smp(value: &str) -> Result<(usize, Option<usize>), OrchestrationError> {
    let mut parts = value.split(',');
    let first = parts.next().unwrap_or_default();
    let (cpus, mut sockets) = match first.split_once('=') {
        Some(("cpus", count)) => (count, None),
        Some((key, _)) => {
            return Err(format!("unsupported -smp key '{key}' (expected cpus or sockets)").into())
        }
        None => (first, None),
    };
    let smp: usize = cpus
        .parse()
        .map_err(|_| format!("invalid -smp value '{value}'"))?;
    for part in parts {
        let (key, raw) = part
            .split_once('=')
            .ok_or_else(|| format!("invalid -smp option '{part}' (expected key=value)"))?;
        match key {
            "sockets" => {
                let count: usize = raw
                    .parse()
                    .map_err(|_| format!("invalid -smp sockets value '{raw}'"))?;
                if count == 0 {
                    return Err("-smp sockets must be at least 1".into());
                }
                if sockets.replace(count).is_some() {
                    return Err("-smp sockets specified more than once".into());
                }
            }
            other => {
                return Err(OrchestrationError::invalid_input(format!(
                    "unsupported -smp option '{other}' (only sockets is supported)"
                )))
            }
        }
    }
    if !(1..=64).contains(&smp) {
        return Err(format!("-smp must be between 1 and 64, got {smp}").into());
    }
    if let Some(sockets) = sockets {
        if sockets > smp {
            return Err(format!("-smp sockets={sockets} exceeds the {smp} CPUs").into());
        }
        if !smp.is_multiple_of(sockets) {
            return Err(format!("-smp {smp} is not divisible by sockets={sockets}").into());
        }
    }
    Ok((smp, sockets))
}

pub fn parse_size(value: &str) -> Result<u64, OrchestrationError> {
    let mut text = value.trim().to_ascii_lowercase();
    if text.is_empty() {
        return Err("-m requires a size".into());
    }
    if text.ends_with('b') {
        text.pop();
    }
    let multiplier = match text.as_bytes().last().copied() {
        Some(b'k') => {
            text.pop();
            1024
        }
        Some(b'm') => {
            text.pop();
            1024 * 1024
        }
        Some(b'g') => {
            text.pop();
            1024 * 1024 * 1024
        }
        _ => 1,
    };
    let number: u64 = text
        .parse()
        .map_err(|_| format!("invalid memory size '{value}'"))?;
    number
        .checked_mul(multiplier)
        .filter(|size| *size > 0)
        .ok_or_else(|| format!("invalid memory size '{value}'").into())
}

pub fn validate_external_dtb(
    manifest: &Manifest,
    fdt: &Fdt,
    config: &QuickConfig,
) -> Result<(), OrchestrationError> {
    let cpus = count_cpu_nodes(fdt);
    let expected_cpus = manifest_cpu_count(manifest)?;
    if cpus != expected_cpus {
        return Err(OrchestrationError::invalid_input(format!(
            "external DTB describes {cpus} CPUs but the machine has {expected_cpus}"
        )));
    }

    let expected = manifest_dram_size(manifest)?;
    let actual = fdt_memory_size(fdt)?;
    let memory_mismatch = if config.memory.is_some() {
        actual != expected
    } else {
        // A board DTB may describe only the memory Linux should manage
        // (firmware/reserved regions excluded), but cannot exceed guest DRAM.
        actual > expected
    };
    if memory_mismatch {
        return Err(OrchestrationError::invalid_input(format!(
            "external DTB memory is {} MiB but the machine has {} MiB",
            actual / (1024 * 1024),
            expected / (1024 * 1024)
        )));
    }

    if config.initrd.is_some() {
        let chosen = fdt
            .find("/chosen")
            .ok_or_else(|| "external DTB has no /chosen node".to_string())?;
        if chosen.property("linux,initrd-start").is_none()
            || chosen.property("linux,initrd-end").is_none()
        {
            return Err(
                "external DTB lacks /chosen linux,initrd-start/end; rebuild it or omit -initrd"
                    .into(),
            );
        }
    }
    Ok(())
}

fn manifest_cpu_count(manifest: &Manifest) -> Result<usize, OrchestrationError> {
    let catalog = crate::catalog().map_err(|error| format!("catalog: {error}"))?;
    Ok(manifest
        .units
        .iter()
        .filter(|unit| {
            rhetsim_kit::behavior::class_has_role(
                Some(&catalog),
                &unit.kind,
                rhetsim_kit::ComponentRole::Executable,
            ) && rhetsim_kit::behavior::class_has_role(
                Some(&catalog),
                &unit.kind,
                rhetsim_kit::ComponentRole::BootProtocol,
            )
        })
        .count())
}

fn manifest_dram_size(manifest: &Manifest) -> Result<u64, OrchestrationError> {
    // The catalog is the only metadata source for roles.
    let catalog = crate::catalog().map_err(|error| format!("catalog: {error}"))?;
    let drams: std::collections::HashSet<&str> = manifest
        .units
        .iter()
        .filter(|unit| {
            rhetsim_kit::behavior::class_has_role(
                Some(&catalog),
                &unit.kind,
                rhetsim_kit::ComponentRole::MainMemory,
            )
        })
        .map(|unit| unit.id.as_str())
        .collect();
    let mut total = 0u64;
    for bus in &manifest.buses {
        if let BusDesc::Mem { targets, .. } = bus {
            for target in targets {
                if drams.contains(target.unit.as_str()) {
                    let size = target
                        .size
                        .ok_or_else(|| format!("DRAM target '{}' has no size", target.unit))?;
                    total = total
                        .checked_add(size)
                        .ok_or_else(|| "DRAM size overflow".to_string())?;
                }
            }
        }
    }
    if total == 0 {
        return Err("manifest has no sized DRAM target".into());
    }
    Ok(total)
}

fn fdt_memory_size(fdt: &Fdt) -> Result<u64, OrchestrationError> {
    let address_cells = fdt
        .root
        .cells("#address-cells")
        .and_then(|cells| cells.first().copied())
        .unwrap_or(2) as usize;
    let size_cells = fdt
        .root
        .cells("#size-cells")
        .and_then(|cells| cells.first().copied())
        .unwrap_or(2) as usize;
    let stride = address_cells + size_cells;
    if stride == 0 {
        return Err("DTB declares zero address/size cells".into());
    }

    let mut total = 0u64;
    let mut found = false;
    for node in &fdt.root.children {
        if !node.name.starts_with("memory@") {
            continue;
        }
        let Some(reg) = node.cells("reg") else {
            continue;
        };
        for chunk in reg.chunks(stride) {
            if chunk.len() < stride {
                break;
            }
            let size = cells_to_u64(&chunk[address_cells..])?;
            total = total
                .checked_add(size)
                .ok_or_else(|| "DTB memory size overflow".to_string())?;
            found = true;
        }
    }
    if !found {
        return Err("external DTB has no /memory node".into());
    }
    Ok(total)
}

fn cells_to_u64(cells: &[u32]) -> Result<u64, OrchestrationError> {
    match cells.len() {
        1 => Ok(cells[0] as u64),
        2 => Ok(((cells[0] as u64) << 32) | cells[1] as u64),
        other => Err(format!("unsupported cell count {other}").into()),
    }
}

use crate::cli::CliError;

fn quick_usage(error: impl Into<String>) -> CliError {
    CliError::usage(error)
}

fn quick_runtime(error: impl Into<String>) -> CliError {
    CliError::runtime(error)
}

fn reject_unsupported_options(parsed: &ParsedArgs) -> Result<(), CliError> {
    if parsed.flag("--cross-model") {
        return Err(quick_usage(
            "--cross-model is not supported in quick mode; use manifest mode",
        ));
    }
    for flag in [
        "--fidelity",
        "--fidelity-for",
        "--kpu-model",
        "--ai2d-model",
    ] {
        if parsed.str(flag).is_some() {
            return Err(quick_usage(format!(
                "{flag} is not supported in quick mode; use manifest mode"
            )));
        }
    }
    Ok(())
}

fn x86_overrides(
    config: &QuickConfig,
    parsed: &ParsedArgs,
) -> Result<rhetsim_control::X86Overrides, CliError> {
    let payload = config.kernel.as_ref().map(PathBuf::from);
    let firmware = config.firmware.as_ref().map(PathBuf::from);
    // x86 payload classification and bzImage defaults belong to the x86
    // provider/BootProtocol; quick mode only forwards explicit user options.
    let mode = parsed.str("--mode").map(|value| value.to_string());
    let load_addr = parse_opt_addr(parsed, "--load-addr").map_err(quick_usage)?;
    let entry = parse_opt_addr(parsed, "--entry").map_err(quick_usage)?;
    let stack = parse_opt_addr(parsed, "--stack").map_err(quick_usage)?;
    let virtio_blk = parsed
        .str_all("--virtio-blk")
        .into_iter()
        .map(PathBuf::from)
        .collect();
    Ok(rhetsim_control::X86Overrides {
        payload,
        firmware,
        mode,
        load_addr,
        entry,
        stack,
        vcpus: None,
        memory_size: None,
        cmdline: config.append.clone(),
        initrd: config.initrd.as_ref().map(PathBuf::from),
        virtio_blk,
        virtio_console: parsed.flag("--virtio-console"),
        virtio_rng: parsed.flag("--virtio-rng"),
        virtio_net: parsed.flag("--virtio-net"),
        net_backend: parsed.str("--net-backend").map(|value| value.to_string()),
        console: Some(true),
        acpi: Some(true),
        virtio_iommu: false,
        riscv_soc: parsed.flag("--riscv-soc"),
        riscv_soc_inner_os: config.inner_os.as_ref().map(PathBuf::from),
        riscv_soc_inner_uart_log: config.inner_uart_log.as_ref().map(PathBuf::from),
        riscv_soc_inner_uart_input: config.inner_uart_input.as_ref().map(PathBuf::from),
        riscv_soc_firmware: parsed.str("--riscv-soc-firmware").map(PathBuf::from),
        riscv_soc_virtio_blk: config.riscv_soc_virtio_blk,
        riscv_soc_virtio_inner: config.riscv_soc_virtio_inner,
        riscv_soc_iommu: config.riscv_soc_iommu,
        riscv_soc_vdpa: config.riscv_soc_vdpa,
        riscv_soc_vf_net: config.riscv_soc_vf_net.clone(),
    })
}

fn parse_opt_addr(parsed: &ParsedArgs, flag: &str) -> Result<Option<u64>, OrchestrationError> {
    let Some(value) = parsed.str(flag) else {
        return Ok(None);
    };
    let parsed = match value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => value.parse::<u64>(),
    };
    parsed
        .map(Some)
        .map_err(|_| format!("{flag}: invalid address '{value}'").into())
}

pub fn run(parsed: &ParsedArgs, diag: &crate::cli::logging::Options) -> Result<(), CliError> {
    try_run(parsed, diag)
}

fn quick_overrides(
    config: &QuickConfig,
    parsed: &ParsedArgs,
) -> Result<rhetsim_control::Overrides, CliError> {
    let mut overrides = config.to_overrides();
    let x86 = x86_overrides(config, parsed)?;
    let value = serde_json::to_value(x86)
        .map_err(|error| quick_usage(format!("serialize x86 quick config: {error}")))?;
    overrides.machine.insert(
        rhetsim_manifest::x86_quick::MACHINE_CONFIG_KEY.to_string(),
        value,
    );
    Ok(overrides)
}

fn try_run(parsed: &ParsedArgs, diag: &crate::cli::logging::Options) -> Result<(), CliError> {
    reject_unsupported_options(parsed)?;
    let checker_mode = crate::frontend::parse_checker_mode(parsed)?;
    let config = parse_parsed(parsed).map_err(quick_usage)?;
    let overrides = quick_overrides(&config, parsed)?;
    let machine = rhetsim_control::MachineRef::new(config.machine.clone());
    let source = rhetsim_control::ManifestSource::Quick {
        machine: machine.clone(),
        overrides: Box::new(overrides.clone()),
    };
    let registry = rhetsim_control::builtin_presets::default_registry();
    let provider = registry
        .resolve(&machine)
        .map_err(|error| quick_usage(error.to_string()))?;
    let request = rhetsim_control::Request::Quick {
        machine,
        overrides: Box::new(overrides),
    };
    let mut resolved = request.resolve(&registry).map_err(|error| match error {
        rhetsim_core::error::RhetError::Io(_) => quick_runtime(error.to_string()),
        _ => quick_usage(error.to_string()),
    })?;
    let manifest_dir = resolved.manifest_dir.clone();
    let boot_dtb = resolved.boot_dtb;
    let mut temp_dtb: Option<TempDtb> = None;
    let mut runtime_dtb = false;

    if provider.prepares_dtb() {
        let ManifestDocument::Author(manifest) = &mut resolved.document else {
            return Err(quick_runtime("quick manifest must be an author manifest"));
        };
        let model = manifest.name.clone();
        let (temp, runtime) =
            prepare_dtb(manifest, &config, &model, boot_dtb).map_err(quick_runtime)?;
        temp_dtb = temp;
        runtime_dtb = runtime;
    }

    if config.print_manifest || config.print_dtb {
        if config.print_manifest {
            if config.dtb_out.is_none() && runtime_dtb {
                eprintln!("# note: boot.dtb is materialized at runtime; use --dtb-out to write it");
            }
            crate::inspect::run(
                &rhetsim_control::InspectAction::PrintManifest,
                &resolved.document,
                &manifest_dir,
                false,
            )
            .map_err(quick_runtime)?;
        }
        drop(temp_dtb);
        return Ok(());
    }

    if let Some(action) = crate::inspect::action(parsed).map_err(quick_usage)? {
        crate::inspect::run(
            &action,
            &resolved.document,
            &manifest_dir,
            parsed.flag("--tree"),
        )
        .map_err(quick_runtime)?;
        drop(temp_dtb);
        return Ok(());
    }

    let ManifestDocument::Author(manifest) = &resolved.document else {
        return Err(quick_runtime("quick manifest must be an author manifest"));
    };
    provider
        .validate_quick_boot(manifest)
        .map_err(quick_usage)?;
    crate::run_document(
        &resolved.document,
        &manifest_dir,
        &source,
        parsed,
        diag,
        checker_mode,
        crate::RunContext::default(),
    )?;
    drop(temp_dtb);
    Ok(())
}

fn prepare_dtb(
    manifest: &mut Manifest,
    config: &QuickConfig,
    model: &str,
    embedded_dtb: Option<&'static [u8]>,
) -> Result<(Option<TempDtb>, bool), OrchestrationError> {
    let mut temp_dtb: Option<TempDtb> = None;
    let mut runtime_dtb = false;
    let topology_override = config.cpu.is_some()
        || config.memory.is_some()
        || config.smp.is_some()
        || config.sockets.is_some();

    if let Some(path) = &config.dtb {
        let bytes = std::fs::read(path).map_err(|error| format!("read DTB '{path}': {error}"))?;
        let bytes = if let Some(append) = &config.append {
            rhetsim_fdt::patch_chosen_bytes(
                &bytes,
                &ChosenPatch {
                    bootargs: Some(append.clone()),
                    initrd: None,
                },
            )
            .map_err(|error| format!("patch DTB '{path}': {error}"))?
        } else {
            bytes
        };

        let fdt = Fdt::parse(&bytes).map_err(|error| format!("parse DTB '{path}': {error}"))?;
        if config.print_dtb {
            print!("{}", fdt.to_dts());
        }
        if !config.print_manifest && !config.print_dtb {
            validate_external_dtb(manifest, &fdt, config)?;
        }
        if let Some(out) = &config.dtb_out {
            std::fs::write(out, &bytes).map_err(|error| format!("write DTB '{out}': {error}"))?;
            manifest.boot.dtb = Some(out.clone());
        } else if config.append.is_some() {
            let temp = TempDtb::write(&bytes)?;
            manifest.boot.dtb = Some(temp.path().to_string_lossy().into_owned());
            temp_dtb = Some(temp);
            runtime_dtb = true;
        } else {
            manifest.boot.dtb = Some(path.clone());
        }
    } else if let Some(embedded) = embedded_dtb.filter(|_| !topology_override) {
        runtime_dtb = true;
        let mut bytes = embedded.to_vec();
        if let Some(append) = &config.append {
            bytes = rhetsim_fdt::patch_chosen_bytes(
                &bytes,
                &ChosenPatch {
                    bootargs: Some(append.clone()),
                    initrd: None,
                },
            )
            .map_err(|error| format!("patch machine DTB: {error}"))?;
        }
        let fdt = Fdt::parse(&bytes)
            .map_err(|error| format!("parse machine DTB for '{model}': {error}"))?;
        if config.print_dtb {
            print!("{}", fdt.to_dts());
        }
        if let Some(out) = &config.dtb_out {
            std::fs::write(out, &bytes).map_err(|error| format!("write DTB '{out}': {error}"))?;
            manifest.boot.dtb = Some(out.clone());
        } else if !config.print_manifest && !config.print_dtb {
            let temp = TempDtb::write(&bytes)?;
            manifest.boot.dtb = Some(temp.path().to_string_lossy().into_owned());
            temp_dtb = Some(temp);
        } else {
            manifest.boot.dtb = Some("<embedded>".to_string());
        }
    } else {
        runtime_dtb = true;
        let options = rhetsim_realizer::system_desc::SystemDtbOptions {
            model: Some(format!("rhetsim,{model}")),
            bootargs: Some(
                config
                    .append
                    .clone()
                    .unwrap_or_else(rhetsim_control::builtin_presets::default_bootargs),
            ),
            initrd: None,
        };
        let catalog = crate::catalog().map_err(|error| format!("catalog: {error}"))?;
        let tree = rhetsim_realizer::system_desc::generate_dtb_tree(manifest, &catalog, &options)
            .map_err(|error| format!("build DTB: {error}"))?;
        let bytes = tree
            .to_bytes()
            .map_err(|error| format!("serialize DTB: {error}"))?;

        if config.print_dtb {
            print!("{}", tree.to_dts());
        }
        if let Some(out) = &config.dtb_out {
            std::fs::write(out, &bytes).map_err(|error| format!("write DTB '{out}': {error}"))?;
            manifest.boot.dtb = Some(out.clone());
        } else if !config.print_manifest && !config.print_dtb {
            let temp = TempDtb::write(&bytes)?;
            manifest.boot.dtb = Some(temp.path().to_string_lossy().into_owned());
            temp_dtb = Some(temp);
        } else {
            manifest.boot.dtb = Some("<generated>".to_string());
        }
    }
    Ok((temp_dtb, runtime_dtb))
}

struct TempDtb {
    path: PathBuf,
}

impl TempDtb {
    fn write(bytes: &[u8]) -> Result<Self, OrchestrationError> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("rhetsim-quick-{}-{stamp}.dtb", std::process::id()));
        std::fs::write(&path, bytes)
            .map_err(|error| format!("write {}: {error}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDtb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
