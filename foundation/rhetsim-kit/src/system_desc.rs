//! System description contract (device tree / ACPI).
//!
//! The platform owns the generic containers (FDT/ACPI serialization, root and
//! chosen nodes, memory placement) while components contribute architecture
//! and device content through [`SystemDescriber`]. The context exposes only
//! generic unit metadata (ids, roles, config, address windows, IRQ lines and
//! board parameters); no concrete `Unit` type is visible here.

use crate::class::ComponentRole;
use rhetsim_core::error::{RhetError, RhetResult};

/// Formats a component can contribute to a generated system description.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct SystemDescFormats(u32);

impl SystemDescFormats {
    /// No format.
    pub const NONE: Self = Self(0);
    /// Flattened device tree (DTB).
    pub const DTB: Self = Self(1 << 0);
    /// ACPI tables.
    pub const ACPI: Self = Self(1 << 1);

    /// Raw bit mask.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Combined formats.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// True when every bit of `other` is present.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// True when no format is selected.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// One system description format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemDescFormat {
    /// Flattened device tree.
    Dtb,
    /// ACPI tables.
    Acpi,
}

impl SystemDescFormat {
    /// Stable format name for diagnostics and descriptors.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Dtb => "dtb",
            Self::Acpi => "acpi",
        }
    }

    /// Format bit for this format.
    pub const fn formats(self) -> SystemDescFormats {
        match self {
            Self::Dtb => SystemDescFormats::DTB,
            Self::Acpi => SystemDescFormats::ACPI,
        }
    }
}

/// Encoding of one interrupt specifier in a device-tree `interrupts` /
/// `interrupt-map` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptSpecEncoding {
    /// One cell carrying the raw line/INTID number (for example PLIC).
    #[default]
    Linear,
    /// Three cells `[type, number, flags]` for ARM GICv3: SPI type 0 with
    /// INTIDs from 32, PPI type 1 from 16, SGI type 2, level-high flag 4.
    ArmGicV3,
}

impl InterruptSpecEncoding {
    /// Number of cells in a parent interrupt specifier.
    pub const fn cells(self) -> u32 {
        match self {
            Self::Linear => 1,
            Self::ArmGicV3 => 3,
        }
    }

    /// Encode a controller line/INTID as the parent interrupt specifier.
    pub fn encode(self, irq: u32) -> Vec<u32> {
        match self {
            Self::Linear => vec![irq],
            Self::ArmGicV3 => {
                let (kind, number) = if irq >= 32 {
                    (0, irq - 32)
                } else if irq >= 16 {
                    (1, irq - 16)
                } else {
                    (2, irq)
                };
                vec![kind, number, 4]
            }
        }
    }
}

/// Declarative description capabilities of a component class.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SystemDescriptionBehavior {
    /// Formats the component can contribute.
    #[serde(default)]
    pub formats: Vec<SystemDescFormat>,
    /// Interrupt specifier encoding when this class is an interrupt
    /// controller referenced by other DT nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt_spec: Option<InterruptSpecEncoding>,
}

/// Boot-flow requirement for a generated system description format.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SystemDescriptionRequirement {
    /// Format the boot core expects to be generated.
    pub format: SystemDescFormat,
}

/// Symbolic phandle reference resolved by the platform container.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PhandleRef {
    /// The primary node contributed by `unit_id`.
    Unit(String),
    /// A named child node contributed by `unit_id` (for example its
    /// `interrupt-controller` node).
    Node {
        /// Owning unit id.
        unit: String,
        /// Child node name.
        name: String,
    },
}

impl PhandleRef {
    /// Reference the primary node of a unit.
    pub fn unit(unit: impl Into<String>) -> Self {
        Self::Unit(unit.into())
    }

    /// Reference a named child node of a unit.
    pub fn node(unit: impl Into<String>, name: impl Into<String>) -> Self {
        Self::Node {
            unit: unit.into(),
            name: name.into(),
        }
    }
}

/// One 32-bit cell that may reference a phandle symbolically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellValue {
    /// Plain numeric cell.
    Cell(u32),
    /// Symbolic phandle reference.
    Phandle(PhandleRef),
}

/// One device-tree property value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropValue {
    /// Empty (boolean) property.
    Empty,
    /// Big-endian 32-bit cells.
    Cells(Vec<u32>),
    /// Cells mixing plain values and symbolic phandle references.
    CellRefs(Vec<CellValue>),
    /// Single string.
    String(String),
    /// String list.
    Strings(Vec<String>),
    /// Raw bytes.
    Bytes(Vec<u8>),
}

impl PropValue {
    /// Empty property.
    pub fn empty() -> Self {
        Self::Empty
    }

    /// Numeric cells.
    pub fn cells(values: &[u32]) -> Self {
        Self::Cells(values.to_vec())
    }

    /// Cells with symbolic references.
    pub fn cell_refs(values: Vec<CellValue>) -> Self {
        Self::CellRefs(values)
    }

    /// Single string.
    pub fn string(value: impl Into<String>) -> Self {
        Self::String(value.into())
    }

    /// String list.
    pub fn strings(values: &[&str]) -> Self {
        Self::Strings(values.iter().map(|value| (*value).to_string()).collect())
    }

    /// Raw bytes.
    pub fn bytes(value: Vec<u8>) -> Self {
        Self::Bytes(value)
    }
}

/// Memory window of one unit (from the domain memory bus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemDescWindow {
    /// Window base address.
    pub base: u64,
    /// Window size in bytes, when declared by the bus target.
    pub size: Option<u64>,
}

/// One IRQ line routed from a unit to an interrupt controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemDescIrq {
    /// Interrupt controller line/INTID.
    pub irq: u32,
    /// Interrupt controller unit id routing this line, when known.
    pub parent: Option<String>,
}

/// Generic view of one unit for system description.
#[derive(Debug, Clone)]
pub struct SystemDescUnit {
    /// Domain-local unit id.
    pub id: String,
    /// Catalog roles declared for the unit's class.
    pub roles: Vec<ComponentRole>,
    /// Raw manifest configuration object.
    pub config: serde_json::Value,
    /// Memory-bus target window, when the unit is addressable.
    pub window: Option<SystemDescWindow>,
    /// Primary IRQ line connected to this unit, when routed.
    pub irq: Option<u32>,
    /// Interrupt controller unit id routing this unit's IRQ, when known.
    pub irq_parent: Option<String>,
    /// All explicitly routed IRQ lines for this unit, in declaration order.
    pub irqs: Vec<SystemDescIrq>,
    /// Declared interrupt specifier encoding for controller units.
    pub interrupt_spec: Option<InterruptSpecEncoding>,
    /// Hart index for machine-core units (executable boot cores).
    pub hart_index: Option<usize>,
}

impl SystemDescUnit {
    /// Whether the unit's class declares `role`.
    pub fn has_role(&self, role: ComponentRole) -> bool {
        self.roles.contains(&role)
    }

    /// Explicitly routed IRQ lines, falling back to the primary
    /// `irq`/`irq_parent` pair when no list was populated.
    pub fn irq_lines(&self) -> Vec<SystemDescIrq> {
        if !self.irqs.is_empty() {
            return self.irqs.clone();
        }
        self.irq
            .map(|irq| {
                vec![SystemDescIrq {
                    irq,
                    parent: self.irq_parent.clone(),
                }]
            })
            .unwrap_or_default()
    }
}

/// Board-level parameters provided by the platform.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemDescBoard<'a> {
    /// Board model string (for example `rhetsim,riscv-virt`).
    pub model: Option<&'a str>,
}

/// Context passed to each [`SystemDescriber::describe`] call.
#[derive(Debug, Clone, Copy)]
pub struct SystemDescCtx<'a> {
    /// Every unit in the described domain, in declaration order.
    pub units: &'a [SystemDescUnit],
    /// Board-level parameters.
    pub board: SystemDescBoard<'a>,
}

impl<'a> SystemDescCtx<'a> {
    /// Find a unit by its domain-local id.
    pub fn unit(&self, id: &str) -> Option<&SystemDescUnit> {
        self.units.iter().find(|unit| unit.id == id)
    }

    /// Machine-core units ordered by hart index.
    pub fn harts(&self) -> Vec<&SystemDescUnit> {
        let mut harts: Vec<&SystemDescUnit> = self
            .units
            .iter()
            .filter(|unit| unit.hart_index.is_some())
            .collect();
        harts.sort_by_key(|unit| unit.hart_index.unwrap_or(usize::MAX));
        harts
    }

    /// Units declaring `role`, in declaration order.
    pub fn units_with_role(&self, role: ComponentRole) -> Vec<&SystemDescUnit> {
        self.units
            .iter()
            .filter(|unit| unit.has_role(role))
            .collect()
    }

    /// Interrupt specifier encoding declared by a provider unit.
    pub fn interrupt_spec_for(&self, provider_id: &str) -> InterruptSpecEncoding {
        self.unit(provider_id)
            .and_then(|unit| unit.interrupt_spec)
            .unwrap_or_default()
    }

    /// Primary interrupt controller unit: the first `IrqProvider` that
    /// declares an interrupt specifier encoding (for example GICv3), then the
    /// first `IrqProvider` that is not a `TimerSource` (PLIC), falling back
    /// to the first `IrqProvider`.
    pub fn primary_irq_provider(&self) -> Option<&SystemDescUnit> {
        self.units
            .iter()
            .find(|unit| unit.has_role(ComponentRole::IrqProvider) && unit.interrupt_spec.is_some())
            .or_else(|| {
                self.units.iter().find(|unit| {
                    unit.has_role(ComponentRole::IrqProvider)
                        && !unit.has_role(ComponentRole::TimerSource)
                })
            })
            .or_else(|| {
                self.units
                    .iter()
                    .find(|unit| unit.has_role(ComponentRole::IrqProvider))
            })
    }
}

/// Emit standard interrupt properties for `irqs` using `spec_for` to resolve
/// each line's parent encoding.
///
/// When every IRQ shares one parent (or none), `interrupt-parent` +
/// `interrupts` are emitted with concatenated specifiers. Mixed parents use
/// `interrupts-extended`.
pub fn set_interrupt_properties_with(
    out: &mut dyn SystemDescSink,
    path: &str,
    irqs: &[SystemDescIrq],
    spec_for: &dyn Fn(Option<&str>) -> InterruptSpecEncoding,
) -> RhetResult<()> {
    if irqs.is_empty() {
        return Ok(());
    }
    let first_parent = irqs[0].parent.as_deref();
    if irqs
        .iter()
        .all(|line| line.parent.as_deref() == first_parent)
    {
        if let Some(parent) = first_parent {
            out.set_property(
                path,
                "interrupt-parent",
                PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit(
                    parent.to_string(),
                ))]),
            )?;
        }
        let mut cells = Vec::new();
        for line in irqs {
            let spec = spec_for(line.parent.as_deref());
            cells.extend(spec.encode(line.irq));
        }
        out.set_property(path, "interrupts", PropValue::cells(&cells))?;
    } else {
        let mut cells = Vec::new();
        for line in irqs {
            if let Some(parent) = line.parent.as_deref() {
                cells.push(CellValue::Phandle(PhandleRef::unit(parent.to_string())));
                for cell in spec_for(Some(parent)).encode(line.irq) {
                    cells.push(CellValue::Cell(cell));
                }
            }
        }
        if !cells.is_empty() {
            out.set_property(path, "interrupts-extended", PropValue::cell_refs(cells))?;
        }
    }
    Ok(())
}

/// Emit interrupt properties using the parent provider encodings in `ctx`.
pub fn set_interrupt_properties(
    out: &mut dyn SystemDescSink,
    path: &str,
    irqs: &[SystemDescIrq],
    ctx: &SystemDescCtx<'_>,
    spec_override: Option<InterruptSpecEncoding>,
) -> RhetResult<()> {
    set_interrupt_properties_with(out, path, irqs, &|parent| {
        spec_override.unwrap_or_else(|| {
            parent
                .map(|id| ctx.interrupt_spec_for(id))
                .unwrap_or_default()
        })
    })
}

/// Sink receiving component contributions.
pub trait SystemDescSink {
    /// Create a node at `path` (for example `/soc/serial@10000000`),
    /// creating missing ancestors as needed.
    fn add_node(&mut self, path: &str) -> RhetResult<()>;

    /// Set a property on an existing node.
    fn set_property(&mut self, path: &str, name: &str, value: PropValue) -> RhetResult<()>;

    /// Add one ACPI table. The platform container owns RSDP/XSDT and checksum
    /// assembly.
    fn add_acpi_table(&mut self, signature: [u8; 4], table: Vec<u8>) -> RhetResult<()>;

    /// Bind the primary device-tree node path contributed for `unit_id`.
    ///
    /// Overlay sinks use this to resolve symbolic phandle references to
    /// existing nodes without knowing component kinds.
    fn bind_unit(&mut self, _unit_id: &str, _path: &str) {}

    /// Bind a named child device-tree node path contributed for `unit_id`.
    fn bind_node(&mut self, _unit_id: &str, _name: &str, _path: &str) {}
}

/// Component-side system description contributor.
pub trait SystemDescriber: Send {
    /// Formats this describer produces.
    fn supported_formats(&self) -> SystemDescFormats;

    /// Contribute nodes/properties/tables through `out`.
    fn describe(&mut self, ctx: &SystemDescCtx<'_>, out: &mut dyn SystemDescSink)
        -> RhetResult<()>;
}

/// Factory that builds a describer for one unit.
pub type SystemDescriberFactory =
    std::sync::Arc<dyn Fn(&SystemDescUnit) -> RhetResult<Box<dyn SystemDescriber>> + Send + Sync>;

/// Helper returning a standard unsupported-format error.
pub fn unsupported_format(format: &str) -> RhetError {
    RhetError::InvalidConfig(format!(
        "system description format '{format}' is not supported"
    ))
}
