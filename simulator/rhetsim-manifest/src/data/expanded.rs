//! Expanded manifest v2: author manifest -> root Domain.
//!
//! A1 only produces the root Domain; author-supplied domains and boundaries
//! are a later stage. The concrete `ExpandedUnit` fields intentionally avoid
//! `serde(flatten)` with `deny_unknown_fields`, which Serde does not support.

use crate::manifest::{BootDesc, BusDesc, FidelityRequest, Manifest, UnitDesc};
use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::TimingKind;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::qos::{QosArbitration, QosProfile};
use rhetsim_core::security::MemSecurity;
pub use rhetsim_core::slot::SlotSpec;
use rhetsim_core::unit::BootSide;
use rhetsim_kit::registry::DomainPath;
use rhetsim_kit::{
    BoundaryCapabilities, BoundaryKind, BoundarySideId, DomainPowerState, ExecutionBinding,
    ExecutionScopeKind, PowerAction,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Version of the expanded manifest format.
pub const EXPANDED_SCHEMA_VERSION: u32 = 2;

/// Default MMIO window size of one boundary side.
pub const DEFAULT_BOUNDARY_WINDOW_SIZE: u64 = rhetsim_kit::CHANNEL_WINDOW_SIZE;

/// Minimum MMIO window size of one boundary side (the Channel register block).
pub const MIN_BOUNDARY_WINDOW_SIZE: u64 = rhetsim_kit::CHANNEL_WINDOW_MIN;

fn default_schema_version() -> u32 {
    EXPANDED_SCHEMA_VERSION
}

fn default_boundary_window_size() -> u64 {
    DEFAULT_BOUNDARY_WINDOW_SIZE
}

fn boundary_window_size_is_default(size: &u64) -> bool {
    *size == DEFAULT_BOUNDARY_WINDOW_SIZE
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Runtime-facing manifest after count expansion, reference rewriting and
/// root-domain wrapping.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpandedManifest {
    /// Version of the expanded manifest format.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Platform name.
    pub name: String,
    /// Boot description.
    #[serde(default)]
    pub boot: BootDesc,
    /// Domains; the expanded form always has a root domain.
    #[serde(default)]
    pub domains: Vec<DomainDesc>,
    /// Platform-owned boundaries between domains.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boundaries: Vec<BoundaryDesc>,
    /// Manifest authorization for boundary power-control requests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub power_grants: Vec<PowerGrantDesc>,
    /// Optional machine-profile data selected by the layered machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<crate::profile::ProfileDesc>,
    /// Predeclared hotplug slots (A7.3a).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slots: Vec<SlotSpec>,
    /// Unit templates available to hotplug slots.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slot_templates: Vec<SlotTemplateDesc>,
    /// H2 child-domain templates available to hotplug slots.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domain_templates: Vec<DomainTemplateDesc>,
}

impl ExpandedManifest {
    /// Serialize to TOML for `--print-expanded`.
    pub fn to_toml(&self) -> RhetResult<String> {
        toml::to_string(self).map_err(|error| RhetError::InvalidConfig(error.to_string()))
    }

    /// The root domain, if present.
    pub fn root(&self) -> Option<&DomainDesc> {
        self.domains.iter().find(|domain| domain.parent.is_none())
    }

    /// Effective root boot description.
    ///
    /// A root domain may declare [`DomainDesc::boot`]; otherwise the
    /// top-level `[boot]` table applies. Non-root domains never inherit it.
    pub fn root_boot(&self) -> Option<&BootDesc> {
        let root = self.root()?;
        if let Some(boot) = &root.boot {
            return Some(boot);
        }
        if self.boot.is_empty() {
            None
        } else {
            Some(&self.boot)
        }
    }

    /// Reject two authorities for the root boot assets.
    pub fn check_boot_selection(&self) -> RhetResult<()> {
        let Some(root) = self.root() else {
            return Ok(());
        };
        if root.boot.is_some() && !self.boot.is_empty() {
            return Err(RhetError::InvalidConfig(
                "root domain declares [domains.boot] while the top-level [boot] table is also non-empty; declare root boot assets in exactly one place".to_string(),
            ));
        }
        Ok(())
    }

    /// Look up a declared boundary by id.
    pub fn boundary(&self, id: &str) -> Option<&BoundaryDesc> {
        self.boundaries.iter().find(|boundary| boundary.id == id)
    }

    /// Validate the domain tree and return domains in canonical order
    /// (root first, then parents before children).
    pub fn domain_plan(&self) -> RhetResult<Vec<DomainPlan<'_>>> {
        if self.domains.is_empty() {
            return Err(RhetError::InvalidConfig(
                "expanded manifest has no domains; exactly one root domain is required".into(),
            ));
        }

        let mut indices: HashMap<&str, usize> = HashMap::new();
        for (index, domain) in self.domains.iter().enumerate() {
            if domain.id.is_empty() {
                return Err(RhetError::InvalidConfig(
                    "expanded manifest contains a domain with an empty id".into(),
                ));
            }
            if domain.id != "root" && domain.id.contains('.') {
                return Err(RhetError::InvalidConfig(format!(
                    "domain '{}' must be a single path segment; declare parent = '{}' and id = '{}'",
                    domain.id,
                    domain.id.rsplit_once('.').map(|(parent, _)| parent).unwrap_or("root"),
                    domain.id.rsplit_once('.').map(|(_, leaf)| leaf).unwrap_or(&domain.id)
                )));
            }
            if indices.insert(domain.id.as_str(), index).is_some() {
                return Err(RhetError::InvalidConfig(format!(
                    "domain '{}' is declared more than once",
                    domain.id
                )));
            }
        }

        let mut roots = self
            .domains
            .iter()
            .enumerate()
            .filter(|(_, domain)| domain.parent.is_none());
        let Some((root_index, root)) = roots.next() else {
            return Err(RhetError::InvalidConfig(
                "expanded manifest has no root domain".into(),
            ));
        };
        if root.id != "root" {
            return Err(RhetError::InvalidConfig(format!(
                "root domain id must be 'root', found '{}'",
                root.id
            )));
        }
        if let Some((_, extra)) = roots.next() {
            return Err(RhetError::InvalidConfig(format!(
                "expanded manifest has multiple root domains: 'root', '{}'",
                extra.id
            )));
        }

        for domain in &self.domains {
            let Some(parent) = domain.parent.as_deref() else {
                continue;
            };
            if parent == domain.id {
                return Err(RhetError::InvalidConfig(format!(
                    "domain '{}' must not be its own parent",
                    domain.id
                )));
            }
            if !indices.contains_key(parent) {
                return Err(RhetError::InvalidConfig(format!(
                    "domain '{}' has unknown parent '{}'",
                    domain.id, parent
                )));
            }
        }

        let mut children: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, domain) in self.domains.iter().enumerate() {
            if let Some(parent) = domain.parent.as_deref() {
                children.entry(parent).or_default().push(index);
            }
        }

        let mut plan = Vec::with_capacity(self.domains.len());
        let mut visited = std::collections::HashSet::new();
        let mut queue = std::collections::VecDeque::new();
        queue.push_back((
            root_index,
            DomainPath::root(),
            None,
            ExecutionBinding::Inherit,
        ));
        while let Some((index, path, parent, parent_execution)) = queue.pop_front() {
            if !visited.insert(index) {
                continue;
            }
            let domain = &self.domains[index];
            let execution = domain.execution.inherit_from(parent_execution);
            plan.push(DomainPlan {
                domain,
                path: path.clone(),
                parent: parent.clone(),
                execution,
            });
            if let Some(child_indices) = children.get(domain.id.as_str()) {
                for &child_index in child_indices {
                    let child = &self.domains[child_index];
                    queue.push_back((
                        child_index,
                        path.child(&child.id),
                        Some(path.clone()),
                        execution,
                    ));
                }
            }
        }

        if plan.len() != self.domains.len() {
            let mut unreachable: Vec<&str> = self
                .domains
                .iter()
                .filter(|domain| !plan.iter().any(|item| std::ptr::eq(item.domain, *domain)))
                .map(|domain| domain.id.as_str())
                .collect();
            unreachable.sort_unstable();
            return Err(RhetError::InvalidConfig(format!(
                "domain tree contains a cycle or unreachable domains: {}",
                unreachable.join(", ")
            )));
        }

        Ok(plan)
    }

    /// Return a copy with domains in canonical order.
    pub fn canonicalized(&self) -> RhetResult<Self> {
        let plan = self.domain_plan()?;
        let domains = plan.into_iter().map(|item| item.domain.clone()).collect();
        Ok(Self {
            schema_version: self.schema_version,
            name: self.name.clone(),
            boot: self.boot.clone(),
            domains,
            boundaries: self.boundaries.clone(),
            power_grants: self.power_grants.clone(),
            profile: self.profile.clone(),
            slots: self.slots.clone(),
            slot_templates: self.slot_templates.clone(),
            domain_templates: self.domain_templates.clone(),
        })
    }

    /// Flat compatibility projection for `--flatten` and x86 bzImage checks.
    ///
    /// The RISC-V Linux boot path consumes [`crate::DomainView`] directly and
    /// no longer uses this projection.
    pub fn root_manifest(&self) -> Option<Manifest> {
        let root = self.root()?;
        Some(Manifest {
            name: self.name.clone(),
            templates: self
                .slot_templates
                .iter()
                .map(|template| UnitDesc {
                    id: template.id.clone(),
                    kind: template.kind.clone(),
                    template: None,
                    backend: template.backend,
                    timing: template.timing,
                    fidelity: template.fidelity,
                    config: template.config.clone(),
                    sub_units: Vec::new(),
                    count: None,
                    execution: None,
                    depends_on: Vec::new(),
                })
                .collect(),
            domain_templates: self.domain_templates.clone(),
            slots: self.slots.clone(),
            units: root.units.iter().map(ExpandedUnit::to_unit_desc).collect(),
            buses: root.buses.clone(),
            boot: self.root_boot().cloned().unwrap_or_default(),
            profile: self.profile.clone(),
            scenario: None,
        })
    }
}

/// One domain in canonical plan order.
#[derive(Debug, Clone)]
pub struct DomainPlan<'a> {
    /// Domain declaration.
    pub domain: &'a DomainDesc,
    /// Domain path after parent composition.
    pub path: DomainPath,
    /// Parent domain path; `None` for the root domain.
    pub parent: Option<DomainPath>,
    /// Effective execution binding after inheritance.
    pub execution: ExecutionBinding,
}

/// One domain and its units/buses.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainDesc {
    /// Domain id; the root domain is "root".
    pub id: String,
    /// Parent domain id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Execution binding for the domain.
    #[serde(default)]
    pub execution: ExecutionBinding,
    /// Domain must never be powered off by a peer.
    #[serde(default, skip_serializing_if = "is_false")]
    pub always_on: bool,
    /// Power state at platform realization (default On).
    #[serde(default = "default_initial_power")]
    pub initial_power: DomainPowerState,
    /// Wake sources that may start the domain (Channel only in v1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wake: Vec<WakeSourceDesc>,
    /// Boot assets owned by this domain; non-root domains never inherit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<BootDesc>,
    /// Optional shared-device composition: devices and memory mappings of
    /// an ancestor domain are exposed as read/write views in this domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_devices: Option<SharedDevicesDesc>,
    /// Optional per-domain clock reference inside the bound execution scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<DomainClockDesc>,
    /// Expanded units.
    #[serde(default)]
    pub units: Vec<ExpandedUnit>,
    /// Rewritten buses.
    #[serde(default)]
    pub buses: Vec<BusDesc>,
}

/// Shared-device composition declaration for an execution domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedDevicesDesc {
    /// Ancestor domain that owns the shared devices.
    pub domain: String,
}

fn default_clock_ratio() -> u32 {
    1
}

/// Per-domain clock declaration relative to the bound execution scope.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainClockDesc {
    /// Numerator of the domain/scope clock ratio (default 1).
    #[serde(default = "default_clock_ratio")]
    pub ratio_num: u32,
    /// Denominator of the domain/scope clock ratio (default 1).
    #[serde(default = "default_clock_ratio")]
    pub ratio_den: u32,
    /// Optional declared nominal frequency in Hz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency_hz: Option<u64>,
}

impl Default for DomainClockDesc {
    fn default() -> Self {
        Self {
            ratio_num: 1,
            ratio_den: 1,
            frequency_hz: None,
        }
    }
}

/// Declared wake source of a powered-off domain.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakeSourceDesc {
    /// Channel boundary whose traffic may wake the domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

fn default_initial_power() -> DomainPowerState {
    DomainPowerState::On
}

fn default_domain_template_execution() -> ExecutionBinding {
    ExecutionBinding::Local(ExecutionScopeKind::Deterministic)
}

fn default_ready_side() -> BootSide {
    BootSide::B
}

fn default_ready_window_size() -> u64 {
    0x1000
}

/// Ready-gate contract of one H2 child domain template.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadyGateDesc {
    /// Platform-owned Channel boundary id created for this template.
    pub boundary: String,
    /// Child-side boundary side polled by the platform.
    #[serde(default = "default_ready_side")]
    pub side: BootSide,
    /// Channel DATA register index (0..8).
    pub register: u8,
    /// Expected register value.
    pub value: u64,
    /// Child-side Channel view window base.
    #[serde(default)]
    pub window_base: u64,
    /// Child-side Channel view window size.
    #[serde(default = "default_ready_window_size")]
    pub window_size: u64,
    /// Retired platform-step budget before plug times out.
    pub timeout_steps: u64,
}

/// H2 hotplug child-domain template.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainTemplateDesc {
    /// Template id (unique across unit and domain templates).
    pub id: String,
    /// Execution binding of the child domain.
    #[serde(default = "default_domain_template_execution")]
    pub execution: ExecutionBinding,
    /// Initial power of the child domain when plugged.
    #[serde(default = "default_initial_power")]
    pub initial_power: DomainPowerState,
    /// Optional child-domain boot assets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<BootDesc>,
    /// Optional per-domain clock declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<DomainClockDesc>,
    /// Unit id inside this template implementing the PCIe slot function.
    pub pcie_function: String,
    /// Ready condition polled on the template's platform-owned Channel.
    pub ready: ReadyGateDesc,
    /// Child-domain units.
    #[serde(default)]
    pub units: Vec<ExpandedUnit>,
    /// Child-domain buses.
    #[serde(default)]
    pub buses: Vec<BusDesc>,
}

/// One hotplug slot template carried in the expanded manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotTemplateDesc {
    /// Template id.
    pub id: String,
    /// Component kind instantiated from the template.
    pub kind: String,
    /// Execution backend for the instantiated unit.
    #[serde(default)]
    pub backend: BackendKind,
    /// Timing kind for the instantiated unit.
    #[serde(default)]
    pub timing: TimingKind,
    /// Requested model fidelity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fidelity: Option<FidelityRequest>,
    /// Raw component configuration.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub config: serde_json::Value,
}

/// A unit after count expansion and reference rewriting.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpandedUnit {
    /// Expanded unit id (`base` or `base[i]`).
    pub id: String,
    /// Canonical manifest kind.
    pub kind: String,
    /// Execution backend.
    #[serde(default)]
    pub backend: BackendKind,
    /// Timing kind.
    #[serde(default)]
    pub timing: TimingKind,
    /// Requested fidelity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fidelity: Option<FidelityRequest>,
    /// Raw component configuration.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub config: serde_json::Value,
    /// Optional execution binding override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<ExecutionBinding>,
    /// Expanded dependency ids.
    #[serde(default)]
    pub depends_on: Vec<String>,
}

impl ExpandedUnit {
    /// Reconstruct the legacy flat descriptor for boot/compat paths.
    pub fn to_unit_desc(&self) -> UnitDesc {
        UnitDesc {
            id: self.id.clone(),
            kind: self.kind.clone(),
            template: None,
            backend: self.backend,
            timing: self.timing,
            fidelity: self.fidelity,
            config: self.config.clone(),
            sub_units: Vec::new(),
            count: None,
            execution: self.execution,
            depends_on: self.depends_on.clone(),
        }
    }
}

/// Owner of a boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryOwner {
    /// Platform-owned boundary.
    #[default]
    Platform,
    /// Composite-owned boundary (currently the adapter-owned child device,
    /// F1.12).
    Composite,
}

impl BoundaryOwner {
    /// Stable manifest/CLI name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::Composite => "composite",
        }
    }

    /// Whether this is the default owner.
    pub fn is_platform(&self) -> bool {
        *self == Self::Platform
    }

    /// Whether a composite child owns this boundary.
    pub fn is_composite(&self) -> bool {
        *self == Self::Composite
    }
}

/// Cross-domain ordering mode of a boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundarySync {
    /// Boundary operations execute inline at the caller's virtual time.
    #[default]
    Synchronous,
    /// Asynchronous event queue (not implemented in F1.5).
    Event,
    /// Request/acknowledge handshake (not implemented in F1.5).
    Handshake,
}

impl BoundarySync {
    /// Stable manifest/CLI name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Synchronous => "synchronous",
            Self::Event => "event",
            Self::Handshake => "handshake",
        }
    }

    /// Whether this is the default synchronous mode.
    pub fn is_synchronous(&self) -> bool {
        *self == Self::Synchronous
    }
}

/// One platform-owned boundary between two domains.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundaryDesc {
    /// Platform-unique boundary id.
    pub id: String,
    /// Boundary kind; F1.5 supports `channel`.
    pub kind: BoundaryKind,
    /// Boundary owner.
    #[serde(default, skip_serializing_if = "BoundaryOwner::is_platform")]
    pub owner: BoundaryOwner,
    /// Cross-domain ordering mode.
    #[serde(default, skip_serializing_if = "BoundarySync::is_synchronous")]
    pub sync: BoundarySync,
    /// Declarative boundary: the data path stays in the adapter/device; only
    /// the relationship, lifecycle and power state are modeled. F1.13
    /// supports this for `channel` (K230 IPCM).
    #[serde(default, skip_serializing_if = "is_false")]
    pub declarative: bool,
    /// Composite owner unit id (`owner = composite`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_unit: Option<String>,
    /// DMA ports owned by this boundary.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dma_ports: Vec<DmaPortDesc>,
    /// Fabric/NoC port routes and QoS declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fabric: Option<FabricPortDesc>,
    /// IOVA translation domain declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<TranslationDomainDesc>,
    /// IRQ/MSI remap domain declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irq_domain: Option<IrqDomainDesc>,
    /// Secure/non-secure side worlds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<SecurityDomainDesc>,
    /// PCIe function routing declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pcie: Option<PcieFunctionDesc>,
    /// External simulator domain declaration (A7.3b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<ExternalDomainDesc>,
    /// CXL domain boundary declaration (A7.3b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cxl: Option<CxlDesc>,
    /// Chiplet die-to-die boundary declaration (A7.3b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chiplet: Option<ChipletDesc>,
    /// Exactly two sides, in A/B order.
    #[serde(default)]
    pub sides: Vec<BoundarySideDesc>,
}

impl Default for BoundaryDesc {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: BoundaryKind::Channel,
            owner: BoundaryOwner::default(),
            sync: BoundarySync::default(),
            declarative: false,
            owner_unit: None,
            dma_ports: Vec::new(),
            fabric: None,
            translation: None,
            irq_domain: None,
            security: None,
            pcie: None,
            external: None,
            cxl: None,
            chiplet: None,
            sides: Vec::new(),
        }
    }
}

impl BoundaryDesc {
    /// Whether this boundary kind owns a view unit on each side.
    ///
    /// Concrete channels and PCIe functions expose side views; declarative
    /// channels and all other boundary kinds are explicitly viewless.
    pub fn has_side_views(&self) -> bool {
        match self.kind {
            BoundaryKind::Channel => !self.declarative,
            BoundaryKind::PcieFunction => true,
            _ => false,
        }
    }

    /// Declared or default side view id when this boundary owns side views.
    pub fn side_view_id(&self, side: &BoundarySideDesc) -> Option<String> {
        self.has_side_views()
            .then(|| side.view.clone().unwrap_or_else(|| self.id.clone()))
    }

    /// Runtime view id generated for one side-A external window.
    pub fn window_view_id(&self, window_index: usize) -> String {
        format!("{}__extwin{}", self.id, window_index)
    }

    /// Effective capabilities: kind baseline plus declared routing blocks.
    pub fn capabilities(&self) -> BoundaryCapabilities {
        let mut caps = if self.kind == BoundaryKind::Channel && self.declarative {
            BoundaryCapabilities::SYNC | BoundaryCapabilities::POWER_CONTROL
        } else if self.kind == BoundaryKind::ExternalDomain {
            let mut caps = BoundaryCapabilities::SYNC;
            if self
                .external
                .as_ref()
                .is_some_and(|external| !external.windows.is_empty())
            {
                caps |= BoundaryCapabilities::ADDRESS_WINDOW;
            }
            if self
                .external
                .as_ref()
                .is_some_and(|external| !external.irqs.is_empty())
            {
                caps |= BoundaryCapabilities::IRQ_ROUTE;
            }
            caps
        } else {
            self.kind.capabilities()
        };
        if !self.dma_ports.is_empty() {
            caps |= BoundaryCapabilities::DMA_PORT;
        }
        if self
            .fabric
            .as_ref()
            .is_some_and(|fabric| fabric.qos.is_some())
            || self
                .chiplet
                .as_ref()
                .is_some_and(|chiplet| chiplet.qos.is_some())
        {
            caps |= BoundaryCapabilities::QOS;
        }
        if self.cxl.as_ref().is_some_and(|cxl| cxl.cache)
            || self
                .chiplet
                .as_ref()
                .is_some_and(|chiplet| chiplet.coherency)
        {
            caps |= BoundaryCapabilities::COHERENCY;
        }
        caps
    }
}

/// One Fabric/NoC window route.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FabricRouteDesc {
    /// Side that sees the window.
    pub side: BoundarySideId,
    /// Window base in that side's domain.
    pub base: u64,
    /// Window size in bytes.
    pub size: u64,
    /// Target base in the peer domain.
    pub target_base: u64,
}

/// Fabric QoS declaration.
///
/// Converted to the foundation [`QosProfile`] and attached to the runtime
/// `FabricPortBoundary` deterministic accounting test double (A3). Only
/// `FabricPortDesc` consumes it; `ChipletDesc.qos` remains a declaration until
/// the chiplet data plane exists.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FabricQosDesc {
    /// Declared aggregate bandwidth in GB/s (`0` means unconstrained).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bandwidth_gbps: Option<u64>,
    /// Declared fixed latency in nanoseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ns: Option<u64>,
    /// Declared traffic class label (declarative; carried in manifests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// Maximum waiting requests behind the active transfer (`0` = unbounded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_depth: Option<u32>,
    /// Arbitration policy for concurrently queued requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arbitration: Option<QosArbitration>,
}

impl FabricQosDesc {
    /// Convert the manifest declaration into the foundation QoS timing profile.
    pub fn qos_profile(&self) -> QosProfile {
        QosProfile {
            bandwidth_gbps: self.bandwidth_gbps.unwrap_or(0),
            latency_ns: self.latency_ns.unwrap_or(0),
            queue_depth: self.queue_depth.unwrap_or(0),
            arbitration: self.arbitration.unwrap_or_default(),
        }
    }
}

/// Fabric/NoC port declaration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FabricPortDesc {
    /// Window routes.
    #[serde(default)]
    pub routes: Vec<FabricRouteDesc>,
    /// Optional QoS declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos: Option<FabricQosDesc>,
}

/// IOMMU permissions for an initial translation map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IommuPermsDesc {
    /// Read and write.
    #[default]
    Rw,
    /// Read only.
    Ro,
    /// Write only.
    Wo,
}

/// One stream's translation domain.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamDesc {
    /// Stream/requester id.
    pub id: u32,
    /// Domain the stream is attached to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

/// One initial IOVA mapping.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranslationMapDesc {
    /// Stream whose domain receives the mapping.
    pub stream: u32,
    /// First IOVA.
    pub iova_start: u64,
    /// End IOVA (exclusive).
    pub iova_end: u64,
    /// First translated PA.
    pub pa_start: u64,
    /// Access permissions.
    #[serde(default)]
    pub perms: IommuPermsDesc,
}

/// IOVA translation-domain declaration (SMMU/MPU test double).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranslationDomainDesc {
    /// Streams attached to translation domains.
    #[serde(default)]
    pub streams: Vec<StreamDesc>,
    /// Initial mappings.
    #[serde(default)]
    pub mappings: Vec<TranslationMapDesc>,
    /// Default domain for unlisted streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_domain: Option<String>,
    /// ATS declaration only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ats: bool,
    /// PRI declaration only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pri: bool,
}

/// One IRQ-domain route.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IrqRouteDesc {
    /// Stream/requester id.
    pub stream: u32,
    /// Device vector index.
    pub vector: u32,
    /// Target INTID.
    pub intid: u32,
    /// Optional domain-local IRQ sink unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irq_sink: Option<String>,
}

/// IRQ/MSI remap domain declaration (ITS/vGIC test double).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IrqDomainDesc {
    /// First INTID.
    #[serde(default)]
    pub intid_base: u32,
    /// Number of INTIDs.
    #[serde(default)]
    pub vectors: u32,
    /// ITS declaration only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub its: bool,
    /// vGIC declaration only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub vgic: bool,
    /// Routes.
    #[serde(default)]
    pub routes: Vec<IrqRouteDesc>,
}

fn default_security_worlds() -> [MemSecurity; 2] {
    [MemSecurity::NonSecure; 2]
}

/// Security-domain declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityDomainDesc {
    /// World presented on sides A/B.
    #[serde(default = "default_security_worlds")]
    pub worlds: [MemSecurity; 2],
}

/// PCIe function routing declaration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PcieFunctionDesc {
    /// TranslationDomain boundary used by this function.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<String>,
    /// IrqDomain boundary used by this function.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irq_domain: Option<String>,
    /// Stream/requester id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<u32>,
}

/// One external-domain address window declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalWindowDesc {
    /// Side that exposes the window.
    pub side: BoundarySideId,
    /// Window base in that side's domain.
    pub base: u64,
    /// Window size in bytes.
    pub size: u64,
    /// Target base in the external/peer domain.
    pub target_base: u64,
}

fn default_protocol_version() -> u32 {
    1
}

fn default_irq_kind() -> String {
    "level".into()
}

/// One external-to-local IRQ route declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalIrqDesc {
    /// Wire-visible IRQ id (unique, non-empty).
    pub id: String,
    /// Local IRQ line number on `sink`.
    pub line: u32,
    /// Local IRQ sink unit id in side A's domain.
    pub sink: String,
    /// Line kind: `level` (default) or `edge`.
    #[serde(default = "default_irq_kind")]
    pub kind: String,
}

/// External simulator domain declaration (`kind = "external_domain"`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalDomainDesc {
    /// Adapter kind: `qemu`, `systemc`, `rtl` or `test_double`.
    pub adapter: String,
    /// Optional transport endpoint (`unix:...`, `stdio`, `inproc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Declared protocol version.
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    /// Address windows exposed across the boundary.
    #[serde(default)]
    pub windows: Vec<ExternalWindowDesc>,
    /// Optional adapter command argv (direct exec, no shell).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// Host supervision timeout in milliseconds (default 5000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// External-to-local IRQ routes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub irqs: Vec<ExternalIrqDesc>,
}

/// One CXL HDM decoder window declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CxlHdmDesc {
    /// Side that exposes the decoder window.
    pub side: BoundarySideId,
    /// Window base in that side's domain.
    pub base: u64,
    /// Window size in bytes.
    pub size: u64,
    /// Target base in the peer domain.
    pub target_base: u64,
}

/// CXL boundary declaration (`kind = "cxl"`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CxlDesc {
    /// Declare CXL.io protocol.
    #[serde(default)]
    pub io: bool,
    /// Declare CXL.mem protocol.
    #[serde(default)]
    pub mem: bool,
    /// Declare CXL.cache protocol.
    #[serde(default)]
    pub cache: bool,
    /// HDM decoder windows (required when `mem` is declared).
    #[serde(default)]
    pub hdm: Vec<CxlHdmDesc>,
    /// IDE declaration only.
    #[serde(default)]
    pub ide: bool,
    /// TSP declaration only.
    #[serde(default)]
    pub tsp: bool,
}

/// One chiplet die-to-die link/window declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChipletLinkDesc {
    /// Side that exposes the link/window.
    pub side: BoundarySideId,
    /// Window base in that side's domain.
    pub base: u64,
    /// Window size in bytes.
    pub size: u64,
    /// Target base in the peer domain.
    pub target_base: u64,
}

/// Chiplet die-to-die boundary declaration (`kind = "chiplet"`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChipletDesc {
    /// Link protocol name (for example `ucie` or `generic`).
    pub protocol: String,
    /// Die-to-die link windows.
    #[serde(default)]
    pub links: Vec<ChipletLinkDesc>,
    /// Coherency declaration only.
    #[serde(default)]
    pub coherency: bool,
    /// Optional QoS declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos: Option<FabricQosDesc>,
}

/// One boundary-owned DMA port.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DmaPortDesc {
    /// Port id, unique across the platform.
    pub id: String,
    /// Requesting side.
    #[serde(default = "default_dma_requester_side")]
    pub requester_side: BoundarySideId,
    /// Target side.
    #[serde(default = "default_dma_target_side")]
    pub target_side: BoundarySideId,
    /// Stream/requester id used for translation.
    pub stream_id: u32,
    /// Target-side memory bus; omitted only when unambiguous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_bus: Option<String>,
    /// TranslationDomain boundary providing the IOVA mapping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<String>,
    /// Allow identity translation (no translation domain).
    #[serde(default, skip_serializing_if = "is_false")]
    pub identity: bool,
    /// Optional default QoS priority for transactions issued through this port
    /// (0 = default; higher wins under strict-priority arbitration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
}

fn default_dma_requester_side() -> BoundarySideId {
    BoundarySideId::B
}

fn default_dma_target_side() -> BoundarySideId {
    BoundarySideId::A
}

/// One side of a boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundarySideDesc {
    /// Domain id that hosts this side (`root` or a child id).
    pub domain: String,
    /// Domain-local view unit id; defaults to the boundary id for boundaries
    /// that own side views and is rejected for viewless boundaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// Domain-local memory bus id; defaults to the domain's only memory bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    /// Window base address in the side domain.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub window_base: u64,
    /// Window size in bytes.
    #[serde(
        default = "default_boundary_window_size",
        skip_serializing_if = "boundary_window_size_is_default"
    )]
    pub window_size: u64,
    /// IRQ line on this side's interrupt controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irq: Option<u32>,
    /// Domain-local unit that exposes an `IrqSink` on this side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irq_sink: Option<String>,
}

/// Authorization for a boundary side to issue power actions on a target
/// domain.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PowerGrantDesc {
    /// Requesting boundary id.
    pub boundary: String,
    /// Requesting side (`a` or `b`).
    pub side: BoundarySideId,
    /// Target domain id.
    pub target: String,
    /// Allowed power actions.
    #[serde(default)]
    pub actions: Vec<PowerAction>,
}
