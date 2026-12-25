//! SoC / Board / Machine composition.
//!
//! A machine composes a board (which contains its SoC) and optional device
//! layers, and owns the boot assets. The loader merges the layers and the
//! machine's boot description into the same flat [`Manifest`] the rest of the
//! simulator already consumes.
//!
//! Composition is **field-driven**: layer roles are determined by the fields in
//! a TOML document, not by its filename. `board`, `soc` and `devices` accept
//! either a logical reference (resolved against the embedded
//! `platforms/cpu` / `platforms/device` catalog or relative files) or an inline
//! layer table. Configuration files may be complete (authoritative) or partial
//! (merged with the embedded instance for their architecture by unit/bus id).
//!
//! A machine may also name the SoC directly (`soc = ...` in the machine file)
//! for older two-layer compositions; naming a SoC in both the machine and the
//! board is an error.

pub use super::embedded_platforms::{
    default_platform_for_arch, device_names, find_platform, find_quick_platform, normalize_arch,
    platform_arch, platform_names, quick_platforms, supported_arches, EmbeddedPlatform,
    EmbeddedQuickPlatform,
};
use super::embedded_platforms::{find_device, find_platform_soc};
use crate::diagnostics::{format_parse_error, SourceIndex};
use crate::manifest::{BootDesc, BusDesc, Manifest, UnitDesc};
use crate::profile::ProfileDesc;
use rhetsim_core::error::{RhetError, RhetResult};
pub use rhetsim_core::slot::SlotSpec;
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// A machine composes one board (which contains its SoC), optional device
/// layers, and owns the boot assets. A machine without `board` uses the
/// embedded CPU platform selected by `arch`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineDef {
    pub name: String,
    /// Optional base machine file (relative to this file) whose composition,
    /// boot description and slots are inherited. Current fields override the
    /// base; `devices` and `slots` append.
    #[serde(default)]
    pub extends: Option<PathBuf>,
    /// Architecture used to select the default embedded platform when the
    /// machine does not name a complete board.
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub soc: Option<LayerRef>,
    #[serde(default)]
    pub board: Option<LayerRef>,
    /// Device projects or inline device layers composed with the host.
    #[serde(default)]
    pub devices: Vec<LayerRef>,
    #[serde(default)]
    pub boot: BootDesc,
    /// Machine-profile selector (for example `"k230"`). The profile data is
    /// interpreted by the generic boot runtime.
    #[serde(default)]
    pub profile: Option<String>,
    /// Declarative profile file, resolved against the machine file. Embedded
    /// into the flat manifest so `--flatten` stays self-contained.
    #[serde(default)]
    pub profile_file: Option<PathBuf>,
    /// Optional scenario metadata; parsed by `rhetsim-control`'s
    /// `ScenarioProvider` and ignored by the layered loader.
    #[serde(default, skip_serializing)]
    pub scenario: Option<toml::Value>,
    /// Predeclared hotplug slots owned by the machine.
    #[serde(default)]
    pub slots: Vec<SlotSpec>,
}

/// One declarative layer value: either a logical/file reference or an inline
/// layer definition.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum LayerRef {
    Ref(String),
    Inline(Box<LayerDef>),
}

/// One declarative layer: chip (SoC), board, or inline device.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerDef {
    pub name: String,
    /// SoC contained by this board layer (reference or inline table).
    #[serde(default)]
    pub soc: Option<LayerRef>,
    /// Device projects or inline device layers composed with this board.
    #[serde(default)]
    pub devices: Vec<LayerRef>,
    /// Declared SoC ISA baseline (descriptive metadata).
    #[serde(default)]
    pub isa: Option<String>,
    /// Optional compatibility metadata for the default CPU profile.
    /// It must agree with the SoC-layer value when both declare it; it is
    /// not injected into CPU unit configs and is not interpreted as a CPU
    /// profile by the platform.
    #[serde(default)]
    pub cpu_profile: Option<String>,
    /// Board device-tree source (relative to the layer file). Optional.
    #[serde(default)]
    pub dts: Option<String>,
    #[serde(default)]
    pub templates: Vec<UnitDesc>,
    #[serde(default)]
    pub slots: Vec<SlotSpec>,
    #[serde(default)]
    pub units: Vec<UnitDesc>,
    #[serde(default)]
    pub buses: Vec<BusDesc>,
}

/// Layers loaded from disk plus the flat manifest they resolve to.
pub struct ResolvedLayers {
    pub manifest: Manifest,
    pub soc: LayerDef,
    pub board: LayerDef,
    pub machine: MachineDef,
    /// Merged ISA declaration from the SoC and board layers.
    pub isa: Option<String>,
    /// Merged compatibility metadata from the SoC and board layers. It is
    /// not materialized into CPU unit configs; CPU units resolve their
    /// profile from their own explicit `cpu_type`/`isa`.
    pub cpu_profile: Option<String>,
    /// Directory of the machine file; `boot.dtb` is resolved against it.
    pub base_dir: PathBuf,
    /// Directory of the board layer file; `dts` is resolved against it.
    pub board_dir: PathBuf,
    /// Source texts of the machine and layer files used for diagnostics.
    pub(crate) sources: SourceIndex,
}

/// True when a parsed TOML document is a machine composition rather than a
/// flat manifest.
pub fn is_layered_toml(value: &toml::Value) -> bool {
    value.get("soc").is_some()
        || value.get("board").is_some()
        || value.get("devices").is_some()
        || value.get("arch").is_some()
        || value.get("extends").is_some()
}

/// Load a layered machine composition from embedded TOML sources.
///
/// Used by quick-mode machine providers so presets are the same declarative
/// machine configs as the reference files. `profile_toml` is required when the
/// machine selects a profile through `profile_file`.
pub fn load_layered_from_strs(
    machine_toml: &str,
    board_toml: &str,
    soc_toml: &str,
    profile_toml: Option<&str>,
) -> RhetResult<Manifest> {
    let mut sources = SourceIndex::new();
    sources.push("machine layer", machine_toml);
    // Record sources in composition order (SoC before board) so diagnostics
    // for duplicate declarations point at the later declaring layer.
    sources.push("SoC layer", soc_toml);
    sources.push("board layer", board_toml);
    if let Some(profile) = profile_toml {
        sources.push("profile file", profile);
    }
    let result = (|| {
        let machine = parse_machine(machine_toml, "machine layer")?;
        let board = parse_layer(board_toml, "board layer")?;
        let soc = parse_layer(soc_toml, "SoC layer")?;
        let mut device_layers = Vec::new();
        let (mut manifest, isa, cpu_profile) =
            compose_manifest(&machine, &soc, &board, &mut device_layers)?;
        let _ = (isa, cpu_profile);
        manifest.profile = resolve_profile_text(&machine, profile_toml)?;
        Ok(manifest)
    })();
    result.map_err(|error| sources.annotate_error(error))
}

/// Load a layered machine composition from an in-memory TOML document.
///
/// Inline board/SoC/device tables and embedded logical references work
/// without a filesystem base; relative path references resolve against the
/// current directory.
pub fn load_layered_from_str(text: &str) -> RhetResult<ResolvedLayers> {
    let mut sources = SourceIndex::new();
    sources.push("<machine>", text);
    let result = (|| {
        let machine = parse_machine(text, "<machine>")?;
        let base_dir = Path::new(".");
        let machine = match machine.extends.clone() {
            Some(extends) => {
                let base_path = resolve_path(base_dir, &extends);
                let base = load_machine_file(&base_path, &mut Vec::new(), &mut sources)?;
                merge_machine(base, machine)
            }
            None => machine,
        };
        resolve_machine(&machine, base_dir, &mut sources)
    })();
    result.map_err(|error| sources.annotate_error(error))
}

pub fn load_layered(path: &Path) -> RhetResult<ResolvedLayers> {
    let mut sources = SourceIndex::new();
    let result = (|| {
        let machine = load_machine_file(path, &mut Vec::new(), &mut sources)?;
        let base_dir = parent_dir(path);
        resolve_machine(&machine, &base_dir, &mut sources)
    })();
    result.map_err(|error| sources.annotate_error(error))
}

fn load_machine_file(
    path: &Path,
    stack: &mut Vec<PathBuf>,
    sources: &mut SourceIndex,
) -> RhetResult<MachineDef> {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if stack.contains(&canonical) {
        return Err(RhetError::InvalidConfig(format!(
            "machine extends cycle at {}",
            path.display()
        )));
    }
    if stack.len() >= 16 {
        return Err(RhetError::InvalidConfig(format!(
            "machine extends nesting is too deep at {}",
            path.display()
        )));
    }
    let text = std::fs::read_to_string(path)?;
    sources.push(path.display().to_string(), &text);
    let machine = parse_machine(&text, &path.display().to_string())?;
    let Some(extends) = machine.extends.clone() else {
        return Ok(machine);
    };
    let base_path = resolve_path(&parent_dir(path), &extends);
    stack.push(canonical);
    let base = load_machine_file(&base_path, stack, sources)?;
    stack.pop();
    Ok(merge_machine(base, machine))
}

fn merge_machine(base: MachineDef, overlay: MachineDef) -> MachineDef {
    let mut devices = base.devices;
    devices.extend(overlay.devices);
    let mut slots = base.slots;
    slots.extend(overlay.slots);
    let mut base_boot = base.boot;
    let mut overlay_boot = overlay.boot;
    let mut extra_assets = std::mem::take(&mut base_boot.extra_assets);
    extra_assets.extend(std::mem::take(&mut overlay_boot.extra_assets));
    let boot = BootDesc {
        route: overlay_boot.route.or(base_boot.route),
        firmware: overlay_boot.firmware.or(base_boot.firmware),
        firmware_addr: overlay_boot.firmware_addr.or(base_boot.firmware_addr),
        kernel: overlay_boot.kernel.or(base_boot.kernel),
        kernel_addr: overlay_boot.kernel_addr.or(base_boot.kernel_addr),
        initrd: overlay_boot.initrd.or(base_boot.initrd),
        initrd_addr: overlay_boot.initrd_addr.or(base_boot.initrd_addr),
        dtb: overlay_boot.dtb.or(base_boot.dtb),
        dtb_addr: overlay_boot.dtb_addr.or(base_boot.dtb_addr),
        append: overlay_boot.append.or(base_boot.append),
        mode: overlay_boot.mode.or(base_boot.mode),
        load_addr: overlay_boot.load_addr.or(base_boot.load_addr),
        entry: overlay_boot.entry.or(base_boot.entry),
        stack: overlay_boot.stack.or(base_boot.stack),
        memory: overlay_boot.memory.or(base_boot.memory),
        acpi: overlay_boot.acpi.or(base_boot.acpi),
        console: overlay_boot.console.or(base_boot.console),
        max_exits: overlay_boot.max_exits.or(base_boot.max_exits),
        sequence: if overlay_boot.sequence.is_empty() {
            base_boot.sequence
        } else {
            overlay_boot.sequence
        },
        extra_assets,
    };
    MachineDef {
        name: overlay.name,
        extends: None,
        arch: overlay.arch.or(base.arch),
        soc: overlay.soc.or(base.soc),
        board: overlay.board.or(base.board),
        devices,
        boot,
        profile: overlay.profile.or(base.profile),
        profile_file: overlay.profile_file.or(base.profile_file),
        scenario: overlay.scenario.or(base.scenario),
        slots,
    }
}

fn parse_machine(text: &str, context: &str) -> RhetResult<MachineDef> {
    toml::from_str(text)
        .map_err(|e| RhetError::InvalidConfig(format_parse_error(context, &e.to_string())))
}

fn parse_layer(text: &str, context: &str) -> RhetResult<LayerDef> {
    toml::from_str(text)
        .map_err(|e| RhetError::InvalidConfig(format_parse_error(context, &e.to_string())))
}

fn resolve_machine(
    machine: &MachineDef,
    base_dir: &Path,
    sources: &mut SourceIndex,
) -> RhetResult<ResolvedLayers> {
    let arch = match machine.arch.as_deref() {
        Some(value) => Some(normalize_arch(value).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "machine '{}': unsupported architecture '{value}' (supported: {})",
                machine.name,
                supported_arches().join(", ")
            ))
        })?),
        None => None,
    };

    let (mut board, soc, board_dir) = resolve_machine_board(machine, arch, base_dir, sources)?;
    let mut device_layers = Vec::new();
    resolve_devices(&machine.devices, base_dir, &mut device_layers, sources)?;
    resolve_devices(&board.devices, base_dir, &mut device_layers, sources)?;
    resolve_devices(&soc.devices, base_dir, &mut device_layers, sources)?;
    // Device refs are flattened at the machine/board boundary; keep the
    // effective layer lists free of nested declarations.
    board.devices.clear();

    let (mut manifest, isa, cpu_profile) =
        compose_manifest(machine, &soc, &board, &mut device_layers)?;
    manifest.profile = load_profile(machine, base_dir, sources)?;

    Ok(ResolvedLayers {
        manifest,
        soc,
        board,
        machine: machine.clone(),
        isa,
        cpu_profile,
        base_dir: base_dir.to_path_buf(),
        board_dir,
        sources: sources.clone(),
    })
}

fn resolve_machine_board(
    machine: &MachineDef,
    arch: Option<&'static str>,
    base_dir: &Path,
    sources: &mut SourceIndex,
) -> RhetResult<(LayerDef, LayerDef, PathBuf)> {
    let both_named = || {
        RhetError::InvalidConfig(format!(
            "machine '{}': the machine and its board both name a SoC; keep one",
            machine.name
        ))
    };
    match &machine.board {
        Some(LayerRef::Ref(name)) => {
            let candidate = resolve_path(base_dir, Path::new(name));
            if candidate.is_file() {
                let board_path = candidate.display().to_string();
                let board_text = std::fs::read_to_string(&candidate)?;
                let board = parse_layer(&board_text, &board_path)?;
                let board_dir = parent_dir(&candidate);
                let (board, soc) = match (&machine.soc, &board.soc) {
                    (Some(_), Some(_)) => return Err(both_named()),
                    (Some(soc_ref), None) => {
                        let soc = resolve_soc_ref(soc_ref, &board_dir, arch, sources)?;
                        (board, soc)
                    }
                    (None, Some(soc_ref)) => {
                        let soc = resolve_soc_ref(soc_ref, &board_dir, arch, sources)?;
                        (board, soc)
                    }
                    (None, None) => {
                        let Some(arch) = arch else {
                            return Err(RhetError::InvalidConfig(format!(
                                "machine '{}': neither the machine nor its board names a SoC",
                                machine.name
                            )));
                        };
                        let platform = default_platform_for_arch(arch)
                            .ok_or_else(|| unknown_arch_platform_error(arch))?;
                        let base_board = parse_layer(platform.board, "embedded board layer")?;
                        let base_soc = parse_layer(platform.soc, "embedded SoC layer")?;
                        let merged = overlay_board(base_board, board);
                        (merged, base_soc)
                    }
                };
                // Push the board after its SoC so the source index follows
                // composition order for layered duplicate diagnostics.
                sources.push(board_path, &board_text);
                Ok((board, soc, board_dir))
            } else if let Some(platform) = find_platform(name) {
                validate_platform_arch(machine, arch, platform)?;
                if machine.soc.is_some() {
                    return Err(both_named());
                }
                let mut board = parse_layer(platform.board, "embedded board layer")?;
                let soc = parse_layer(platform.soc, "embedded SoC layer")?;
                board.soc = None;
                Ok((board, soc, base_dir.to_path_buf()))
            } else {
                Err(RhetError::InvalidConfig(format!(
                    "machine '{}': unknown board '{}' (embedded platforms: {})",
                    machine.name,
                    name,
                    platform_names().join(", ")
                )))
            }
        }
        Some(LayerRef::Inline(board_ref)) => {
            let board_def = (**board_ref).clone();
            match (&machine.soc, &board_def.soc) {
                (Some(_), Some(_)) => Err(both_named()),
                (Some(soc_ref), None) => {
                    let soc = resolve_soc_ref(soc_ref, base_dir, arch, sources)?;
                    let mut board = board_def;
                    board.soc = None;
                    Ok((board, soc, base_dir.to_path_buf()))
                }
                (None, Some(soc_ref)) => {
                    let soc = resolve_soc_ref(soc_ref, base_dir, arch, sources)?;
                    let mut board = board_def;
                    board.soc = None;
                    Ok((board, soc, base_dir.to_path_buf()))
                }
                (None, None) => {
                    let Some(arch) = arch else {
                        return Err(RhetError::InvalidConfig(format!(
                            "machine '{}': neither the machine nor its board names a SoC",
                            machine.name
                        )));
                    };
                    let platform = default_platform_for_arch(arch)
                        .ok_or_else(|| unknown_arch_platform_error(arch))?;
                    let base_board = parse_layer(platform.board, "embedded board layer")?;
                    let base_soc = parse_layer(platform.soc, "embedded SoC layer")?;
                    let merged = overlay_board(base_board, board_def);
                    Ok((merged, base_soc, base_dir.to_path_buf()))
                }
            }
        }
        None => {
            let Some(arch) = arch else {
                return Err(RhetError::InvalidConfig(format!(
                    "machine '{}': board or arch is required",
                    machine.name
                )));
            };
            let platform =
                default_platform_for_arch(arch).ok_or_else(|| unknown_arch_platform_error(arch))?;
            let mut board = parse_layer(platform.board, "embedded board layer")?;
            let soc = match &machine.soc {
                Some(soc_ref) => resolve_soc_ref(soc_ref, base_dir, Some(arch), sources)?,
                None => parse_layer(platform.soc, "embedded SoC layer")?,
            };
            board.soc = None;
            Ok((board, soc, base_dir.to_path_buf()))
        }
    }
}

fn unknown_arch_platform_error(arch: &str) -> RhetError {
    RhetError::InvalidConfig(format!(
        "no embedded platform for architecture '{arch}' (supported: {})",
        supported_arches().join(", ")
    ))
}

fn validate_platform_arch(
    machine: &MachineDef,
    arch: Option<&'static str>,
    platform: &EmbeddedPlatform,
) -> RhetResult<()> {
    if let Some(arch) = arch {
        if platform.arch != arch {
            return Err(RhetError::InvalidConfig(format!(
                "machine '{}': architecture '{}' does not match platform '{}' ({})",
                machine.name, arch, platform.name, platform.arch
            )));
        }
    }
    Ok(())
}

fn resolve_soc_ref(
    soc_ref: &LayerRef,
    base_dir: &Path,
    arch: Option<&'static str>,
    sources: &mut SourceIndex,
) -> RhetResult<LayerDef> {
    match soc_ref {
        LayerRef::Inline(layer) => Ok((**layer).clone()),
        LayerRef::Ref(name) => {
            let candidate = resolve_path(base_dir, Path::new(name));
            if candidate.is_file() {
                let mut soc = load_layer(&candidate, sources)?;
                soc.soc = None;
                return Ok(soc);
            }
            if let Some(platform) = find_platform_soc(name) {
                if let Some(arch) = arch {
                    if platform.arch != arch {
                        return Err(RhetError::InvalidConfig(format!(
                            "SoC '{}' belongs to architecture '{}', not '{}'",
                            name, platform.arch, arch
                        )));
                    }
                }
                let mut soc = parse_layer(platform.soc, "embedded SoC layer")?;
                soc.soc = None;
                return Ok(soc);
            }
            Err(RhetError::InvalidConfig(format!(
                "unknown SoC '{}' (embedded platform/SoC names: {})",
                name,
                platform_names().join(", ")
            )))
        }
    }
}

fn resolve_devices(
    refs: &[LayerRef],
    base_dir: &Path,
    out: &mut Vec<LayerDef>,
    sources: &mut SourceIndex,
) -> RhetResult<()> {
    for device_ref in refs {
        match device_ref {
            LayerRef::Ref(name) => {
                let candidate = resolve_path(base_dir, Path::new(name));
                if candidate.is_file() {
                    let mut board = load_layer(&candidate, sources)?;
                    let board_dir = parent_dir(&candidate);
                    let soc = match &board.soc {
                        Some(soc_ref) => Some(resolve_soc_ref(soc_ref, &board_dir, None, sources)?),
                        None => None,
                    };
                    board.soc = None;
                    out.push(board);
                    if let Some(soc) = soc {
                        out.push(soc);
                    }
                } else if let Some(device) = find_device(name) {
                    let mut board = parse_layer(device.board, "embedded device board")?;
                    let mut soc = parse_layer(device.soc, "embedded device SoC")?;
                    board.soc = None;
                    board.devices.clear();
                    soc.devices.clear();
                    out.push(board);
                    out.push(soc);
                } else {
                    Err(RhetError::InvalidConfig(format!(
                        "unknown device '{}' (embedded devices: {})",
                        name,
                        device_names().join(", ")
                    )))?
                }
            }
            LayerRef::Inline(layer) => {
                let mut board = (**layer).clone();
                let soc = match &board.soc {
                    Some(soc_ref) => Some(resolve_soc_ref(soc_ref, base_dir, None, sources)?),
                    None => None,
                };
                board.soc = None;
                board.devices.clear();
                out.push(board);
                if let Some(soc) = soc {
                    out.push(soc);
                }
            }
        }
    }
    Ok(())
}

fn resolve_path(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn load_layer(path: &Path, sources: &mut SourceIndex) -> RhetResult<LayerDef> {
    let text = std::fs::read_to_string(path)?;
    sources.push(path.display().to_string(), &text);
    parse_layer(&text, &path.display().to_string())
}

fn parent_dir(path: &Path) -> PathBuf {
    path.parent().unwrap_or(Path::new(".")).to_path_buf()
}

fn compose_manifest(
    machine: &MachineDef,
    soc: &LayerDef,
    board: &LayerDef,
    device_layers: &mut [LayerDef],
) -> RhetResult<(Manifest, Option<String>, Option<String>)> {
    // Metadata declarations from the SoC and board layers must agree; a
    // partial inline board was already overlaid onto its embedded base.
    let isa = merged_declaration("isa", &soc.isa, &board.isa)?;
    let cpu_profile = merged_declaration("cpu_profile", &soc.cpu_profile, &board.cpu_profile)?;

    let mut units = Vec::new();
    merge_units_by_id(&mut units, &soc.units);
    merge_units_by_id(&mut units, &board.units);

    let mut templates = Vec::new();
    merge_templates_by_id(&mut templates, &soc.templates);
    merge_templates_by_id(&mut templates, &board.templates);

    let mut buses = soc.buses.clone();
    for bus in &board.buses {
        merge_bus(&mut buses, bus)?;
    }

    let mut slots: Vec<SlotSpec> = machine.slots.clone();
    slots.extend(soc.slots.iter().cloned());
    slots.extend(board.slots.iter().cloned());

    for layer in device_layers.iter() {
        merge_units_by_id(&mut units, &layer.units);
        merge_templates_by_id(&mut templates, &layer.templates);
        for bus in &layer.buses {
            merge_bus(&mut buses, bus)?;
        }
        slots.extend(layer.slots.iter().cloned());
    }

    let manifest = Manifest {
        name: machine.name.clone(),
        templates,
        domain_templates: Vec::new(),
        slots,
        units,
        buses,
        boot: machine.boot.clone(),
        profile: None,
        scenario: None,
    };
    Ok((manifest, isa, cpu_profile))
}

fn overlay_board(base: LayerDef, overlay: LayerDef) -> LayerDef {
    let mut units = base.units;
    merge_units_by_id(&mut units, &overlay.units);
    let mut templates = base.templates;
    merge_templates_by_id(&mut templates, &overlay.templates);
    let mut buses = base.buses;
    for bus in &overlay.buses {
        if let Some(existing) = buses.iter_mut().find(|existing| existing.id() == bus.id()) {
            *existing = bus.clone();
        } else {
            buses.push(bus.clone());
        }
    }
    let mut slots = base.slots;
    slots.extend(overlay.slots);
    let mut devices = base.devices;
    devices.extend(overlay.devices);
    LayerDef {
        name: overlay.name,
        soc: None,
        devices,
        isa: overlay.isa.or(base.isa),
        cpu_profile: overlay.cpu_profile.or(base.cpu_profile),
        dts: overlay.dts.or(base.dts),
        templates,
        slots,
        units,
        buses,
    }
}

/// Resolve the machine's profile selector and optional profile file.
fn load_profile(
    machine: &MachineDef,
    base_dir: &Path,
    sources: &mut SourceIndex,
) -> RhetResult<Option<ProfileDesc>> {
    let Some(name) = &machine.profile else {
        if machine.profile_file.is_some() {
            return Err(RhetError::InvalidConfig(format!(
                "machine '{}': profile_file requires a profile name",
                machine.name
            )));
        }
        return Ok(None);
    };
    let Some(path) = &machine.profile_file else {
        return Ok(Some(ProfileDesc {
            name: name.clone(),
            ..ProfileDesc::default()
        }));
    };
    let path = resolve_path(base_dir, path);
    let text = std::fs::read_to_string(&path)?;
    sources.push(path.display().to_string(), &text);
    let profile: ProfileDesc = toml::from_str(&text).map_err(|e| {
        RhetError::InvalidConfig(format_parse_error(
            &path.display().to_string(),
            &e.to_string(),
        ))
    })?;
    if &profile.name != name {
        return Err(RhetError::InvalidConfig(format!(
            "{}: profile file names '{}' but machine '{}' selects '{name}'",
            path.display(),
            profile.name,
            machine.name
        )));
    }
    Ok(Some(profile))
}

fn resolve_profile_text(
    machine: &MachineDef,
    profile_toml: Option<&str>,
) -> RhetResult<Option<ProfileDesc>> {
    match (&machine.profile, profile_toml) {
        (Some(name), Some(text)) => {
            let profile: ProfileDesc = toml::from_str(text).map_err(|e| {
                RhetError::InvalidConfig(format_parse_error("profile file", &e.to_string()))
            })?;
            if &profile.name != name {
                return Err(RhetError::InvalidConfig(format!(
                    "profile file names '{}' but machine '{}' selects '{name}'",
                    profile.name, machine.name
                )));
            }
            Ok(Some(profile))
        }
        (Some(name), None) => Ok(Some(ProfileDesc {
            name: name.clone(),
            ..ProfileDesc::default()
        })),
        (None, Some(_)) => Err(RhetError::InvalidConfig(format!(
            "machine '{}': profile contents require a profile selector",
            machine.name
        ))),
        (None, None) => Ok(None),
    }
}

fn merged_declaration(
    field: &str,
    soc: &Option<String>,
    board: &Option<String>,
) -> RhetResult<Option<String>> {
    match (soc, board) {
        (Some(a), Some(b)) if a != b => Err(RhetError::InvalidConfig(format!(
            "SoC and board layers disagree on '{field}': '{a}' vs '{b}'"
        ))),
        (Some(a), _) => Ok(Some(a.clone())),
        (_, Some(b)) => Ok(Some(b.clone())),
        _ => Ok(None),
    }
}

fn merge_units_by_id(units: &mut Vec<UnitDesc>, incoming: &[UnitDesc]) {
    for unit in incoming {
        if let Some(index) = units.iter().position(|existing| existing.id == unit.id) {
            units.remove(index);
        }
        units.push(unit.clone());
    }
}

fn merge_templates_by_id(templates: &mut Vec<UnitDesc>, incoming: &[UnitDesc]) {
    for template in incoming {
        if let Some(index) = templates
            .iter()
            .position(|existing| existing.id == template.id)
        {
            templates.remove(index);
        }
        templates.push(template.clone());
    }
}

fn merge_bus(buses: &mut Vec<BusDesc>, incoming: &BusDesc) -> RhetResult<()> {
    let Some(index) = buses.iter().position(|bus| bus.id() == incoming.id()) else {
        buses.push(incoming.clone());
        return Ok(());
    };

    match (&mut buses[index], incoming) {
        (
            BusDesc::Mem {
                initiators,
                overlap,
                targets,
                ..
            },
            BusDesc::Mem {
                initiators: new_initiators,
                overlap: new_overlap,
                targets: new_targets,
                ..
            },
        ) => {
            union(initiators, new_initiators);
            *overlap = *overlap || *new_overlap;
            targets.extend(new_targets.iter().cloned());
        }
        (
            BusDesc::Irq { connections, .. },
            BusDesc::Irq {
                connections: new_connections,
                ..
            },
        ) => connections.extend(new_connections.iter().cloned()),
        (
            BusDesc::Reset { connections, .. },
            BusDesc::Reset {
                connections: new_connections,
                ..
            },
        ) => connections.extend(new_connections.iter().cloned()),
        (
            BusDesc::Power { connections, .. },
            BusDesc::Power {
                connections: new_connections,
                ..
            },
        ) => connections.extend(new_connections.iter().cloned()),
        (
            BusDesc::Data {
                producers,
                consumers,
                ..
            },
            BusDesc::Data {
                producers: new_producers,
                consumers: new_consumers,
                ..
            },
        ) => {
            union(producers, new_producers);
            union(consumers, new_consumers);
        }
        (
            BusDesc::Sync {
                participants,
                time_quantum_ns,
                ..
            },
            BusDesc::Sync {
                participants: new_participants,
                time_quantum_ns: new_quantum,
                ..
            },
        ) => {
            union(participants, new_participants);
            *time_quantum_ns = (*time_quantum_ns).max(*new_quantum);
        }
        (
            BusDesc::Interconnect {
                addr_mode, nodes, ..
            },
            BusDesc::Interconnect {
                addr_mode: new_mode,
                nodes: new_nodes,
                ..
            },
        ) => {
            if addr_mode != new_mode {
                return Err(RhetError::InvalidConfig(format!(
                    "bus '{}' has conflicting interconnect address modes: '{addr_mode}' vs '{new_mode}'",
                    incoming.id()
                )));
            }
            union(nodes, new_nodes);
        }
        (existing, _) => {
            return Err(RhetError::InvalidConfig(format!(
                "bus '{}' is declared as both '{}' and '{}'",
                incoming.id(),
                existing.kind_name(),
                incoming.kind_name()
            )))
        }
    }
    Ok(())
}

fn union(values: &mut Vec<String>, new_values: &[String]) {
    for value in new_values {
        if !values.contains(value) {
            values.push(value.clone());
        }
    }
}
