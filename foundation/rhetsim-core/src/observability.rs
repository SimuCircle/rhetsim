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
use crate::error::{OmniError, OmniResult};
use crate::mem::{MemAccessKind, MemAccessSize};
use crate::metrics::{MetricDesc, MetricSample, MetricsSource};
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
    fn enable(&self, code: u32) -> OmniResult<()>;
    /// Disable counting for `code`.
    fn disable(&self, code: u32) -> OmniResult<()>;
    /// Record `delta` increments for `code` (ignored while disabled).
    fn record(&self, code: u32, delta: u64) -> OmniResult<()>;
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

    fn known(&self, code: u32) -> OmniResult<()> {
        if self.events.iter().any(|event| event.code == code) {
            Ok(())
        } else {
            Err(OmniError::InvalidConfig(format!(
                "unknown PMU event code {code}"
            )))
        }
    }

    /// Current counter value for `code` (test/diagnostic helper).
    pub fn counter(&self, code: u32) -> Option<u64> {
        self.counts
            .lock()
            .expect("PMU test double lock poisoned")
            .get(&code)
            .copied()
    }

    /// Whether `code` is currently enabled.
    pub fn is_enabled(&self, code: u32) -> Option<bool> {
        self.enabled
            .lock()
            .expect("PMU test double lock poisoned")
            .get(&code)
            .copied()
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

    fn enable(&self, code: u32) -> OmniResult<()> {
        self.known(code)?;
        self.enabled
            .lock()
            .expect("PMU test double lock poisoned")
            .insert(code, true);
        Ok(())
    }

    fn disable(&self, code: u32) -> OmniResult<()> {
        self.known(code)?;
        self.enabled
            .lock()
            .expect("PMU test double lock poisoned")
            .insert(code, false);
        Ok(())
    }

    fn record(&self, code: u32, delta: u64) -> OmniResult<()> {
        self.known(code)?;
        let enabled = self
            .enabled
            .lock()
            .expect("PMU test double lock poisoned")
            .get(&code)
            .copied()
            .unwrap_or(false);
        if enabled {
            let mut counts = self.counts.lock().expect("PMU test double lock poisoned");
            let count = counts.entry(code).or_default();
            *count = count.saturating_add(delta);
        }
        Ok(())
    }

    fn sample(&self) -> Vec<MetricSample> {
        let enabled = self.enabled.lock().expect("PMU test double lock poisoned");
        let counts = self.counts.lock().expect("PMU test double lock poisoned");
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
        self.counts
            .lock()
            .expect("PMU test double lock poisoned")
            .clear();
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
    fn report(&self, event: RasEvent) -> OmniResult<()>;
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
        self.events
            .lock()
            .expect("RAS test double lock poisoned")
            .len()
    }
}

impl Ras for TestRas {
    fn report(&self, event: RasEvent) -> OmniResult<()> {
        self.events
            .lock()
            .expect("RAS test double lock poisoned")
            .push(event);
        Ok(())
    }

    fn events(&self) -> Vec<RasEvent> {
        self.events
            .lock()
            .expect("RAS test double lock poisoned")
            .clone()
    }

    fn clear(&self) {
        self.events
            .lock()
            .expect("RAS test double lock poisoned")
            .clear();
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
    fn inject(&self, injection: ErrorInjection) -> OmniResult<()>;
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
        self.log.lock().expect("injection lock poisoned").len()
    }
}

impl ErrorInjector for TestErrorInjector {
    fn inject(&self, injection: ErrorInjection) -> OmniResult<()> {
        if injection.target.trim().is_empty() {
            return Err(OmniError::InvalidConfig(
                "error injection target must not be empty".to_string(),
            ));
        }
        if injection.kind.trim().is_empty() {
            return Err(OmniError::InvalidConfig(
                "error injection kind must not be empty".to_string(),
            ));
        }
        self.log
            .lock()
            .expect("injection lock poisoned")
            .push(injection.clone());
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
        self.log.lock().expect("injection lock poisoned").clone()
    }

    fn clear(&self) {
        self.log.lock().expect("injection lock poisoned").clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::{CheckerMode, MemChecker};
    use crate::metrics::sample;

    #[test]
    fn declarations_mark_interfaces_partial() {
        let declarations = observability_declarations();
        assert_eq!(declarations.len(), 3);
        for name in ["PMU", "RAS", "error_injection"] {
            let declaration = declarations
                .iter()
                .find(|declaration| declaration.name == name)
                .unwrap_or_else(|| panic!("missing {name} declaration"));
            assert_eq!(declaration.support, ObservabilitySupport::Partial);
            assert_eq!(declaration.marker, "◐");
            assert!(declaration.note.contains("test double"));
            assert!(declaration.note.contains("not a"));
        }
    }

    #[test]
    fn pmu_test_double_counts_enabled_events_on_metrics_face() {
        let pmu = TestPmu::default();
        assert_eq!(pmu.events().len(), 2);
        pmu.record(0, 7).expect("record cycles");
        pmu.record(1, 3).expect("record instret");
        assert_eq!(pmu.counter(0), Some(7));
        let samples = pmu.sample();
        assert_eq!(sample(&samples, "cycles"), Some(7));
        assert_eq!(sample(&samples, "instret"), Some(3));
        assert_eq!(MetricsSource::metric_descs(&pmu).len(), 2);
        assert_eq!(MetricsSource::sample_metrics(&pmu), samples);

        pmu.disable(0).expect("disable cycles");
        assert_eq!(pmu.is_enabled(0), Some(false));
        pmu.record(0, 100).expect("record disabled cycles");
        assert_eq!(pmu.counter(0), Some(7));
        let samples = pmu.sample();
        assert_eq!(sample(&samples, "cycles"), None);
        assert_eq!(sample(&samples, "instret"), Some(3));
        assert!(pmu.record(99, 1).is_err());
        pmu.reset();
        assert_eq!(
            pmu.sample(),
            vec![MetricSample {
                name: "instret",
                value: 0
            }]
        );
        assert_eq!(pmu.counter(1).unwrap_or(0), 0);
    }

    #[test]
    fn ras_test_double_records_and_clears_events() {
        let ras = TestRas::new();
        ras.report(RasEvent::new(
            "npu0",
            "ecc_corrected",
            RasSeverity::Corrected,
            "recovered",
        ))
        .expect("report corrected event");
        ras.report(RasEvent {
            source: "npu0".to_string(),
            kind: "ecc_uncorrected",
            severity: RasSeverity::Uncorrected,
            address: Some(0x1000),
            detail: "poisoned line".to_string(),
        })
        .expect("report uncorrected event");
        assert_eq!(ras.count(), 2);
        let events = ras.events();
        assert_eq!(events[0].severity.name(), "corrected");
        assert_eq!(events[1].address, Some(0x1000));
        ras.clear();
        assert!(ras.events().is_empty());
    }

    #[test]
    fn error_injector_test_double_feeds_checker_and_ras() {
        let checker = Arc::new(MemChecker::new(CheckerMode::Warn));
        let ras = Arc::new(TestRas::new());
        let injector = TestErrorInjector::with_checker_and_ras(
            Arc::clone(&checker) as Arc<dyn Checker>,
            Arc::clone(&ras) as Arc<dyn Ras>,
        );
        let mut injection = ErrorInjection::new("npu0", "injected_ecc", 0x2000);
        injection.count = 2;
        injection.detail = "double-bit error".to_string();
        injector.inject(injection).expect("inject error");
        assert_eq!(injector.count(), 1);
        assert_eq!(injector.injections().len(), 1);
        assert_eq!(checker.violations().len(), 2);
        assert_eq!(checker.violations()[0].rule, "injected_ecc");
        assert_eq!(ras.count(), 1);
        assert_eq!(ras.events()[0].address, Some(0x2000));

        let failing = Arc::new(MemChecker::new(CheckerMode::Fail));
        let injector = TestErrorInjector::with_checker(failing);
        let error = injector
            .inject(ErrorInjection::new("npu0", "injected_fault", 0x3000))
            .expect_err("fail-mode checker must reject injected error");
        assert!(matches!(error, OmniError::CheckerViolation(_)));
        assert_eq!(injector.count(), 1);
        assert!(injector.inject(ErrorInjection::new("", "bad", 0)).is_err());
        injector.clear();
        assert_eq!(injector.count(), 0);
    }
}
