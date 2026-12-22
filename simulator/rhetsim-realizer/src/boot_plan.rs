//! Pure boot asset planning for expanded v2 manifests (F1.9.1b).
//!
//! Planning resolves manifest-relative paths and DRAM-relative addresses but
//! never reads an asset or builds a unit, so every policy error is reported
//! before the boot path touches the filesystem.

use crate::realizer::{ChildDomains, Realizer};
use rhetsim_core::error::RhetResult;
use rhetsim_kit::behavior::{
    auxiliary_of, class_has_role, memory_base_from_config, memory_behavior_of,
    memory_size_from_config,
};
use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::system_desc::InterruptSpecEncoding;
use rhetsim_kit::{Clock, ComponentRole, ExecutionBinding};
use rhetsim_manifest::expanded::{DomainPlan, ExpandedManifest, ExpandedUnit};
use rhetsim_manifest::manifest::{AssetKind, BootDesc, BusDesc};
use rhetsim_manifest::view::DomainView;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
) -> RhetResult<BootAssetPlan> {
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

/// Interrupt specifier encoding declared by the class, when any.
fn interrupt_spec_of(catalog: &ComponentCatalog, kind: &str) -> Option<InterruptSpecEncoding> {
    catalog
        .get(kind)
        .and_then(|class| class.behavior.system_description.as_ref())
        .and_then(|description| description.interrupt_spec)
}

/// ARM GICv3-style controller (also exposes the generic-timer clock as a
/// TimerSource, but is the external interrupt controller).
fn is_gic(catalog: &ComponentCatalog, kind: &str) -> bool {
    interrupt_spec_of(catalog, kind) == Some(InterruptSpecEncoding::ArmGicV3)
}

/// CLINT-style private timer provider: an IrqProvider that also declares
/// TimerSource and is not an external interrupt controller.
fn is_clint(catalog: &ComponentCatalog, kind: &str) -> bool {
    class_has_role(Some(catalog), kind, ComponentRole::TimerSource)
        && class_has_role(Some(catalog), kind, ComponentRole::IrqProvider)
        && !is_gic(catalog, kind)
}

/// External interrupt controller (PLIC or GIC).
fn is_plic(catalog: &ComponentCatalog, kind: &str) -> bool {
    class_has_role(Some(catalog), kind, ComponentRole::IrqProvider) && !is_clint(catalog, kind)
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

#[derive(Clone, Copy)]
enum ChildBootSubject {
    ActiveChild,
    SharedDevice,
}

impl ChildBootSubject {
    fn context_label(self) -> &'static str {
        match self {
            Self::ActiveChild => "active child",
            Self::SharedDevice => "shared-device",
        }
    }

    fn boot_prefix(self) -> &'static str {
        match self {
            Self::ActiveChild => "active child",
            Self::SharedDevice => "shared-device boot",
        }
    }

    fn no_boot_message(self) -> &'static str {
        match self {
            Self::ActiveChild => "active child has no [domains.boot] firmware",
            Self::SharedDevice => "shared-device domain has no [domains.boot] firmware",
        }
    }

    fn firmware_required_message(self) -> &'static str {
        match self {
            Self::ActiveChild => "active child boot requires a firmware path",
            Self::SharedDevice => "shared-device boot requires a firmware path",
        }
    }

    fn asset_prefix(self) -> &'static str {
        match self {
            Self::ActiveChild => "child",
            Self::SharedDevice => "shared-device",
        }
    }

    fn dram_label(self) -> &'static str {
        match self {
            Self::ActiveChild => "child",
            Self::SharedDevice => "shared",
        }
    }
}

fn validate_child_boot_desc(
    subject: ChildBootSubject,
    boot: Option<&BootDesc>,
) -> Result<&BootDesc, String> {
    let Some(boot) = boot else {
        return Err(subject.no_boot_message().to_string());
    };
    if boot.firmware.as_deref().is_none_or(str::is_empty) {
        return Err(subject.firmware_required_message().to_string());
    }
    for (kind, path) in [
        ("kernel", &boot.kernel),
        ("initrd", &boot.initrd),
        ("dtb", &boot.dtb),
    ] {
        if path.as_deref().is_some_and(str::is_empty) {
            return Err(format!("{} {kind} path is empty", subject.boot_prefix()));
        }
    }
    if boot.kernel.is_none() {
        if boot.kernel_addr.is_some() {
            return Err(format!(
                "{} kernel_addr requires a kernel",
                subject.boot_prefix()
            ));
        }
        if boot.initrd.is_some() || boot.initrd_addr.is_some() {
            return Err(format!(
                "{} initrd requires a kernel",
                subject.boot_prefix()
            ));
        }
        if boot.append.is_some() {
            return Err(format!(
                "{} append requires a kernel",
                subject.boot_prefix()
            ));
        }
    } else if boot.initrd_addr.is_some() && boot.initrd.is_none() {
        return Err(format!(
            "{} initrd_addr requires an initrd",
            subject.boot_prefix()
        ));
    }
    Ok(boot)
}

fn child_boot_asset_addresses(
    boot: &BootDesc,
    dram_base: u64,
    include_default_initrd: bool,
) -> Vec<(&'static str, u64)> {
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
    if include_default_initrd {
        if boot.initrd.is_some() {
            assets.push((
                "initrd",
                boot.initrd_addr
                    .unwrap_or(dram_base.saturating_add(DEFAULT_INITRD_OFFSET)),
            ));
        }
    } else if let Some(addr) = boot.initrd.as_ref().and(boot.initrd_addr) {
        assets.push(("initrd", addr));
    }
    assets
}

fn validate_child_boot_asset_bounds(
    subject: ChildBootSubject,
    boot: &BootDesc,
    dram_base: u64,
    dram_size: u64,
    include_default_initrd: bool,
) -> Option<String> {
    let dram_end = dram_base.saturating_add(dram_size);
    for (kind, addr) in child_boot_asset_addresses(boot, dram_base, include_default_initrd) {
        if addr < dram_base || addr >= dram_end {
            return Some(format!(
                "{} {kind} address 0x{addr:x} is outside {} DRAM 0x{dram_base:x}..0x{dram_end:x}",
                subject.asset_prefix(),
                subject.dram_label()
            ));
        }
    }
    None
}

fn check_cpu_mem_base(
    subject: ChildBootSubject,
    unit: &ExpandedUnit,
    default_mem_base: u64,
    first_mem_base: &mut Option<u64>,
) -> Option<String> {
    let mem_base = unit
        .config
        .get("mem_base")
        .and_then(|value| value.as_u64())
        .unwrap_or(default_mem_base);
    match *first_mem_base {
        None => {
            *first_mem_base = Some(mem_base);
            None
        }
        Some(existing) if existing != mem_base => Some(format!(
            "{} CPU '{}' mem_base 0x{mem_base:x} differs from the first CPU mem_base 0x{existing:x}",
            subject.context_label(),
            unit.id
        )),
        Some(_) => None,
    }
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
    let boot = match validate_child_boot_desc(ChildBootSubject::ActiveChild, boot) {
        Ok(boot) => boot,
        Err(reason) => return Some(reason),
    };

    let units = view.units();
    let mut cpu = 0usize;
    let mut dram = 0usize;
    let mut clint = 0usize;
    let mut plic = 0usize;
    let mut uart = 0usize;
    for unit in units {
        let mut recognized = false;
        if boot_role(catalog, &unit.kind, ComponentRole::Executable) {
            cpu += 1;
            recognized = true;
        }
        if boot_role(catalog, &unit.kind, ComponentRole::MainMemory) {
            dram += 1;
            recognized = true;
        }
        if boot_role(catalog, &unit.kind, ComponentRole::TimerSource) {
            // Counts every timer source, including a GIC's generic-timer
            // clock; a GIC also counts as the external controller below.
            clint += 1;
            recognized = true;
        }
        if is_plic(catalog, &unit.kind) {
            plic += 1;
            recognized = true;
        }
        if boot_role(catalog, &unit.kind, ComponentRole::Console) {
            uart += 1;
            recognized = true;
        }
        // Composite child domains may add adapter-owned bridge/service or
        // extra memory units alongside the bootable machine core.
        if !recognized
            && (auxiliary_of(Some(catalog), &unit.kind) || declares_memory(catalog, &unit.kind))
        {
            recognized = true;
        }
        if !recognized {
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
        if let Some(reason) = check_cpu_mem_base(
            ChildBootSubject::ActiveChild,
            unit,
            dram_base,
            &mut cpu_mem_base,
        ) {
            return Some(reason);
        }
    }
    let timer_unit = view
        .units()
        .iter()
        .find(|unit| boot_role(catalog, &unit.kind, ComponentRole::TimerSource))
        .expect("unit counts were checked above");
    if is_gic(catalog, &timer_unit.kind) {
        let num_cpus = timer_unit
            .config
            .get("num_cpus")
            .and_then(|value| value.as_u64())
            .unwrap_or(1);
        if num_cpus < cpu as u64 {
            return Some(format!(
                "active child GICv3 num_cpus {num_cpus} is smaller than the {cpu} CPU units"
            ));
        }
    } else {
        let num_harts = timer_unit
            .config
            .get("num_harts")
            .and_then(|value| value.as_u64())
            .unwrap_or(1);
        if num_harts < cpu as u64 {
            return Some(format!(
                "active child CLINT num_harts {num_harts} is smaller than the {cpu} CPU units"
            ));
        }
    }
    let plic_unit = view
        .units()
        .iter()
        .find(|unit| is_plic(catalog, &unit.kind))
        .expect("unit counts were checked above");
    if !is_gic(catalog, &plic_unit.kind) {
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
        if !is_gic(catalog, &plic.kind) {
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
    }

    if dram_size == 0 {
        return Some(format!(
            "{} DRAM size must be positive",
            ChildBootSubject::ActiveChild.context_label()
        ));
    }
    validate_child_boot_asset_bounds(
        ChildBootSubject::ActiveChild,
        boot,
        dram_base,
        dram_size,
        true,
    )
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
    let boot = match validate_child_boot_desc(ChildBootSubject::SharedDevice, boot) {
        Ok(boot) => boot,
        Err(reason) => return Some(reason),
    };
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
        if let Some(reason) = check_cpu_mem_base(
            ChildBootSubject::SharedDevice,
            unit,
            DEFAULT_DRAM_BASE,
            &mut cpu_mem_base,
        ) {
            return Some(reason);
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
    let timer = provider
        .units()
        .iter()
        .find(|unit| boot_role(catalog, &unit.kind, ComponentRole::TimerSource))
        .expect("shared-device provider timer was checked above");
    if is_gic(catalog, &timer.kind) {
        let num_cpus = timer
            .config
            .get("num_cpus")
            .and_then(|value| value.as_u64())
            .unwrap_or(1);
        if num_cpus < group_cpus as u64 {
            return Some(format!(
                "shared-device GICv3 num_cpus {num_cpus} is smaller than the {group_cpus} CPU units sharing the provider"
            ));
        }
    } else {
        let num_harts = timer
            .config
            .get("num_harts")
            .and_then(|value| value.as_u64())
            .unwrap_or(1);
        if num_harts < group_cpus as u64 {
            return Some(format!(
                "shared-device CLINT num_harts {num_harts} is smaller than the {group_cpus} CPU units sharing the provider"
            ));
        }
    }
    let plic = provider
        .units()
        .iter()
        .find(|unit| is_plic(catalog, &unit.kind))
        .expect("shared-device provider interrupt controller was checked above");
    if !is_gic(catalog, &plic.kind) {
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
    }

    if dram_size == 0 {
        return Some(format!(
            "{} DRAM size must be positive",
            ChildBootSubject::SharedDevice.context_label()
        ));
    }
    let dram_end = dram_base.saturating_add(dram_size);
    if let Some(addr) = cpu_mem_base {
        if addr < dram_base || addr >= dram_end {
            return Some(format!(
                "shared-device CPU mem_base 0x{addr:x} is outside shared DRAM 0x{dram_base:x}..0x{dram_end:x}"
            ));
        }
    }
    validate_child_boot_asset_bounds(
        ChildBootSubject::SharedDevice,
        boot,
        dram_base,
        dram_size,
        false,
    )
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
) -> RhetResult<()> {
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
        let cores: Vec<&rhetsim_manifest::expanded::ExpandedUnit> = domain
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
                    return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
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
                    return Err(rhetsim_core::error::RhetError::InvalidConfig(format!(
                        "boot requires a {} asset",
                        requirement.kind.name()
                    )));
                }
            }
        }
    }
    if !boot_core_found {
        return Err(rhetsim_core::error::RhetError::InvalidConfig(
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

/// Platform boot plan: root view, boot assets and reserved child runtimes.
pub struct BootPlan<'a> {
    pub root: DomainView<'a>,
    /// Kept for preflight tests.
    #[allow(dead_code)]
    pub child_views: Vec<DomainView<'a>>,
    /// Kept for preflight tests.
    #[allow(dead_code)]
    pub children: ChildDomains,
    pub boot_assets: BootAssetPlan,
}

/// Validate and assemble the boot plan for `expanded` using `catalog`.
///
/// This is the platform-side boot policy that used to live in the CLI entry
/// layer; the CLI and control callers pass their resolved component catalog.
pub fn plan_boot<'a>(
    expanded: &'a ExpandedManifest,
    manifest_dir: &Path,
    catalog: &ComponentCatalog,
) -> Result<BootPlan<'a>, String> {
    if expanded.domains.is_empty() {
        return Err("expanded manifest has no domains".to_string());
    }

    let plans = expanded
        .domain_plan()
        .map_err(|error| format!("invalid domain tree: {error}"))?;
    let root =
        DomainView::root(expanded).map_err(|error| format!("invalid domain tree: {error}"))?;
    if !expanded.boundaries.is_empty() {
        let mem_buses = root
            .buses()
            .iter()
            .filter(|bus| matches!(bus, rhetsim_manifest::BusDesc::Mem { .. }))
            .count();
        if mem_buses != 1 {
            return Err(
                "boundaries on the boot path require exactly one root memory bus".to_string(),
            );
        }
    }

    validate_boot_requirements(&root, catalog).map_err(|error| error.to_string())?;

    let boot_assets = plan_boot_assets(expanded, manifest_dir, catalog)
        .map_err(|error| format!("invalid boot assets: {error}"))?;

    let child_plans: Vec<&DomainPlan<'_>> =
        plans.iter().filter(|plan| !plan.path.is_root()).collect();
    let mut booted = Vec::new();
    for plan in &child_plans {
        if plan.execution == ExecutionBinding::Passive {
            continue;
        }
        let child = boot_assets.domain(&plan.path).ok_or_else(|| {
            format!(
                "child domain '{}' is missing from the boot asset plan",
                plan.path.as_str()
            )
        })?;
        if !child.runnable {
            return Err(format!(
                "child domain '{}': {}",
                plan.path.as_str(),
                child.reason.as_deref().unwrap_or("not bootable")
            ));
        }
        booted.push(plan.path.clone());
    }

    let mut child_views = Vec::with_capacity(child_plans.len());
    for plan in &child_plans {
        child_views.push(
            DomainView::at(expanded, &plan.path)
                .map_err(|error| format!("invalid domain tree: {error}"))?,
        );
    }

    let mut children = if child_views.is_empty() {
        ChildDomains::default()
    } else {
        let realizer =
            Realizer::with_catalog(Arc::new(catalog.clone())).with_clock(Clock::manual());
        realizer
            .realize_child_domains_for_boot(expanded, manifest_dir, &booted)
            .map_err(|error| error.to_string())?
    };

    for path in &booted {
        let child = children
            .boot_domains
            .iter()
            .find(|child| &child.path == path)
            .ok_or_else(|| {
                format!(
                    "child domain '{}': boot runtime was not reserved",
                    path.as_str()
                )
            })?;
        let scope_id = child.execution.scope.ok_or_else(|| {
            format!(
                "active child domain '{}' must own a dedicated execution scope; \
                 use execution = {{ local = \"deterministic\" }}",
                path.as_str()
            )
        })?;
        let scope = children.scope(scope_id).ok_or_else(|| {
            format!(
                "child domain '{}': execution scope {scope_id} is missing",
                path.as_str()
            )
        })?;
        if scope.domains().len() != 1 || &scope.domains()[0] != path {
            return Err(format!(
                "active child domain '{}' must own a dedicated execution scope; \
                 use execution = {{ local = \"deterministic\" }}",
                path.as_str()
            ));
        }
    }

    children
        .warnings
        .extend(boot_assets.warnings.iter().cloned());

    Ok(BootPlan {
        root,
        child_views,
        children,
        boot_assets,
    })
}
