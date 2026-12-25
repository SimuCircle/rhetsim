use super::*;

/// Realized domain reported by a runtime.
#[derive(Clone, Debug, Serialize)]
pub struct DomainSummary {
    /// Domain path.
    pub path: String,
    /// Units directly owned by the domain.
    pub units: usize,
}

/// Execution scope reported by a runtime.
#[derive(Clone, Debug, Serialize)]
pub struct ScopeSummary {
    /// Scope id.
    pub id: u32,
    /// Execution mode.
    pub mode: String,
    /// Units in the scope.
    pub units: usize,
    /// Executable units in the scope.
    pub exec_units: usize,
}

/// Snapshot of the attached runtime for `list`/`status`.
#[derive(Clone, Debug, Default, Serialize)]
pub struct RuntimeSummary {
    /// Realized domains.
    pub domains: Vec<DomainSummary>,
    /// Total units across domains.
    pub units: usize,
    /// Executable units.
    pub executable_units: usize,
    /// Execution scopes.
    pub scopes: Vec<ScopeSummary>,
    /// Boundary count.
    pub boundaries: usize,
}

/// Runtime attached to a Session.
///
/// The real implementation wraps the realized platform and scheduler; tests
/// use a mock. The entry crate creates and attaches it.
pub trait SessionRuntime {
    /// Start/resume execution scopes.
    fn start(&mut self) -> OrchestrationResult<()>;
    /// Stop/pause execution scopes.
    fn stop(&mut self) -> OrchestrationResult<()>;
    /// Execute one budget and return the elapsed simulated time.
    fn step(&mut self, budget_ns: u64) -> OrchestrationResult<u64>;
    /// Current simulated time.
    fn now_ns(&self) -> u64;
    /// Whether a guest reset was requested.
    fn reset_requested(&mut self) -> bool;
    /// Describe the realized platform for control queries.
    fn summary(&self) -> Option<RuntimeSummary> {
        None
    }
    /// Snapshot per-component metrics for evidence/control queries.
    fn metrics_snapshot(&self) -> Option<MetricsBundle> {
        None
    }
    /// Snapshot checker mode, violations and summary for evidence.
    fn checker_snapshot(&self) -> Option<CheckerBundle> {
        None
    }
    /// Boundary evidence records (external adapter metadata/counters).
    fn boundary_evidence(&self) -> Option<Value> {
        None
    }
    /// Submit one mutating hotplug request.
    fn hotplug_submit(&mut self, _request: SlotRequest) -> OrchestrationResult<SlotSubmit> {
        Err(OrchestrationError::invalid_state(
            "hotplug is not available in this session",
        ))
    }
    /// Advance pending hotplug operations by one platform step.
    fn hotplug_step(&mut self) -> Vec<SlotCompletion> {
        Vec::new()
    }
    /// Snapshot declared slots.
    fn hotplug_snapshot(&self) -> Option<HotplugSnapshot> {
        None
    }
    /// Finalize platform hooks before the runtime is released.
    fn finish(&mut self) -> OrchestrationResult<()> {
        Ok(())
    }
    /// Pending guest exit request (poweroff/failure/reset), if any.
    fn take_exit_request(&mut self) -> Option<ExitRequest> {
        None
    }
    /// Request a graceful guest poweroff; returns whether a request was
    /// delivered to the guest (false means the caller must force stop).
    fn request_guest_poweroff(&mut self) -> OrchestrationResult<bool> {
        Ok(false)
    }
    /// Real-time live unit counts by component kind, when available.
    fn live_unit_kinds(&self) -> Option<BTreeMap<String, usize>> {
        None
    }
}
