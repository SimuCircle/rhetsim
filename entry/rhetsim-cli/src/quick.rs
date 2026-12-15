//! QEMU-style quick mode: flags → flat manifest → generated DTB → boot.
//!
//! This is a preset layer over the same manifest/FDT/boot path used by
//! manifest mode. `-machine` selects a board, `-cpu/-m/-smp` override the
//! preset, and the DTB is generated from the resulting manifest unless the
//! user supplies one with `-dtb`.

use crate::cli::args::ParsedArgs;
use rhetsim_dtb::{DtbBuilder, DtbOptions, RiscvProfileSource};
use rhetsim_fdt::{ChosenPatch, Fdt};
use rhetsim_manifest::dtb::count_cpu_nodes;
use rhetsim_manifest::manifest::{BusDesc, Manifest};
use rhetsim_manifest::ManifestDocument;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_BOOTARGS: &str = "earlycon=sbi console=ttyS0 printk.time=1";

#[derive(Debug, Clone)]
pub struct QuickConfig {
    pub machine: String,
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
}

impl Default for QuickConfig {
    fn default() -> Self {
        Self {
            machine: rhetsim_control::providers::default_machine()
                .as_str()
                .to_string(),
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
        }
    }
}

impl QuickConfig {
    fn to_overrides(&self) -> rhetsim_control::Overrides {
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
            x86: None,
        }
    }
}

/// Whether `arg` selects quick mode for the given frontend binary.
pub(crate) fn is_quick_flag_for(binary: crate::cli::Binary, arg: &str) -> bool {
    crate::options_generated::is_quick_flag_for(binary.key(), arg)
}

#[cfg(test)]
pub fn parse(args: &[String]) -> Result<QuickConfig, String> {
    parse_parsed(&ParsedArgs::parse(args)?)
}

/// Build the quick-mode configuration from an already parsed command line.
/// Scalars keep the last occurrence, matching the historical quick parser.
fn parse_parsed(parsed: &ParsedArgs) -> Result<QuickConfig, String> {
    if let Some(other) = parsed.positionals().first() {
        return Err(format!("unexpected argument '{other}' in quick mode"));
    }
    let mut config = QuickConfig::default();
    if let Some(value) = parsed.str_last("-machine") {
        config.machine = value;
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
    Ok(config)
}

fn parse_smp(value: &str) -> Result<(usize, Option<usize>), String> {
    let mut parts = value.split(',');
    let first = parts.next().unwrap_or_default();
    let (cpus, mut sockets) = match first.split_once('=') {
        Some(("cpus", count)) => (count, None),
        Some((key, _)) => {
            return Err(format!(
                "unsupported -smp key '{key}' (expected cpus or sockets)"
            ))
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
                    return Err("-smp sockets must be at least 1".to_string());
                }
                if sockets.replace(count).is_some() {
                    return Err("-smp sockets specified more than once".to_string());
                }
            }
            other => {
                return Err(format!(
                    "unsupported -smp option '{other}' (only sockets is supported)"
                ))
            }
        }
    }
    if !(1..=64).contains(&smp) {
        return Err(format!("-smp must be between 1 and 64, got {smp}"));
    }
    if let Some(sockets) = sockets {
        if sockets > smp {
            return Err(format!("-smp sockets={sockets} exceeds the {smp} CPUs"));
        }
        if !smp.is_multiple_of(sockets) {
            return Err(format!("-smp {smp} is not divisible by sockets={sockets}"));
        }
    }
    Ok((smp, sockets))
}

pub(crate) fn parse_size(value: &str) -> Result<u64, String> {
    let mut text = value.trim().to_ascii_lowercase();
    if text.is_empty() {
        return Err("-m requires a size".to_string());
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
        .ok_or_else(|| format!("invalid memory size '{value}'"))
}

fn validate_external_dtb(
    manifest: &Manifest,
    fdt: &Fdt,
    config: &QuickConfig,
) -> Result<(), String> {
    let cpus = count_cpu_nodes(fdt);
    let expected_cpus = manifest_cpu_count(manifest);
    if cpus != expected_cpus {
        return Err(format!(
            "external DTB describes {cpus} CPUs but the machine has {expected_cpus}"
        ));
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
        return Err(format!(
            "external DTB memory is {} MiB but the machine has {} MiB",
            actual / (1024 * 1024),
            expected / (1024 * 1024)
        ));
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
                    .to_string(),
            );
        }
    }
    Ok(())
}

fn manifest_has_riscv_cpu(document: &ManifestDocument) -> bool {
    match document {
        ManifestDocument::Author(manifest) => manifest.units.iter().any(|unit| {
            rhetsim_cpu_profile::CpuArch::from_unit_kind(&unit.kind)
                == Some(rhetsim_cpu_profile::CpuArch::Riscv)
        }),
        ManifestDocument::Expanded(expanded) => expanded
            .domains
            .iter()
            .flat_map(|domain| domain.units.iter())
            .any(|unit| {
                rhetsim_cpu_profile::CpuArch::from_unit_kind(&unit.kind)
                    == Some(rhetsim_cpu_profile::CpuArch::Riscv)
            }),
    }
}

fn manifest_cpu_count(manifest: &Manifest) -> usize {
    manifest
        .units
        .iter()
        .filter(|unit| rhetsim_cpu_profile::CpuArch::from_unit_kind(&unit.kind).is_some())
        .count()
}

fn manifest_dram_size(manifest: &Manifest) -> Result<u64, String> {
    let drams: std::collections::HashSet<&str> = manifest
        .units
        .iter()
        .filter(|unit| unit.kind == "rhetsim-mem-dram")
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
        return Err("manifest has no sized DRAM target".to_string());
    }
    Ok(total)
}

fn fdt_memory_size(fdt: &Fdt) -> Result<u64, String> {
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
        return Err("DTB declares zero address/size cells".to_string());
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
        return Err("external DTB has no /memory node".to_string());
    }
    Ok(total)
}

fn cells_to_u64(cells: &[u32]) -> Result<u64, String> {
    match cells.len() {
        1 => Ok(cells[0] as u64),
        2 => Ok(((cells[0] as u64) << 32) | cells[1] as u64),
        other => Err(format!("unsupported cell count {other}")),
    }
}

use crate::cli::CliError;

fn quick_usage(error: impl Into<String>) -> CliError {
    CliError::usage(error)
}

fn quick_runtime(error: impl Into<String>) -> CliError {
    CliError::runtime(error)
}

fn x86_overrides(
    config: &QuickConfig,
    parsed: &ParsedArgs,
) -> Result<rhetsim_control::X86Overrides, CliError> {
    let payload = config.kernel.as_ref().map(PathBuf::from);
    let firmware = config.firmware.as_ref().map(PathBuf::from);
    let bzimage = match &payload {
        Some(path) => {
            let bytes = std::fs::read(path).map_err(|error| {
                quick_runtime(format!("read x86 payload '{}': {error}", path.display()))
            })?;
            rhetsim_cpu_x86::bzimage::BzImage::is_bzimage(&bytes)
        }
        None => false,
    };
    let vcpus = if bzimage && parsed.flag("-smp") {
        config.smp.unwrap_or(2)
    } else {
        1
    };
    let memory = if bzimage && !parsed.flag("-m") {
        rhetsim_cpu_x86::DEFAULT_BZIMAGE_MEMORY
    } else {
        config.memory.unwrap_or(64 * 1024 * 1024)
    };
    let (mode, load_addr, entry, stack) = if bzimage {
        (None, None, None, None)
    } else {
        let mode = parsed
            .str("--mode")
            .map(|value| value.to_string())
            .unwrap_or_else(|| "real16".to_string());
        let load_addr = parse_addr(parsed, "--load-addr", 0x1000).map_err(quick_usage)?;
        let entry = parse_addr(parsed, "--entry", load_addr).map_err(quick_usage)?;
        let stack = parse_addr(parsed, "--stack", 0x8000).map_err(quick_usage)?;
        (Some(mode), Some(load_addr), Some(entry), Some(stack))
    };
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
        vcpus: Some(vcpus),
        memory_size: Some(memory),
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
    })
}

fn parse_addr(parsed: &ParsedArgs, flag: &str, default: u64) -> Result<u64, String> {
    let Some(value) = parsed.str(flag) else {
        return Ok(default);
    };
    let parsed = match value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => value.parse::<u64>(),
    };
    parsed.map_err(|_| format!("{flag}: invalid address '{value}'"))
}

pub fn run(
    parsed: &ParsedArgs,
    diag: &crate::cli::logging::Options,
    binary: crate::cli::Binary,
) -> Result<(), CliError> {
    try_run(parsed, diag, binary)
}

fn quick_overrides(
    config: &QuickConfig,
    parsed: &ParsedArgs,
) -> Result<rhetsim_control::Overrides, CliError> {
    Ok(rhetsim_control::Overrides {
        x86: Some(x86_overrides(config, parsed)?),
        ..config.to_overrides()
    })
}

fn try_run(
    parsed: &ParsedArgs,
    diag: &crate::cli::logging::Options,
    binary: crate::cli::Binary,
) -> Result<(), CliError> {
    let config = parse_parsed(parsed).map_err(quick_usage)?;
    let overrides = quick_overrides(&config, parsed)?;
    let machine = rhetsim_control::MachineRef::new(config.machine.clone());
    let source = rhetsim_control::ManifestSource::Quick {
        machine: machine.clone(),
        overrides: Box::new(overrides.clone()),
    };
    let request = rhetsim_control::Request::Quick {
        machine,
        overrides: Box::new(overrides),
    };
    let registry = rhetsim_control::providers::default_registry();
    let mut resolved = request
        .resolve(&registry)
        .map_err(|error| quick_usage(error.to_string()))?;
    let route = rhetsim_control::execute::document_route(&resolved.document, false);
    let manifest_dir = resolved.manifest_dir.clone();
    let boot_dtb = resolved.boot_dtb;
    let mut temp_dtb: Option<TempDtb> = None;
    let mut runtime_dtb = false;

    if route == rhetsim_control::execute::DocumentRoute::FirmwareBoot {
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

    if manifest_has_riscv_cpu(&resolved.document) {
        let boot = resolved.document.boot();
        if boot.and_then(|boot| boot.firmware.as_deref()).is_none() {
            return Err(quick_usage("quick mode requires -bios/-firmware"));
        }
        if boot.and_then(|boot| boot.kernel.as_deref()).is_none() {
            return Err(quick_usage("quick mode requires -kernel"));
        }
    }
    crate::run_document(
        &resolved.document,
        &manifest_dir,
        &source,
        parsed,
        diag,
        rhetsim_core::checker::CheckerMode::Off,
        crate::RunContext::default(),
        binary,
    )?;
    drop(temp_dtb);
    Ok(())
}

fn prepare_dtb(
    manifest: &mut Manifest,
    config: &QuickConfig,
    model: &str,
    embedded_dtb: Option<&'static [u8]>,
) -> Result<(Option<TempDtb>, bool), String> {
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
        let options = DtbOptions {
            model: format!("rhetsim,{model}"),
            compatible: "riscv-virtio".to_string(),
            bootargs: Some(
                config
                    .append
                    .clone()
                    .unwrap_or_else(|| DEFAULT_BOOTARGS.to_string()),
            ),
            initrd: None,
            ..DtbOptions::default()
        };
        let builder = DtbBuilder::new(manifest, &RiscvProfileSource)
            .map_err(|error| format!("build DTB: {error}"))?
            .options(options);
        let tree = builder
            .build_tree()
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
    fn write(bytes: &[u8]) -> Result<Self, String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_for(config: &QuickConfig) -> Result<Manifest, String> {
        let registry = rhetsim_control::providers::default_registry();
        let machine = rhetsim_control::MachineRef::new(config.machine.clone());
        let provider = registry
            .resolve(&machine)
            .map_err(|error| error.to_string())?;
        provider
            .build(&config.to_overrides())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_size("64M").unwrap(), 64 * 1024 * 1024);
        assert_eq!(parse_size("1G").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_size("65536K").unwrap(), 64 * 1024 * 1024);
        assert_eq!(parse_size("1048576").unwrap(), 1024 * 1024);
        assert!(parse_size("0").is_err());
        assert!(parse_size("abc").is_err());
    }

    #[test]
    fn parses_quick_flags() {
        let args = vec![
            "rhetsim-cli".to_string(),
            "-machine".to_string(),
            "advanced".to_string(),
            "-m".to_string(),
            "128M".to_string(),
            "-smp=4".to_string(),
            "-kernel".to_string(),
            "Image".to_string(),
            "-bios".to_string(),
            "fw_jump.bin".to_string(),
            "-nographic".to_string(),
            "--dtb-out".to_string(),
            "out.dtb".to_string(),
        ];
        let config = parse(&args).expect("parse");
        assert_eq!(config.machine, "advanced");
        assert_eq!(config.memory, Some(128 * 1024 * 1024));
        assert_eq!(config.smp, Some(4));
        assert_eq!(config.kernel.as_deref(), Some("Image"));
        assert_eq!(config.firmware.as_deref(), Some("fw_jump.bin"));
        assert!(config.nographic);
        assert_eq!(config.dtb_out.as_deref(), Some("out.dtb"));
        assert_eq!(
            rhetsim_control::providers::default_cpu_profile(&config.machine, config.cpu.as_deref())
                .unwrap(),
            "rhetsim-rv64-advanced"
        );
    }

    #[test]
    fn scalar_options_take_the_last_occurrence() {
        let args = vec![
            "rhetsim-cli".to_string(),
            "-machine".to_string(),
            "virt".to_string(),
            "-m".to_string(),
            "64M".to_string(),
            "--memory=128M".to_string(),
            "--firmware".to_string(),
            "first.bin".to_string(),
            "-bios".to_string(),
            "second.bin".to_string(),
        ];
        let config = parse(&args).expect("parse");
        assert_eq!(config.memory, Some(128 * 1024 * 1024));
        assert_eq!(config.firmware.as_deref(), Some("second.bin"));
    }

    #[test]
    fn parses_virtio_blk_flags() {
        let args = vec![
            "rhetsim-cli".to_string(),
            "-machine".to_string(),
            "advanced".to_string(),
            "--virtio-blk".to_string(),
            "disk.img".to_string(),
            "--virtio-blk=other.qcow2".to_string(),
        ];
        let config = parse(&args).expect("parse");
        assert_eq!(config.virtio_blk, vec!["disk.img", "other.qcow2"]);
    }

    #[test]
    fn manifest_attaches_virtio_blk_units() {
        let config = QuickConfig {
            virtio_blk: vec!["disk.img".to_string()],
            memory: Some(512 * 1024 * 1024),
            ..QuickConfig::default()
        };
        let manifest = manifest_for(&config).expect("manifest");
        let unit = manifest
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-io-virtio-blk")
            .expect("virtio-blk unit");
        assert_eq!(unit.config["backend"], "file");
        assert_eq!(unit.config["path"], "disk.img");
        let irq_connection = manifest
            .buses
            .iter()
            .find_map(|bus| match bus {
                BusDesc::Irq { connections, .. } => connections
                    .iter()
                    .find(|connection| connection.from == unit.id),
                _ => None,
            })
            .expect("virtio-blk irq connection");
        assert_eq!(irq_connection.irq, Some(1));
        let target = manifest
            .buses
            .iter()
            .find_map(|bus| match bus {
                BusDesc::Mem { targets, .. } => {
                    targets.iter().find(|target| target.unit == unit.id)
                }
                _ => None,
            })
            .expect("bus target");
        assert_eq!(
            target.base,
            crate::VIRTIO_MMIO_FIRST_BASE + crate::VIRTIO_MMIO_SIZE
        );
    }

    #[test]
    fn parses_inner_os_flags() {
        let args = vec![
            "rhetsim-cli".to_string(),
            "-machine".to_string(),
            "x86-kvm".to_string(),
            "-kernel".to_string(),
            "bzImage".to_string(),
            "--riscv-soc".to_string(),
            "--inner-os".to_string(),
            "bundle".to_string(),
            "--inner-uart-log=bundle.log".to_string(),
        ];
        let config = parse(&args).expect("parse");
        assert_eq!(config.inner_os.as_deref(), Some("bundle"));
        assert_eq!(config.inner_uart_log.as_deref(), Some("bundle.log"));
    }

    #[test]
    fn parses_riscv_soc_virtio_blk() {
        let args = vec![
            "rhetsim-cli".to_string(),
            "-machine".to_string(),
            "x86-kvm".to_string(),
            "-kernel".to_string(),
            "bzImage".to_string(),
            "--riscv-soc".to_string(),
            "--riscv-soc-virtio-blk".to_string(),
        ];
        let config = parse(&args).expect("parse");
        assert!(config.riscv_soc_virtio_blk);
    }

    #[test]
    fn parses_inner_uart_input() {
        let args = vec![
            "rhetsim-cli".to_string(),
            "-machine".to_string(),
            "x86-kvm".to_string(),
            "-kernel".to_string(),
            "bzImage".to_string(),
            "--riscv-soc".to_string(),
            "--inner-os".to_string(),
            "bundle".to_string(),
            "--inner-uart-input".to_string(),
            "run/inner-uart.in".to_string(),
        ];
        let config = parse(&args).expect("parse");
        assert_eq!(
            config.inner_uart_input.as_deref(),
            Some("run/inner-uart.in")
        );
    }

    #[test]
    fn parses_riscv_soc_vdpa() {
        let args = vec![
            "rhetsim-cli".to_string(),
            "-machine".to_string(),
            "x86-kvm".to_string(),
            "-kernel".to_string(),
            "bzImage".to_string(),
            "--riscv-soc".to_string(),
            "--inner-os".to_string(),
            "bundle".to_string(),
            "--riscv-soc-vdpa".to_string(),
        ];
        let config = parse(&args).expect("parse");
        assert!(config.riscv_soc_vdpa);
    }

    #[test]
    fn parses_riscv_soc_virtio_inner() {
        let args = vec![
            "rhetsim-cli".to_string(),
            "-machine".to_string(),
            "x86-kvm".to_string(),
            "-kernel".to_string(),
            "bzImage".to_string(),
            "--riscv-soc".to_string(),
            "--inner-os".to_string(),
            "bundle".to_string(),
            "--riscv-soc-virtio-inner".to_string(),
        ];
        let config = parse(&args).expect("parse");
        assert!(config.riscv_soc_virtio_inner);
    }

    #[test]
    fn builds_default_manifest() {
        let config = QuickConfig::default();
        let manifest = manifest_for(&config).expect("build");
        assert_eq!(manifest.name, "riscv-virt");
        assert_eq!(
            manifest
                .units
                .iter()
                .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
                .count(),
            2
        );
        let mem = manifest
            .buses
            .iter()
            .find_map(|bus| match bus {
                BusDesc::Mem { targets, .. } => Some(targets),
                _ => None,
            })
            .expect("mem bus");
        assert_eq!(mem.len(), 6);
        let dram = mem
            .iter()
            .find(|target| target.unit == "dram0")
            .expect("dram target");
        assert_eq!(dram.size, Some(64 * 1024 * 1024));
    }

    #[test]
    fn validates_external_dtb_against_overrides() {
        let config = QuickConfig::default();
        let manifest = manifest_for(&config).expect("build");
        let tree = DtbBuilder::new(&manifest, &RiscvProfileSource)
            .expect("builder")
            .options(DtbOptions {
                model: "rhetsim,riscv-virt".to_string(),
                compatible: "riscv-virtio".to_string(),
                bootargs: Some(DEFAULT_BOOTARGS.to_string()),
                ..DtbOptions::default()
            })
            .build_tree()
            .expect("tree");
        validate_external_dtb(&manifest, &tree, &config).expect("matching DTB");

        let bad_memory = QuickConfig {
            memory: Some(128 * 1024 * 1024),
            ..QuickConfig::default()
        };
        assert!(validate_external_dtb(
            &manifest_for(&bad_memory).expect("manifest"),
            &tree,
            &bad_memory
        )
        .is_err());

        let bad_smp = QuickConfig {
            smp: Some(4),
            ..QuickConfig::default()
        };
        assert!(
            validate_external_dtb(&manifest_for(&bad_smp).expect("manifest"), &tree, &bad_smp)
                .is_err()
        );
    }

    #[test]
    fn cpu_aliases_resolve() {
        for (alias, expected) in [
            ("rv64imac", "rhetsim-rv64imac"),
            ("advanced", "rhetsim-rv64-advanced"),
            ("u74", "sifive-u74"),
            ("c908", "thead-c908"),
            ("c908-full", "thead-c908-full"),
            ("c908-v", "thead-c908-v"),
        ] {
            let config = QuickConfig {
                cpu: Some(alias.to_string()),
                ..QuickConfig::default()
            };
            assert_eq!(
                rhetsim_control::providers::default_cpu_profile(
                    &config.machine,
                    config.cpu.as_deref()
                )
                .unwrap(),
                expected
            );
        }
    }

    #[test]
    fn parses_smp_with_sockets() {
        assert_eq!(parse_smp("4").unwrap(), (4, None));
        assert_eq!(parse_smp("cpus=4").unwrap(), (4, None));
        assert_eq!(parse_smp("4,sockets=2").unwrap(), (4, Some(2)));
        assert_eq!(parse_smp("cpus=4,sockets=2").unwrap(), (4, Some(2)));
        assert_eq!(parse_smp("4,sockets=1").unwrap(), (4, Some(1)));
        assert!(parse_smp("4,sockets=3").is_err());
        assert!(parse_smp("4,sockets=0").is_err());
        assert!(parse_smp("4,sockets=2,sockets=1").is_err());
        assert!(parse_smp("4,sockets=2,cores=2").is_err());
        assert!(parse_smp("4,bogus=2").is_err());
        assert!(parse_smp("0").is_err());
    }

    #[test]
    fn assigns_sockets_in_manifest() {
        let config = parse(&[
            "rhetsim-cli".to_string(),
            "-smp".to_string(),
            "4,sockets=2".to_string(),
        ])
        .expect("parse");
        assert_eq!(config.sockets, Some(2));
        let manifest = manifest_for(&config).expect("build");
        let cpu_sockets: Vec<u64> = manifest
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
            .map(|unit| unit.config["socket"].as_u64().expect("socket"))
            .collect();
        assert_eq!(cpu_sockets, vec![0, 0, 1, 1]);
    }

    #[test]
    fn default_manifest_has_no_socket_config() {
        let manifest = manifest_for(&QuickConfig::default()).expect("build");
        assert!(manifest
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
            .all(|unit| unit.config.get("socket").is_none()));
    }
}
