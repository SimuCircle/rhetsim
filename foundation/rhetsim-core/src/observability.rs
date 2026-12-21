//! Observability interfaces: PMU, RAS and error injection (A6 O1).
//!
//! These are deliberately **interface + deterministic test double** v1
//! facilities, marked `◐` in the coverage matrix. They are not complete
//! hardware models: no performance-counter event scheduling, no AER/ECC
//! recovery state machines, and no fault-injection wiring into a vendor IP
//! block. Components and future hardware models implement the traits; tests
//! and tools use the provided test doubles, which feed the existing metrics
//! and checker/violation faces.

use crate::checker::{Checker, Violation};
use crate::error::{RhetError, RhetResult};
use crate::mem::{MemAccessKind, MemAccessSize};
use crate::metrics::{MetricDesc, MetricSample, MetricsSource};
use crate::sync::MutexExt;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Partial support marker used by the coverage matrix.
pub const SUPPORT_PARTIAL_MARKER: &str = "◐";
/// Support note for the PMU interface/test double.
pub const PMU_SUPPORT_NOTE: &str =
    "interface + deterministic test double only; not a full hardware PMU model";
/// Support note for the RAS interface/test double.
pub const RAS_SUPPORT_NOTE: &str =
    "interface + deterministic test double only; not a full RAS hardware model";
/// Support note for the error-injection interface/test double.
pub const ERROR_INJECTION_SUPPORT_NOTE: &str =
    "interface + deterministic test double only; not a hardware fault injector";

/// Maturity of an observability capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservabilitySupport {
    /// Full implementation.
    Full,
    /// Interface/declaration/test double only (`◐`).
    Partial,
}

impl ObservabilitySupport {
    /// Stable marker used in coverage/status output.
    pub const fn marker(self) -> &'static str {
        match self {
            Self::Full => "✅",
            Self::Partial => SUPPORT_PARTIAL_MARKER,
        }
    }

    /// Stable support name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Partial => "partial",
        }
    }
}

/// One declared observability capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObservabilityDeclaration {
    /// Capability name (`PMU`, `RAS`, `error_injection`).
    pub name: &'static str,
    /// Support maturity.
    pub support: ObservabilitySupport,
    /// Coverage marker (`◐` for partial).
    pub marker: &'static str,
    /// Human-readable scope/limitation note.
    pub note: &'static str,
}

/// Declarations for the A6 O1 observability interfaces.
pub const OBSERVABILITY_DECLARATIONS: &[ObservabilityDeclaration] = &[
    ObservabilityDeclaration {
        name: "PMU",
        support: ObservabilitySupport::Partial,
        marker: SUPPORT_PARTIAL_MARKER,
        note: PMU_SUPPORT_NOTE,
    },
    ObservabilityDeclaration {
        name: "RAS",
        support: ObservabilitySupport::Partial,
        marker: SUPPORT_PARTIAL_MARKER,
        note: RAS_SUPPORT_NOTE,
    },
    ObservabilityDeclaration {
        name: "error_injection",
        support: ObservabilitySupport::Partial,
        marker: SUPPORT_PARTIAL_MARKER,
        note: ERROR_INJECTION_SUPPORT_NOTE,
    },
];

/// All observability declarations, in stable order.
pub fn observability_declarations() -> &'static [ObservabilityDeclaration] {
    OBSERVABILITY_DECLARATIONS
}

/// One PMU event mapped onto the shared metric contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PmuEventDesc {
    /// Architectural/implementation event code.
    pub code: u32,
    /// Metric descriptor exposed on the shared metrics face.
    pub metric: MetricDesc,
}

impl PmuEventDesc {
    /// Create a PMU event descriptor.
    pub fn new(code: u32, metric: MetricDesc) -> Self {
        Self { code, metric }
    }
}

/// Performance-monitoring-unit interface (◐ v1: interface + test double).
pub trait Pmu: Send + Sync {
    /// Declared PMU events.
    fn events(&self) -> &[PmuEventDesc];
    /// Enable counting for `code`.
    fn enable(&self, code: u32) -> RhetResult<()>;
    /// Disable counting for `code`.
    fn disable(&self, code: u32) -> RhetResult<()>;
    /// Record `delta` increments for `code` (ignored while disabled).
    fn record(&self, code: u32, delta: u64) -> RhetResult<()>;
    /// Sample enabled PMU events on the shared metric shape.
    fn sample(&self) -> Vec<MetricSample>;
    /// Reset counters to zero.
    fn reset(&self);
}

/// Deterministic PMU test double. All declared events start enabled.
#[derive(Debug)]
pub struct TestPmu {
    events: Vec<PmuEventDesc>,
    metrics: Vec<MetricDesc>,
    enabled: Mutex<BTreeMap<u32, bool>>,
    counts: Mutex<BTreeMap<u32, u64>>,
}

impl TestPmu {
    /// Create a test PMU with `events`. All events start enabled at count 0.
    pub fn new(events: Vec<PmuEventDesc>) -> Self {
        let metrics = events.iter().map(|event| event.metric).collect();
        let enabled = events.iter().map(|event| (event.code, true)).collect();
        Self {
            events,
            metrics,
            enabled: Mutex::new(enabled),
            counts: Mutex::new(BTreeMap::new()),
        }
    }

    /// A PMU with two deterministic example counters (`cycles` / `instret`).
    pub fn default_counters() -> Self {
        Self::new(vec![
            PmuEventDesc::new(
                0,
                MetricDesc {
                    name: "cycles",
                    unit: crate::metrics::MetricUnit::Count,
                    kind: crate::metrics::MetricKind::Counter,
                    invariant: true,
                    description: "test PMU cycle counter",
                },
            ),
            PmuEventDesc::new(
                1,
                MetricDesc {
                    name: "instret",
                    unit: crate::metrics::MetricUnit::Count,
                    kind: crate::metrics::MetricKind::Counter,
                    invariant: true,
                    description: "test PMU retired-instruction counter",
                },
            ),
        ])
    }

    fn known(&self, code: u32) -> RhetResult<()> {
        if self.events.iter().any(|event| event.code == code) {
            Ok(())
        } else {
            Err(RhetError::InvalidConfig(format!(
                "unknown PMU event code {code}"
            )))
        }
    }

    /// Current counter value for `code` (test/diagnostic helper).
    pub fn counter(&self, code: u32) -> Option<u64> {
        self.counts.lock_or_recover().get(&code).copied()
    }

    /// Whether `code` is currently enabled.
    pub fn is_enabled(&self, code: u32) -> Option<bool> {
        self.enabled.lock_or_recover().get(&code).copied()
    }
}

impl Default for TestPmu {
    fn default() -> Self {
        Self::default_counters()
    }
}

impl Pmu for TestPmu {
    fn events(&self) -> &[PmuEventDesc] {
        &self.events
    }

    fn enable(&self, code: u32) -> RhetResult<()> {
        self.known(code)?;
        self.enabled.lock_or_recover().insert(code, true);
        Ok(())
    }

    fn disable(&self, code: u32) -> RhetResult<()> {
        self.known(code)?;
        self.enabled.lock_or_recover().insert(code, false);
        Ok(())
    }

    fn record(&self, code: u32, delta: u64) -> RhetResult<()> {
        self.known(code)?;
        let enabled = self
            .enabled
            .lock_or_recover()
            .get(&code)
            .copied()
            .unwrap_or(false);
        if enabled {
            let mut counts = self.counts.lock_or_recover();
            let count = counts.entry(code).or_default();
            *count = count.saturating_add(delta);
        }
        Ok(())
    }

    fn sample(&self) -> Vec<MetricSample> {
        let enabled = self.enabled.lock_or_recover();
        let counts = self.counts.lock_or_recover();
        self.events
            .iter()
            .filter(|event| enabled.get(&event.code).copied().unwrap_or(false))
            .map(|event| MetricSample {
                name: event.metric.name,
                value: counts.get(&event.code).copied().unwrap_or(0),
            })
            .collect()
    }

    fn reset(&self) {
        self.counts.lock_or_recover().clear();
    }
}

impl MetricsSource for TestPmu {
    fn metric_descs(&self) -> &[MetricDesc] {
        &self.metrics
    }

    fn sample_metrics(&self) -> Vec<MetricSample> {
        Pmu::sample(self)
    }
}

/// RAS event severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RasSeverity {
    /// Corrected error.
    Corrected,
    /// Uncorrected error.
    Uncorrected,
    /// Fatal error.
    Fatal,
}

impl RasSeverity {
    /// Stable severity name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Corrected => "corrected",
            Self::Uncorrected => "uncorrected",
            Self::Fatal => "fatal",
        }
    }
}

/// One RAS event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasEvent {
    /// Reporting component/domain source.
    pub source: String,
    /// Stable event kind (for example `ecc_uncorrected` or `pcie_aer`).
    pub kind: &'static str,
    /// Severity.
    pub severity: RasSeverity,
    /// Optional faulting address.
    pub address: Option<u64>,
    /// Human-readable detail.
    pub detail: String,
}

impl RasEvent {
    /// Create a RAS event without an address.
    pub fn new(
        source: impl Into<String>,
        kind: &'static str,
        severity: RasSeverity,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            source: source.into(),
            kind,
            severity,
            address: None,
            detail: detail.into(),
        }
    }
}

/// RAS reporting interface (◐ v1: interface + test double).
pub trait Ras: Send + Sync {
    /// Record one RAS event.
    fn report(&self, event: RasEvent) -> RhetResult<()>;
    /// Recorded RAS events in insertion order.
    fn events(&self) -> Vec<RasEvent>;
    /// Drop all recorded events.
    fn clear(&self);
}

/// Deterministic RAS test double.
#[derive(Debug, Default)]
pub struct TestRas {
    events: Mutex<Vec<RasEvent>>,
}

impl TestRas {
    /// Create an empty RAS test double.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of recorded RAS events.
    pub fn count(&self) -> usize {
        self.events.lock_or_recover().len()
    }
}

impl Ras for TestRas {
    fn report(&self, event: RasEvent) -> RhetResult<()> {
        self.events.lock_or_recover().push(event);
        Ok(())
    }

    fn events(&self) -> Vec<RasEvent> {
        self.events.lock_or_recover().clone()
    }

    fn clear(&self) {
        self.events.lock_or_recover().clear();
    }
}

/// One injected error request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorInjection {
    /// Target unit/domain id.
    pub target: String,
    /// Stable error/violation kind (also used as the checker rule).
    pub kind: &'static str,
    /// Severity/classification.
    pub severity: RasSeverity,
    /// Faulting address.
    pub address: u64,
    /// Access width for checker integration.
    pub size: MemAccessSize,
    /// Access kind for checker integration.
    pub access: MemAccessKind,
    /// Initiator id for checker integration.
    pub initiator: u32,
    /// Repetition count (0 records the request but emits no violations).
    pub count: u32,
    /// Human-readable detail.
    pub detail: String,
}

impl ErrorInjection {
    /// Create a single uncorrected read injection.
    pub fn new(target: impl Into<String>, kind: &'static str, address: u64) -> Self {
        Self {
            target: target.into(),
            kind,
            severity: RasSeverity::Uncorrected,
            address,
            size: MemAccessSize::U32,
            access: MemAccessKind::Read,
            initiator: 0,
            count: 1,
            detail: String::new(),
        }
    }
}

/// Error-injection interface (◐ v1: interface + test double).
pub trait ErrorInjector: Send + Sync {
    /// Inject one error request.
    fn inject(&self, injection: ErrorInjection) -> RhetResult<()>;
    /// Recorded injections in insertion order.
    fn injections(&self) -> Vec<ErrorInjection>;
    /// Drop all recorded injections.
    fn clear(&self);
}

/// Deterministic error-injection test double.
///
/// Records each request, optionally reports a RAS event, and optionally feeds
/// `count` violations into the shared [`Checker`] face. In `Fail` checker mode
/// the first violation is returned as an error.
#[derive(Clone, Default)]
pub struct TestErrorInjector {
    log: Arc<Mutex<Vec<ErrorInjection>>>,
    ras: Option<Arc<dyn Ras>>,
    checker: Option<Arc<dyn Checker>>,
}

impl TestErrorInjector {
    /// Create an injector with no RAS/checker sinks.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach a RAS sink.
    pub fn with_ras(ras: Arc<dyn Ras>) -> Self {
        Self {
            ras: Some(ras),
            ..Self::default()
        }
    }

    /// Attach a checker sink.
    pub fn with_checker(checker: Arc<dyn Checker>) -> Self {
        Self {
            checker: Some(checker),
            ..Self::default()
        }
    }

    /// Attach both a checker and a RAS sink.
    pub fn with_checker_and_ras(checker: Arc<dyn Checker>, ras: Arc<dyn Ras>) -> Self {
        Self {
            log: Arc::new(Mutex::new(Vec::new())),
            ras: Some(ras),
            checker: Some(checker),
        }
    }

    /// Attach a RAS sink to an existing injector.
    pub fn ras(mut self, ras: Arc<dyn Ras>) -> Self {
        self.ras = Some(ras);
        self
    }

    /// Attach a checker sink to an existing injector.
    pub fn checker(mut self, checker: Arc<dyn Checker>) -> Self {
        self.checker = Some(checker);
        self
    }

    /// Number of recorded injections.
    pub fn count(&self) -> usize {
        self.log.lock_or_recover().len()
    }
}

impl ErrorInjector for TestErrorInjector {
    fn inject(&self, injection: ErrorInjection) -> RhetResult<()> {
        if injection.target.trim().is_empty() {
            return Err(RhetError::InvalidConfig(
                "error injection target must not be empty".to_string(),
            ));
        }
        if injection.kind.trim().is_empty() {
            return Err(RhetError::InvalidConfig(
                "error injection kind must not be empty".to_string(),
            ));
        }
        self.log.lock_or_recover().push(injection.clone());
        if let Some(ras) = &self.ras {
            ras.report(RasEvent {
                source: injection.target.clone(),
                kind: injection.kind,
                severity: injection.severity,
                address: Some(injection.address),
                detail: injection.detail.clone(),
            })?;
        }
        if let Some(checker) = &self.checker {
            for _ in 0..injection.count {
                checker.report(Violation {
                    rule: injection.kind,
                    addr: injection.address,
                    size: injection.size,
                    kind: injection.access,
                    initiator: injection.initiator,
                    detail: format!("injected error: {}", injection.detail),
                })?;
            }
        }
        Ok(())
    }

    fn injections(&self) -> Vec<ErrorInjection> {
        self.log.lock_or_recover().clone()
    }

    fn clear(&self) {
        self.log.lock_or_recover().clear();
    }
}
