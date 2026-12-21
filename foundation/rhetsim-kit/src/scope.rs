//! ExecutionScope runtime metadata and lifecycle (F1.4).
//!
//! A scope is created and owned by the Platform. It records the mode, the
//! domains it drives, its lifecycle state and the clock domain it is intended
//! to advance. F1.4 uses the clock as intent metadata while the generic
//! scheduler advances one shared virtual timeline.

use crate::execution::ExecutionScopeKind;
use crate::registry::DomainPath;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::sync::MutexExt;
use rhetsim_core::time::ClockDomain;
use rhetsim_core::unit::UnitId;
use std::sync::{Arc, Mutex};

/// Platform-allocated execution scope id.
pub type ScopeId = u32;

/// Who requested a local scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeOrigin {
    /// A domain declared `local`.
    Domain(DomainPath),
    /// A component/unit declared or inherited a local default.
    Component(UnitId),
}

impl ScopeOrigin {
    /// Stable label for listings.
    pub fn label(&self) -> String {
        match self {
            Self::Domain(path) => format!("domain:{}", path.as_str()),
            Self::Component(id) => format!("component:{}", id),
        }
    }
}

/// Lifecycle state of an execution scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionScopeState {
    /// Allocated but not running.
    #[default]
    Created,
    /// Executing its domains' units.
    Running,
    /// Execution paused; the shared clock may still advance.
    Paused,
    /// Terminal state; the domain is not destroyed.
    Stopped,
}

impl ExecutionScopeState {
    /// Stable name for logs and listings.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
        }
    }

    /// Only Running scopes execute units.
    pub const fn is_executing(self) -> bool {
        matches!(self, Self::Running)
    }

    /// Running or Paused scopes keep their clocks advancing.
    pub const fn is_clocked(self) -> bool {
        matches!(self, Self::Running | Self::Paused)
    }
}

/// One platform-owned execution scope.
///
/// Clones share the lifecycle state so the Platform, Scheduler and control
/// plane observe one authoritative [`ExecutionScopeState`].
#[derive(Debug)]
pub struct ExecutionScope {
    id: ScopeId,
    mode: ExecutionScopeKind,
    origin: ScopeOrigin,
    domains: Vec<DomainPath>,
    state: Arc<Mutex<ExecutionScopeState>>,
    clock: Option<ClockDomain>,
}

impl Clone for ExecutionScope {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            mode: self.mode,
            origin: self.origin.clone(),
            domains: self.domains.clone(),
            state: Arc::clone(&self.state),
            clock: self.clock,
        }
    }
}

impl PartialEq for ExecutionScope {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.mode == other.mode
            && self.origin == other.origin
            && self.domains == other.domains
            && self.state() == other.state()
            && self.clock == other.clock
    }
}

impl Eq for ExecutionScope {}

impl ExecutionScope {
    /// Create a scope in the `Created` state.
    pub fn new(id: ScopeId, mode: ExecutionScopeKind, origin: ScopeOrigin) -> Self {
        let clock = match mode {
            ExecutionScopeKind::Deterministic => Some(ClockDomain::Sim),
            ExecutionScopeKind::HostDriven => Some(ClockDomain::KvmHost),
            ExecutionScopeKind::FreeRunning => Some(ClockDomain::Inner),
        };
        Self {
            id,
            mode,
            origin,
            domains: Vec::new(),
            state: Arc::new(Mutex::new(ExecutionScopeState::Created)),
            clock,
        }
    }

    /// Scope id.
    pub fn id(&self) -> ScopeId {
        self.id
    }

    /// Execution mode.
    pub fn mode(&self) -> ExecutionScopeKind {
        self.mode
    }

    /// Who requested the scope.
    pub fn origin(&self) -> &ScopeOrigin {
        &self.origin
    }

    /// Domains driven by this scope, in canonical order.
    pub fn domains(&self) -> &[DomainPath] {
        &self.domains
    }

    /// Current lifecycle state.
    pub fn state(&self) -> ExecutionScopeState {
        *self.state.lock_or_recover()
    }

    /// Intended clock domain; F1.4 keeps this as metadata.
    pub fn clock(&self) -> Option<ClockDomain> {
        self.clock
    }

    /// Bind a domain, ignoring duplicates.
    pub fn bind_domain(&mut self, path: DomainPath) {
        if !self.domains.contains(&path) {
            self.domains.push(path);
        }
    }

    /// Whether the scope is currently executing.
    pub fn is_running(&self) -> bool {
        self.state() == ExecutionScopeState::Running
    }

    /// Created -> Running.
    pub fn start(&self) -> RhetResult<()> {
        self.transition(
            ExecutionScopeState::Running,
            &[ExecutionScopeState::Created],
        )
    }

    /// Stopped -> Running (power-on after a power cycle).
    ///
    /// `start` keeps its F1.4 semantics; only the platform PowerManager uses
    /// this transition to re-power a domain without recreating the scope.
    pub fn restart(&self) -> RhetResult<()> {
        self.transition(
            ExecutionScopeState::Running,
            &[ExecutionScopeState::Stopped],
        )
    }

    /// Running -> Paused.
    pub fn pause(&self) -> RhetResult<()> {
        self.transition(ExecutionScopeState::Paused, &[ExecutionScopeState::Running])
    }

    /// Paused -> Running.
    pub fn resume(&self) -> RhetResult<()> {
        self.transition(ExecutionScopeState::Running, &[ExecutionScopeState::Paused])
    }

    /// Any non-stopped state -> Stopped.
    pub fn stop(&self) -> RhetResult<()> {
        self.transition(
            ExecutionScopeState::Stopped,
            &[
                ExecutionScopeState::Created,
                ExecutionScopeState::Running,
                ExecutionScopeState::Paused,
            ],
        )
    }

    fn transition(
        &self,
        to: ExecutionScopeState,
        allowed: &[ExecutionScopeState],
    ) -> RhetResult<()> {
        let mut state = self.state.lock_or_recover();
        if !allowed.contains(&*state) {
            return Err(RhetError::InvalidState(format!(
                "scope {}: {} -> {}",
                self.id,
                state.name(),
                to.name()
            )));
        }
        *state = to;
        Ok(())
    }
}
