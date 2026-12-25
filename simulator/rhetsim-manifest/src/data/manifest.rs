//! Manifest / UnitDesc / BusDesc / BootDesc — 平台声明式描述

use crate::expanded::DomainTemplateDesc;
use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::{FidelityLevel, TimingKind};
pub use rhetsim_core::slot::SlotSpec;
use rhetsim_kit::ExecutionBinding;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    #[serde(default)]
    pub templates: Vec<UnitDesc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domain_templates: Vec<DomainTemplateDesc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slots: Vec<SlotSpec>,
    #[serde(default)]
    pub units: Vec<UnitDesc>,
    #[serde(default)]
    pub buses: Vec<BusDesc>,
    #[serde(default)]
    pub boot: BootDesc,
    /// Optional machine-profile data carried through flattening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<crate::profile::ProfileDesc>,
    /// Optional scenario metadata table carried by flat scenario files.
    /// Parsed by `rhetsim-control`'s `ScenarioProvider`; the manifest loader
    /// accepts and ignores it instead of rejecting the wrapper table.
    #[serde(default, skip_serializing)]
    pub scenario: Option<toml::Value>,
}

/// Requested model fidelity: a user-facing preset or an explicit level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FidelityRequest {
    /// Preset: functional (L0) model.
    Fast,
    /// Preset: loose (L2) model.
    Balanced,
    /// Preset: approximate (L3) model.
    Accurate,
    /// Explicit L0.
    Functional,
    /// Explicit L1.
    Analytical,
    /// Explicit L2.
    Loose,
    /// Explicit L3.
    Approximate,
    /// Explicit L4.
    CycleAccurate,
}

impl FidelityRequest {
    /// Concrete fidelity level selected by this request.
    pub fn level(self) -> FidelityLevel {
        match self {
            Self::Fast | Self::Functional => FidelityLevel::Functional,
            Self::Balanced | Self::Loose => FidelityLevel::Loose,
            Self::Accurate | Self::Approximate => FidelityLevel::Approximate,
            Self::Analytical => FidelityLevel::Analytical,
            Self::CycleAccurate => FidelityLevel::CycleAccurate,
        }
    }

    /// Whether this request is a user-facing preset rather than an explicit
    /// level. Presets degrade to the nearest supported level; explicit levels
    /// are strict.
    pub fn is_preset(self) -> bool {
        matches!(self, Self::Fast | Self::Balanced | Self::Accurate)
    }

    /// Stable name used in manifests, CLI flags and reports.
    pub fn name(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Accurate => "accurate",
            Self::Functional => "functional",
            Self::Analytical => "analytical",
            Self::Loose => "loose",
            Self::Approximate => "approximate",
            Self::CycleAccurate => "cycle_accurate",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitDesc {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub backend: BackendKind,
    #[serde(default)]
    pub timing: TimingKind,
    /// Requested model fidelity; `None` uses the component's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fidelity: Option<FidelityRequest>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub config: serde_json::Value,
    #[serde(default)]
    pub sub_units: Vec<UnitDesc>,
    #[serde(default)]
    pub count: Option<CountSpec>,
    /// Optional execution binding override (M2 carries metadata only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<ExecutionBinding>,
    #[serde(default)]
    pub depends_on: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum CountSpec {
    Fixed(u32),
    Range { from: u32, to: u32 },
}

/// Declarative bus description.
///
/// `Mem`, `Irq` and `Sync` are wired by the Realizer. `Data`, `Reset`,
/// `Power` and `Interconnect` are experimental/unimplemented declaration-only
/// schema variants: validation records them, but the runtime builds no data
/// path for them yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BusDesc {
    /// Memory bus (wired into `MemBus`).
    Mem {
        id: String,
        #[serde(default)]
        overlap: bool,
        initiators: Vec<String>,
        targets: Vec<MemTargetDesc>,
    },
    /// IRQ route bus (wired into `IrqRouter`).
    Irq {
        id: String,
        connections: Vec<IrqConnectionDesc>,
    },
    /// Experimental data-stream bus declaration (unimplemented runtime path).
    Data {
        id: String,
        producers: Vec<String>,
        consumers: Vec<String>,
    },
    /// Timing-sync bus (wired into `SyncBus`).
    Sync {
        id: String,
        participants: Vec<String>,
        #[serde(default = "default_quantum")]
        time_quantum_ns: u64,
    },
    /// Experimental reset-bus declaration (unimplemented runtime path).
    Reset {
        id: String,
        connections: Vec<ResetConnectionDesc>,
    },
    /// Experimental power-bus declaration (unimplemented runtime path).
    Power {
        id: String,
        connections: Vec<PowerConnectionDesc>,
    },
    /// Experimental interconnect-bus declaration (unimplemented runtime path).
    Interconnect {
        id: String,
        addr_mode: String,
        nodes: Vec<String>,
    },
}

impl BusDesc {
    pub fn id(&self) -> &str {
        match self {
            BusDesc::Mem { id, .. }
            | BusDesc::Irq { id, .. }
            | BusDesc::Data { id, .. }
            | BusDesc::Sync { id, .. }
            | BusDesc::Reset { id, .. }
            | BusDesc::Power { id, .. }
            | BusDesc::Interconnect { id, .. } => id,
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self {
            BusDesc::Mem { .. } => "mem",
            BusDesc::Irq { .. } => "irq",
            BusDesc::Data { .. } => "data",
            BusDesc::Sync { .. } => "sync",
            BusDesc::Reset { .. } => "reset",
            BusDesc::Power { .. } => "power",
            BusDesc::Interconnect { .. } => "interconnect",
        }
    }
}

fn default_quantum() -> u64 {
    1_000_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemTargetDesc {
    pub unit: String,
    pub base: u64,
    pub size: Option<u64>,
    pub visible_to: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IrqConnectionDesc {
    /// Source unit id.
    pub from: String,
    /// Sink unit id (an interrupt controller).
    pub to: String,
    /// Source port name; defaults to the source's first `irq_source_descs` entry.
    #[serde(default)]
    pub port: Option<String>,
    /// Sink line number. Required to wire the connection.
    #[serde(default)]
    pub irq: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResetConnectionDesc {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PowerConnectionDesc {
    pub controller: String,
    pub target: String,
    pub domain: String,
}

pub use rhetsim_core::boot::{
    AssetKind, BootAssetRef, BootContext, BootDesc, BootRoute, ExtraAssetDesc, LoadedBootAsset,
    MemoryDesc,
};
