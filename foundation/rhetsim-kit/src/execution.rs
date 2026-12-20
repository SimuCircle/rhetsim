//! Execution binding metadata and resolved scope references.
//!
//! M2 carries the binding through the author and expanded manifests; the
//! Realizer allocates scope ids via `rhetsim-manifest`'s scope planner and
//! the runtime scheduler consumes them.

use crate::scope::ScopeId;
use serde::{Deserialize, Serialize};

/// A binding after inheritance and scope allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResolvedExecution {
    /// Effective binding.
    pub binding: ExecutionBinding,
    /// Effective execution scope, when the binding has one.
    pub scope: Option<ScopeId>,
    /// Effective scope mode.
    pub mode: Option<ExecutionScopeKind>,
}

/// How a component/domain binds to an execution scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionBinding {
    /// Use the parent domain's scope (default).
    #[default]
    Inherit,
    /// Create a local scope for the component/domain.
    Local(ExecutionScopeKind),
    /// No execution; driven synchronously by boundaries.
    Passive,
}

/// Execution scope modes from the frozen contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionScopeKind {
    /// Coordinator advances virtual time; canonical digest.
    Deterministic,
    /// Host thread advances; observed time.
    HostDriven,
    /// Local work clock; best-effort in v1.
    FreeRunning,
}

impl ExecutionScopeKind {
    /// Stable name used by CLI listings.
    pub fn name(self) -> &'static str {
        match self {
            Self::Deterministic => "deterministic",
            Self::HostDriven => "host_driven",
            Self::FreeRunning => "free_running",
        }
    }
}

impl ExecutionBinding {
    /// Resolve `Inherit` against the effective parent binding.
    pub fn inherit_from(self, parent: Self) -> Self {
        match self {
            Self::Inherit => parent,
            binding => binding,
        }
    }

    /// Resolve a unit binding: explicit unit value, then class default, then
    /// the domain's effective binding.
    pub fn resolve(domain: Self, unit: Option<Self>, class: Self) -> Self {
        match unit {
            Some(binding) => binding.inherit_from(domain),
            None if class != Self::Inherit => class.inherit_from(domain),
            None => domain,
        }
    }
}
