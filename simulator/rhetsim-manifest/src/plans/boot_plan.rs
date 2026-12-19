//! Pure boot asset planning for expanded v2 manifests (F1.9.1b).
//!
//! Planning resolves manifest-relative paths and DRAM-relative addresses but
//! never reads an asset or builds a unit, so every policy error is reported
//! before the boot path touches the filesystem.

use crate::expanded::{DomainPlan, ExpandedManifest};
use crate::manifest::{AssetKind, BootDesc, BusDesc};
use crate::view::DomainView;
use rhetsim_core::error::OmniResult;
use rhetsim_kit::behavior::{
    auxiliary_of, class_has_role, memory_base_from_config, memory_behavior_of,
    memory_size_from_config,
};
use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::{ComponentRole, ExecutionBinding};
use std::path::{Path, PathBuf};

/// Default DRAM base when a domain does not configure one.
pub const DEFAULT_DRAM_BASE: u64 = 0x8000_0000;
/// Default DRAM size when a domain does not configure one.
pub const DEFAULT_DRAM_SIZE: u64 = 64 * 1024 * 1024;
/// Default firmware load offset from the DRAM base.
pub const DEFAULT_FIRMWARE_OFFSET: u64 = 0;
/// Default kernel load offset from the DRAM base.
pub const DEFAULT_KERNEL_OFFSET: u64 = 0x0020_0000;
/// Default DTB load offset from the DRAM base.
pub const DEFAULT_DTB_OFFSET: u64 = 0x0200_0000;
/// Default initrd load offset from the DRAM base.
pub const DEFAULT_INITRD_OFFSET: u64 = 0x0300_0000;

/// Role of a domain in the boot asset plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootDomainRole {
    /// The root domain driven by the Linux boot path.
    Root,
    /// A non-root domain with its own execution scope and boot assets.
    ActiveChild,
    /// A non-root domain realized but not executed.
    PassiveChild,
}

impl BootDomainRole {
    /// Stable CLI name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::ActiveChild => "active",
            Self::PassiveChild => "passive",
        }
    }
}

/// Where a domain's effective boot description came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootDescSource {
    /// The top-level `[boot]` table.
    TopLevel,
    /// The domain's own `[domains.boot]` table.
    Domain,
}

impl BootDescSource {
    /// Stable CLI name.
    pub fn name(self) -> &'static str {
        match self {
            Self::TopLevel => "top-level",
            Self::Domain => "domain",
        }
    }
}

/// One boot asset resolved for planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainBootAsset {
    /// Asset kind.
    pub kind: AssetKind,
    /// Path as written in the manifest.
    pub declared_path: Option<String>,
    /// Manifest-directory-relative path resolved for the boot path.
    pub resolved_path: Option<PathBuf>,
    /// Explicit or DRAM-relative load address.
    pub addr: Option<u64>,
}

/// Boot plan for one domain.
#[derive(Debug, Clone)]
pub struct DomainBootPlan {
    /// Domain path.
    pub path: DomainPath,
    /// Parent domain path; `None` for the root.
    pub parent: Option<DomainPath>,
    /// Boot role.
    pub role: BootDomainRole,
    /// Declared execution binding.
    pub execution: ExecutionBinding,
    /// Source of the effective boot description.
    pub boot_source: Option<BootDescSource>,
    /// Declared assets in firmware/kernel/initrd/dtb order.
    pub assets: Vec<DomainBootAsset>,
    /// Whether the child DTB is generated from the domain view.
    pub dtb_generated: bool,
    /// Whether this milestone can boot/execute the domain.
    pub runnable: bool,
    /// Why the domain is not runnable.
    pub reason: Option<String>,
}

impl DomainBootPlan {
    /// Find one asset by kind name.
    pub fn asset(&self, kind: &str) -> Option<&DomainBootAsset> {
        self.assets.iter().find(|asset| asset.kind.name() == kind)
    }
}

/// Platform-wide boot asset plan.
#[derive(Debug, Clone, Default)]
pub struct BootAssetPlan {
    /// Per-domain plans in canonical domain order.
    pub domains: Vec<DomainBootPlan>,
    /// Non-fatal planning warnings.
    pub warnings: Vec<String>,
}

impl BootAssetPlan {
    /// Look up a domain plan.
    pub fn domain(&self, path: &DomainPath) -> Option<&DomainBootPlan> {
        self.domains.iter().find(|domain| &domain.path == path)
    }
}

/// Plan boot assets and active-child policy without performing I/O.
pub fn plan_boot_assets(
    expanded: &ExpandedManifest,
    manifest_dir: &Path,
    catalog: &ComponentCatalog,
) -> OmniResult<BootAssetPlan> {
    expanded.check_boot_selection()?;
    let plans = expanded.domain_plan()?;
    let root_boot = expanded.root_boot();
    let mut warnings = Vec::new();
    let mut domains = Vec::new();
    let mut root_runnable = false;

    for plan in &plans {
        let view = DomainView::at(expanded, &plan.path)?;
        let (dram_base, dram_size) = domain_dram(&view, catalog);
        let (boot, source) = effective_boot(plan, root_boot);
        let assets = boot
            .map(|boot| plan_assets(boot, dram_base, manifest_dir))
            .unwrap_or_default();
        let role = if plan.path.is_root() {
            BootDomainRole::Root
        } else if plan.execution == ExecutionBinding::Passive {
            BootDomainRole::PassiveChild
        } else {
            BootDomainRole::ActiveChild
        };
        let (runnable, reason) = match role {
            BootDomainRole::Root => {
                let required = root_required_assets(&view, catalog);
                let missing: Vec<&AssetKind> = required
                    .iter()
                    .filter(|kind| !boot_declares_asset(boot, kind))
                    .collect();
                let runnable = missing.is_empty();
                let reason = (!runnable).then(|| {
                    if missing.len() == 1 {
                        let name = missing[0].name();
                        format!(
                            "no {name} asset; pass --{name} or declare [domains.boot] {name}"
                        )
                    } else {
                        let names = missing
                            .iter()
                            .map(|kind| kind.name())
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!(
                            "missing required boot assets: {names}; declare them under [domains.boot]"
                        )
                    }
                });
                (runnable, reason)
            }
            BootDomainRole::PassiveChild => {
                if boot.is_some_and(|boot| !boot.is_empty()) {
                    warnings.push(format!(
                        "child '{}' is Passive but declares boot assets; they are ignored on the boot path",
                        plan.path.as_str()
                    ));
                }
                (
                    false,
                    Some("passive child domains are not executed".to_string()),
                )
            }
            BootDomainRole::ActiveChild => {
                let reason =
                    active_child_reason(plan, &plans, &view, boot, dram_base, dram_size, catalog);
                (reason.is_none(), reason)
            }
        };
        if role == BootDomainRole::Root {
            root_runnable = runnable;
        }
        domains.push(DomainBootPlan {
            path: plan.path.clone(),
            parent: plan.parent.clone(),
            role,
            execution: plan.execution,
            boot_source: source,
            assets,
            dtb_generated: match role {
                BootDomainRole::ActiveChild => {
                    boot.is_some_and(|boot| boot.kernel.is_some() && boot.dtb.is_none())
                }
                BootDomainRole::Root => root_generates_dtb(&view, boot, catalog),
                BootDomainRole::PassiveChild => false,
            },
            runnable,
            reason,
        });
    }

    let shared_bootable = domains.iter().any(|domain| {
        domain.runnable
            && domain.role == BootDomainRole::ActiveChild
            && domain
                .parent
                .as_ref()
                .is_some_and(|parent| parent.is_root())
            && expanded
                .domains
                .iter()
                .find(|desc| domain.path.as_str() == desc.id)
                .is_some_and(|desc| desc.shared_devices.is_some())
    });
    if !root_runnable && !shared_bootable {
        for domain in &domains {
            if !domain.path.is_root() && !domain.assets.is_empty() {
                warnings.push(format!(
                    "child '{}' declares boot assets but the root domain is not bootable; the boot path will not run",
                    domain.path.as_str()
                ));
            }
        }
    }

    Ok(BootAssetPlan { domains, warnings })
}

/// Asset kinds required by the domain's boot-core classes.
///
/// Catalog behavior metadata is authoritative. Catalog-less/virtual test
/// classes without boot metadata keep the historical firmware requirement.
fn root_required_assets(view: &DomainView<'_>, catalog: &ComponentCatalog) -> Vec<AssetKind> {
    let mut required: Vec<AssetKind> = Vec::new();
    let mut saw_behavior = false;
    for unit in view.units() {
        if !is_boot_core(catalog, &unit.kind) {
            continue;
        }
        let Some(boot) = catalog
            .get(&unit.kind)
            .and_then(|class| class.behavior.boot.as_ref())
        else {
            continue;
        };
        saw_behavior = true;
        for requirement in &boot.requirements.assets {
            if requirement.required && !required.contains(&requirement.kind) {
                required.push(requirement.kind.clone());
            }
        }
    }
    if !saw_behavior {
        required.push(AssetKind::new(AssetKind::FIRMWARE));
    }
    required
}

fn boot_declares_asset(boot: Option<&BootDesc>, kind: &AssetKind) -> bool {
    boot.is_some_and(|boot| {
        boot.assets()
            .iter()
            .any(|asset| &asset.kind == kind && asset.path.is_some_and(|path| !path.is_empty()))
    })
}

/// Whether the root domain generates its DTB from component describers.
fn root_generates_dtb(
    view: &DomainView<'_>,
    boot: Option<&BootDesc>,
    catalog: &ComponentCatalog,
) -> bool {
    if !boot.is_some_and(|boot| boot.kernel.is_some() && boot.dtb.is_none()) {
        return false;
    }
    view.units().iter().any(|unit| {
        is_boot_core(catalog, &unit.kind)
            && catalog
                .get(&unit.kind)
                .and_then(|class| class.behavior.boot.as_ref())
                .and_then(|boot| boot.description.as_ref())
                .is_some_and(|description| {
                    description.format == rhetsim_kit::system_desc::SystemDescFormat::Dtb
                })
    })
}

fn effective_boot<'a>(
    plan: &'a DomainPlan<'a>,
    root_boot: Option<&'a BootDesc>,
) -> (Option<&'a BootDesc>, Option<BootDescSource>) {
    if plan.path.is_root() {
        match root_boot {
            Some(boot) => (
                Some(boot),
                Some(if plan.domain.boot.is_some() {
                    BootDescSource::Domain
                } else {
                    BootDescSource::TopLevel
                }),
            ),
            None => (None, None),
        }
    } else {
        (
            plan.domain.boot.as_ref(),
            plan.domain.boot.as_ref().map(|_| BootDescSource::Domain),
        )
    }
}

fn plan_assets(boot: &BootDesc, dram_base: u64, manifest_dir: &Path) -> Vec<DomainBootAsset> {
    boot.assets()
        .into_iter()
        .filter(|asset| asset.path.is_some() || asset.addr.is_some())
        .map(|asset| {
            let resolved_path = asset.path.map(|path| resolve_path(manifest_dir, path));
            let addr = Some(
                asset
                    .addr
                    .unwrap_or_else(|| dram_base.saturating_add(default_offset(&asset.kind))),
            );
            DomainBootAsset {
                kind: asset.kind,
                declared_path: asset.path.map(str::to_string),
                resolved_path,
                addr,
            }
        })
        .collect()
}

fn resolve_path(manifest_dir: &Path, path: &str) -> PathBuf {
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        manifest_dir.join(candidate)
    }
}

/// Default DRAM-relative load offset of one asset kind; extra kinds default
/// to offset zero.
fn default_offset(kind: &AssetKind) -> u64 {
    if kind.name() == AssetKind::FIRMWARE {
        DEFAULT_FIRMWARE_OFFSET
    } else if kind.name() == AssetKind::KERNEL {
        DEFAULT_KERNEL_OFFSET
    } else if kind.name() == AssetKind::INITRD {
        DEFAULT_INITRD_OFFSET
    } else if kind.name() == AssetKind::DTB {
        DEFAULT_DTB_OFFSET
    } else {
        0
    }
}

/// Boot role declared by the class: catalog metadata first, reference
/// defaults second (catalog-less planning paths).
/// External interrupt controller (PLIC-style): an IrqProvider that does not
/// also declare TimerSource (CLINT-style providers do both).
fn is_plic(catalog: &ComponentCatalog, kind: &str) -> bool {
    class_has_role(Some(catalog), kind, ComponentRole::IrqProvider)
        && !class_has_role(Some(catalog), kind, ComponentRole::TimerSource)
}

fn boot_role(catalog: &ComponentCatalog, kind: &str, role: ComponentRole) -> bool {
    class_has_role(Some(catalog), kind, role)
}

/// Whether the class declares memory behavior.
fn declares_memory(catalog: &ComponentCatalog, kind: &str) -> bool {
    memory_behavior_of(Some(catalog), kind)
}

/// DRAM base and size for a domain.
///
/// A shared-device execution domain has no local DRAM unit; its address
/// space uses the DRAM declared by the shared-device provider domain.
pub fn domain_dram(view: &DomainView<'_>, catalog: &ComponentCatalog) -> (u64, u64) {
    let mut dram_view = view.clone();
    let mut seen = std::collections::HashSet::new();
    while seen.insert(dram_view.path().clone()) {
        let Some(provider) = dram_view.shared_device_provider() else {
            break;
        };
        dram_view = provider;
    }
    let Some(dram) = dram_view
        .units()
        .iter()
        .find(|unit| boot_role(catalog, &unit.kind, ComponentRole::MainMemory))
    else {
        return (DEFAULT_DRAM_BASE, DEFAULT_DRAM_SIZE);
    };
    let base = memory_base_from_config(&dram.config, DEFAULT_DRAM_BASE);
    let size = memory_size_from_config(&dram.config).unwrap_or(DEFAULT_DRAM_SIZE);
    (base, size)
}

/// Total CPUs in the shared-device group rooted at `provider` (provider CPUs
/// plus every domain whose shared-device provider resolves to it).
pub fn shared_device_group_cpus(
    expanded: &ExpandedManifest,
    provider: &DomainPath,
    catalog: &ComponentCatalog,
) -> usize {
    let Ok(plans) = expanded.domain_plan() else {
        return 0;
    };
    fn ultimate_provider(expanded: &ExpandedManifest, path: &DomainPath) -> Option<DomainPath> {
        let mut current = path.clone();
        let mut seen = std::collections::HashSet::new();
        let mut ultimate = None;
        while seen.insert(current.clone()) {
            let view = DomainView::at(expanded, &current).ok()?;
            let Some(parent) = view.shared_device_provider_path() else {
                break;
            };
            ultimate = Some(parent.clone());
            current = parent;
        }
        ultimate
    }
    plans
        .iter()
        .filter(|plan| {
            &plan.path == provider
                || ultimate_provider(expanded, &plan.path).as_ref() == Some(provider)
        })
        .map(|plan| {
            plan.domain
                .units
                .iter()
                .filter(|unit| boot_role(catalog, &unit.kind, ComponentRole::Executable))
                .count()
        })
        .sum()
}

fn active_child_reason(
    plan: &DomainPlan<'_>,
    plans: &[DomainPlan<'_>],
    view: &DomainView<'_>,
    boot: Option<&BootDesc>,
    dram_base: u64,
    dram_size: u64,
    catalog: &ComponentCatalog,
) -> Option<String> {
    if plan.domain.shared_devices.is_some() {
        return shared_active_child_reason(plan, plans, view, boot, dram_base, dram_size, catalog);
    }
    if plan.parent.as_ref() != Some(&DomainPath::root()) {
        return Some("active child boot requires a direct child of the root domain".to_string());
    }
    if plans
        .iter()
        .any(|other| other.parent.as_ref() == Some(&plan.path))
    {
        return Some("active child boot does not support nested child domains".to_string());
    }
    if !matches!(plan.execution, ExecutionBinding::Local(_)) {
        return Some(
            "active child boot requires a local execution scope; use execution = { local = \"deterministic\" }"
                .to_string(),
        );
    }
    let Some(boot) = boot else {
        return Some("active child has no [domains.boot] firmware".to_string());
    };
    if boot.firmware.as_deref().is_none_or(str::is_empty) {
        return Some("active child boot requires a firmware path".to_string());
    }
    for (kind, path) in [
        ("kernel", &boot.kernel),
        ("initrd", &boot.initrd),
        ("dtb", &boot.dtb),
    ] {
        if path.as_deref().is_some_and(str::is_empty) {
            return Some(format!("active child {kind} path is empty"));
        }
    }
    if boot.kernel.is_none() {
        if boot.kernel_addr.is_some() {
            return Some("active child kernel_addr requires a kernel".to_string());
        }
        if boot.initrd.is_some() || boot.initrd_addr.is_some() {
            return Some("active child initrd requires a kernel".to_string());
        }
        if boot.append.is_some() {
            return Some("active child append requires a kernel".to_string());
        }
    } else if boot.initrd_addr.is_some() && boot.initrd.is_none() {
        return Some("active child initrd_addr requires an initrd".to_string());
    }

    let units = view.units();
    let mut cpu = 0usize;
    let mut dram = 0usize;
    let mut clint = 0usize;
    let mut plic = 0usize;
    let mut uart = 0usize;
    for unit in units {
        if boot_role(catalog, &unit.kind, ComponentRole::Executable) {
            cpu += 1;
        } else if boot_role(catalog, &unit.kind, ComponentRole::MainMemory) {
            dram += 1;
        } else if boot_role(catalog, &unit.kind, ComponentRole::TimerSource) {
            clint += 1;
        } else if is_plic(catalog, &unit.kind) {
            plic += 1;
        } else if boot_role(catalog, &unit.kind, ComponentRole::Console) {
            uart += 1;
        // Composite child domains may add adapter-owned bridge/service or
        // extra memory units alongside the bootable machine core.
        } else if auxiliary_of(Some(catalog), &unit.kind) || declares_memory(catalog, &unit.kind) {
        } else {
            return Some(format!(
                "active child boot does not support unit kind '{}'",
                unit.kind
            ));
        }
        if unit.execution.is_some() {
            return Some(format!(
                "active child unit '{}' must not override execution",
                unit.id
            ));
        }
    }
    if cpu == 0 || (dram, clint, plic, uart) != (1, 1, 1, 1) {
        return Some(format!(
            "active child boot requires at least one CPU and exactly one DRAM/CLINT/PLIC/UART unit (found {cpu}/{dram}/{clint}/{plic}/{uart})"
        ));
    }
    let mut cpu_mem_base = None;
    for unit in view
        .units()
        .iter()
        .filter(|unit| boot_role(catalog, &unit.kind, ComponentRole::Executable))
    {
        let mem_base = unit
            .config
            .get("mem_base")
            .and_then(|value| value.as_u64())
            .unwrap_or(dram_base);
        match cpu_mem_base {
            None => cpu_mem_base = Some(mem_base),
            Some(existing) if existing != mem_base => {
                return Some(format!(
                    "active child CPU '{}' mem_base 0x{mem_base:x} differs from the first CPU mem_base 0x{existing:x}",
                    unit.id
                ));
            }
            Some(_) => {}
        }
    }
    let clint_unit = view
        .units()
        .iter()
        .find(|unit| boot_role(catalog, &unit.kind, ComponentRole::TimerSource))
        .expect("unit counts were checked above");
    let num_harts = clint_unit
        .config
        .get("num_harts")
        .and_then(|value| value.as_u64())
        .unwrap_or(1);
    if num_harts < cpu as u64 {
        return Some(format!(
            "active child CLINT num_harts {num_harts} is smaller than the {cpu} CPU units"
        ));
    }
    let plic_unit = view
        .units()
        .iter()
        .find(|unit| is_plic(catalog, &unit.kind))
        .expect("unit counts were checked above");
    let num_contexts = plic_unit
        .config
        .get("num_contexts")
        .and_then(|value| value.as_u64())
        .unwrap_or(2);
    if num_contexts < (cpu as u64) * 2 {
        return Some(format!(
            "active child PLIC num_contexts {num_contexts} is smaller than 2 x {cpu} harts"
        ));
    }
    let mem_buses = view
        .buses()
        .iter()
        .filter(|bus| matches!(bus, BusDesc::Mem { .. }))
        .count();
    if mem_buses != 1 {
        return Some(format!(
            "active child boot requires exactly one memory bus (found {mem_buses})"
        ));
    }
    if let Some(bus) = view
        .buses()
        .iter()
        .find(|bus| !matches!(bus, BusDesc::Mem { .. } | BusDesc::Irq { .. }))
    {
        return Some(format!(
            "active child boot supports only memory and IRQ buses; found '{}' ({})",
            bus.id(),
            bus.kind_name()
        ));
    }
    for role in [
        ComponentRole::MainMemory,
        ComponentRole::TimerSource,
        ComponentRole::IrqProvider,
        ComponentRole::Console,
    ] {
        let unit = view
            .units()
            .iter()
            .find(|unit| {
                if role == ComponentRole::IrqProvider {
                    is_plic(catalog, &unit.kind)
                } else {
                    boot_role(catalog, &unit.kind, role)
                }
            })
            .expect("unit counts were checked above");
        if view.target_base(&unit.id).is_none() {
            return Some(format!(
                "active child unit '{}' has no memory target in the child memory bus",
                unit.id
            ));
        }
    }

    if boot.kernel.is_some() {
        let uart = view
            .units()
            .iter()
            .find(|unit| boot_role(catalog, &unit.kind, ComponentRole::Console))
            .expect("unit counts were checked above");
        let uart_irq = view.irq_number(&uart.id).unwrap_or(10) as u64;
        let plic = view
            .units()
            .iter()
            .find(|unit| is_plic(catalog, &unit.kind))
            .expect("unit counts were checked above");
        let sources = plic
            .config
            .get("num_sources")
            .and_then(|value| value.as_u64())
            .unwrap_or(64);
        if uart_irq >= sources {
            return Some(format!(
                "active child UART IRQ {uart_irq} is outside PLIC sources 1..{sources}"
            ));
        }
    }

    let dram_end = dram_base.saturating_add(dram_size);
    if dram_size == 0 {
        return Some("active child DRAM size must be positive".to_string());
    }
    let mut assets = vec![("firmware", boot.firmware_addr.unwrap_or(dram_base))];
    if boot.kernel.is_some() {
        assets.push((
            "kernel",
            boot.kernel_addr
                .unwrap_or(dram_base.saturating_add(DEFAULT_KERNEL_OFFSET)),
        ));
        assets.push((
            "dtb",
            boot.dtb_addr
                .unwrap_or(dram_base.saturating_add(DEFAULT_DTB_OFFSET)),
        ));
    }
    if boot.initrd.is_some() {
        assets.push((
            "initrd",
            boot.initrd_addr
                .unwrap_or(dram_base.saturating_add(DEFAULT_INITRD_OFFSET)),
        ));
    }
    for (kind, addr) in assets {
        if addr < dram_base || addr >= dram_end {
            return Some(format!(
                "child {kind} address 0x{addr:x} is outside child DRAM 0x{dram_base:x}..0x{dram_end:x}"
            ));
        }
    }
    None
}

fn shared_active_child_reason(
    plan: &DomainPlan<'_>,
    plans: &[DomainPlan<'_>],
    view: &DomainView<'_>,
    boot: Option<&BootDesc>,
    dram_base: u64,
    dram_size: u64,
    catalog: &ComponentCatalog,
) -> Option<String> {
    let provider_path = match view.shared_device_provider_path() {
        Some(path) => path,
        None => return Some("shared-device provider domain does not exist".to_string()),
    };
    if !provider_path.is_root() {
        return Some("shared-device boot currently requires provider domain 'root'".to_string());
    }
    if plan.parent.as_ref() != Some(&provider_path) {
        return Some(
            "shared-device boot requires a direct child of the provider domain".to_string(),
        );
    }
    if plans
        .iter()
        .any(|other| other.parent.as_ref() == Some(&plan.path))
    {
        return Some("shared-device boot does not support nested child domains".to_string());
    }
    if !matches!(plan.execution, ExecutionBinding::Local(_)) {
        return Some(
            "shared-device boot requires a local execution scope; use execution = { local = \"deterministic\" }"
                .to_string(),
        );
    }
    let Some(boot) = boot else {
        return Some("shared-device domain has no [domains.boot] firmware".to_string());
    };
    if boot.firmware.as_deref().is_none_or(str::is_empty) {
        return Some("shared-device boot requires a firmware path".to_string());
    }
    for (kind, path) in [
        ("kernel", &boot.kernel),
        ("initrd", &boot.initrd),
        ("dtb", &boot.dtb),
    ] {
        if path.as_deref().is_some_and(str::is_empty) {
            return Some(format!("shared-device boot {kind} path is empty"));
        }
    }
    if boot.kernel.is_none() {
        if boot.kernel_addr.is_some() {
            return Some("shared-device boot kernel_addr requires a kernel".to_string());
        }
        if boot.initrd.is_some() || boot.initrd_addr.is_some() {
            return Some("shared-device boot initrd requires a kernel".to_string());
        }
        if boot.append.is_some() {
            return Some("shared-device boot append requires a kernel".to_string());
        }
    } else if boot.initrd_addr.is_some() && boot.initrd.is_none() {
        return Some("shared-device boot initrd_addr requires an initrd".to_string());
    }
    if boot.kernel.is_some() && boot.dtb.is_none() {
        return Some(
            "shared-device kernel boot requires an explicit [domains.boot] dtb".to_string(),
        );
    }

    let mut cpus = 0usize;
    let mut cpu_mem_base = None;
    for unit in view.units() {
        if !boot_role(catalog, &unit.kind, ComponentRole::Executable) {
            return Some(format!(
                "shared-device boot domain supports only CPU units; found '{}' ({})",
                unit.id, unit.kind
            ));
        }
        if unit.execution.is_some() {
            return Some(format!(
                "shared-device unit '{}' must not override execution",
                unit.id
            ));
        }
        let mem_base = unit
            .config
            .get("mem_base")
            .and_then(|value| value.as_u64())
            .unwrap_or(DEFAULT_DRAM_BASE);
        match cpu_mem_base {
            None => cpu_mem_base = Some(mem_base),
            Some(existing) if existing != mem_base => {
                return Some(format!(
                    "shared-device CPU '{}' mem_base 0x{mem_base:x} differs from the first CPU mem_base 0x{existing:x}",
                    unit.id
                ));
            }
            Some(_) => {}
        }
        cpus += 1;
    }
    if cpus == 0 {
        return Some("shared-device boot requires at least one CPU unit".to_string());
    }

    let Some(provider) = view.shared_device_provider() else {
        return Some("shared-device provider domain does not exist".to_string());
    };
    if provider.execution() == ExecutionBinding::Passive {
        return Some("shared-device provider domain must not be Passive".to_string());
    }
    for role in [
        ComponentRole::MainMemory,
        ComponentRole::TimerSource,
        ComponentRole::IrqProvider,
    ] {
        if provider
            .units()
            .iter()
            .find(|unit| {
                if role == ComponentRole::IrqProvider {
                    is_plic(catalog, &unit.kind)
                } else {
                    boot_role(catalog, &unit.kind, role)
                }
            })
            .is_none()
        {
            return Some(format!(
                "shared-device provider domain requires a {} unit",
                role.name()
            ));
        }
    }
    if boot.kernel.is_some()
        && provider
            .units()
            .iter()
            .find(|unit| boot_role(catalog, &unit.kind, ComponentRole::Console))
            .is_none()
    {
        return Some("shared-device kernel boot requires a provider UART".to_string());
    }
    let group_cpus = shared_device_group_cpus(view.expanded(), &provider_path, catalog);
    let clint = provider
        .units()
        .iter()
        .find(|unit| boot_role(catalog, &unit.kind, ComponentRole::TimerSource))
        .expect("shared-device provider CLINT was checked above");
    let num_harts = clint
        .config
        .get("num_harts")
        .and_then(|value| value.as_u64())
        .unwrap_or(1);
    if num_harts < group_cpus as u64 {
        return Some(format!(
            "shared-device CLINT num_harts {num_harts} is smaller than the {group_cpus} CPU units sharing the provider"
        ));
    }
    let plic = provider
        .units()
        .iter()
        .find(|unit| is_plic(catalog, &unit.kind))
        .expect("shared-device provider PLIC was checked above");
    let num_contexts = plic
        .config
        .get("num_contexts")
        .and_then(|value| value.as_u64())
        .unwrap_or(2);
    if num_contexts < (group_cpus as u64) * 2 {
        return Some(format!(
            "shared-device PLIC num_contexts {num_contexts} is smaller than 2 x {group_cpus} harts"
        ));
    }

    let dram_end = dram_base.saturating_add(dram_size);
    if dram_size == 0 {
        return Some("shared-device DRAM size must be positive".to_string());
    }
    let mut assets = vec![("firmware", boot.firmware_addr.unwrap_or(dram_base))];
    if boot.kernel.is_some() {
        assets.push((
            "kernel",
            boot.kernel_addr
                .unwrap_or(dram_base.saturating_add(DEFAULT_KERNEL_OFFSET)),
        ));
        assets.push((
            "dtb",
            boot.dtb_addr
                .unwrap_or(dram_base.saturating_add(DEFAULT_DTB_OFFSET)),
        ));
    }
    if let Some(addr) = boot.initrd.as_ref().and(boot.initrd_addr) {
        assets.push(("initrd", addr));
    }
    if let Some(addr) = cpu_mem_base {
        if addr < dram_base || addr >= dram_end {
            return Some(format!(
                "shared-device CPU mem_base 0x{addr:x} is outside shared DRAM 0x{dram_base:x}..0x{dram_end:x}"
            ));
        }
    }
    for (kind, addr) in assets {
        if addr < dram_base || addr >= dram_end {
            return Some(format!(
                "shared-device {kind} address 0x{addr:x} is outside shared DRAM 0x{dram_base:x}..0x{dram_end:x}"
            ));
        }
    }
    None
}

/// Validate the boot core requirements of the root boot domain and its
/// shared-device execution domains through catalog-declared behavior.
///
/// Every class-declared `BootBehavior.requirements` service role must be
/// provided by the domain (or its shared-device provider), and every
/// required asset must be declared by the domain's boot description.
pub fn validate_boot_requirements(
    view: &DomainView<'_>,
    catalog: &ComponentCatalog,
) -> OmniResult<()> {
    let expanded = view.expanded();
    let mut domains: Vec<DomainView<'_>> = vec![view.clone()];
    if let Ok(plans) = expanded.domain_plan() {
        for plan in plans {
            if plan.parent.is_some() && plan.domain.shared_devices.is_some() {
                if let Ok(domain) = DomainView::at(expanded, &plan.path) {
                    domains.push(domain);
                }
            }
        }
    }

    let mut boot_core_found = false;
    for domain in &domains {
        let cores: Vec<&crate::expanded::ExpandedUnit> = domain
            .units()
            .iter()
            .filter(|unit| is_boot_core(catalog, &unit.kind))
            .collect();
        if cores.is_empty() {
            continue;
        }
        boot_core_found = true;
        let provider = domain.shared_device_provider();
        let provider = provider.as_ref().unwrap_or(domain);
        for core in cores {
            let Some(class) = catalog.get(&core.kind) else {
                continue;
            };
            let Some(boot) = class.behavior.boot.as_ref() else {
                continue;
            };
            for requirement in &boot.requirements.services {
                let providers = provider
                    .units()
                    .iter()
                    .filter(|unit| class_has_role(Some(catalog), &unit.kind, requirement.role))
                    .count();
                if (providers as u32) < requirement.min {
                    return Err(rhetsim_core::error::OmniError::InvalidConfig(format!(
                        "boot requires a {} unit in domain '{}' (found {providers}, need {})",
                        requirement.role.name(),
                        provider.path().as_str(),
                        requirement.min
                    )));
                }
            }
            for requirement in &boot.requirements.assets {
                if !requirement.required {
                    continue;
                }
                let declared = domain.boot().is_some_and(|boot| {
                    boot.assets().iter().any(|asset| {
                        asset.kind == requirement.kind
                            && asset.path.is_some_and(|path| !path.is_empty())
                    })
                });
                if !declared {
                    return Err(rhetsim_core::error::OmniError::InvalidConfig(format!(
                        "boot requires a {} asset",
                        requirement.kind.name()
                    )));
                }
            }
        }
    }
    if !boot_core_found {
        return Err(rhetsim_core::error::OmniError::InvalidConfig(
            "boot requires at least one bootable executable unit (Executable + BootProtocol)"
                .to_string(),
        ));
    }
    Ok(())
}

fn is_boot_core(catalog: &ComponentCatalog, kind: &str) -> bool {
    class_has_role(Some(catalog), kind, ComponentRole::Executable)
        && class_has_role(Some(catalog), kind, ComponentRole::BootProtocol)
}
