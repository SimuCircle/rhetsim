//! Pure slot declaration value contracts shared by manifest schema and the
//! hotplug runtime controller.

fn is_false(value: &bool) -> bool {
    !*value
}

/// PCIe-style bus/device/function address of a slot endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct SlotBdf {
    /// Bus number.
    pub bus: u8,
    /// Device number (0..=31).
    pub device: u8,
    /// Function number (0..=7).
    pub function: u8,
}

/// Fixed MMIO window of a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct SlotWindow {
    /// Window base address.
    pub base: u64,
    /// Window size in bytes (must be non-zero).
    pub size: u64,
}

/// Slot power state declared/observed in slot schemas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum SlotPowerState {
    /// Power is off.
    #[default]
    Off,
    /// Power is on.
    On,
}

impl SlotPowerState {
    /// Stable lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }
}

/// Manifest declaration of one predeclared hotplug slot.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct SlotSpec {
    /// Stable slot id (for example `pcie0/slot0`).
    pub id: String,
    /// Template id this slot is allowed to instantiate.
    pub template: String,
    /// Domain that owns the slot's bus/IRQ resources (default: root domain).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub domain: Option<String>,
    /// Fixed BDF resource.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub bdf: Option<SlotBdf>,
    /// Fixed INTx line.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub intx: Option<u32>,
    /// Fixed MMIO window.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub window: Option<SlotWindow>,
    /// Whether a child is present at platform realization.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "is_false"))]
    pub initial_presence: bool,
    /// Initial power state when present.
    #[cfg_attr(feature = "serde", serde(default))]
    pub initial_power: SlotPowerState,
    /// Whether guest-initiated power/attention requests are allowed.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "is_false"))]
    pub guest_requests: bool,
    /// Per-slot quiesce timeout in platform steps (controller default when None).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub quiesce_timeout_steps: Option<u32>,
}

impl SlotSpec {
    /// Domain that owns the slot's bus/IRQ resources.
    ///
    /// An omitted `domain` means the root domain.
    pub fn effective_domain(&self) -> &str {
        self.domain.as_deref().unwrap_or("root")
    }

    /// Effective quiesce timeout, falling back to the controller default.
    pub fn effective_quiesce_timeout(&self, fallback: u64) -> u64 {
        self.quiesce_timeout_steps
            .map(u64::from)
            .unwrap_or(fallback)
            .max(1)
    }
}
