//! Unified virtual time, clock domains and the deterministic timeline (E2).
//!
//! E2 has three goals:
//!
//! * one monotonic time axis per clock domain (simulation, MTTCG, KVM host,
//!   inner DPU/SoC);
//! * explicit host→simulation mappings so a host-driven backend (KVM) can be
//!   placed on the same axis without using wall-clock time for ordering;
//! * a deterministic event timeline with causal links, so event order and
//!   cause/effect can be recorded, replayed and compared.
//!
//! Ordering rule: the timeline is ordered by insertion sequence, and the
//! recorded `time_ns` never depends on the wall clock. Host observations are
//! stored with `observed = true` and are excluded from the canonical digest;
//! replaying the same input must therefore produce the same digest.

use crate::digest::{canonical_json, fnv1a64_update, JsonValue, FNV1A64_OFFSET_BASIS};
use crate::error::{RhetError, RhetResult};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// A clock domain that contributes events to the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClockDomain {
    /// Outer simulation scheduler and SyncBus.
    Sim,
    /// MTTCG free-running hart clock (CLINT ticks driven by retirement).
    Mttcg,
    /// Host monotonic clock mapped onto an emulated/KVM guest.
    KvmHost,
    /// Inner DPU/SoC simulation clock.
    Inner,
    /// Generic host clock domain for tooling/test doubles.
    Host,
}

impl ClockDomain {
    /// Stable name used in JSONL timelines and reports.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sim => "sim",
            Self::Mttcg => "mttcg",
            Self::KvmHost => "kvm_host",
            Self::Inner => "inner",
            Self::Host => "host",
        }
    }
}

/// A monotonic virtual clock in nanoseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VirtualClock {
    now_ns: u64,
}

impl VirtualClock {
    /// A clock starting at zero.
    pub const fn new() -> Self {
        Self { now_ns: 0 }
    }

    /// A clock starting at `now_ns`.
    pub const fn at(now_ns: u64) -> Self {
        Self { now_ns }
    }

    /// Current virtual time.
    pub const fn now_ns(&self) -> u64 {
        self.now_ns
    }

    /// Advance by `delta_ns`, returning the new time.
    pub fn advance_by(&mut self, delta_ns: u64) -> u64 {
        self.now_ns = self.now_ns.saturating_add(delta_ns);
        self.now_ns
    }

    /// Advance to an absolute time; refuses to move backwards.
    pub fn advance_to(&mut self, now_ns: u64) -> RhetResult<u64> {
        if now_ns < self.now_ns {
            return Err(RhetError::Internal(format!(
                "virtual clock would move backwards: {} -> {} ns",
                self.now_ns, now_ns
            )));
        }
        let delta = now_ns - self.now_ns;
        self.now_ns = now_ns;
        Ok(delta)
    }

    /// Time elapsed since `start_ns`.
    pub fn elapsed_since(&self, start_ns: u64) -> u64 {
        self.now_ns.saturating_sub(start_ns)
    }
}

/// Maps host monotonic time onto a simulated time axis.
///
/// The bridge captures a host `Instant` and a simulated origin. `sim_now_ns`
/// is `sim_origin_ns + elapsed_host_ns * scale`. Host time is an observation
/// of how a host-driven backend (KVM) maps onto the simulation; it never
/// orders events by itself.
#[derive(Debug, Clone)]
pub struct HostTimeBridge {
    origin: Instant,
    sim_origin_ns: u64,
    scale_num: u64,
    scale_den: u64,
}

impl HostTimeBridge {
    /// Capture a bridge at `sim_origin_ns` with a 1:1 scale.
    pub fn new(sim_origin_ns: u64) -> Self {
        Self::with_scale(sim_origin_ns, 1, 1)
    }

    /// Capture a bridge with an explicit `sim_ns / host_ns` scale.
    pub fn with_scale(sim_origin_ns: u64, scale_num: u64, scale_den: u64) -> Self {
        let scale_den = if scale_den == 0 { 1 } else { scale_den };
        Self {
            origin: Instant::now(),
            sim_origin_ns,
            scale_num,
            scale_den,
        }
    }

    /// Host nanoseconds elapsed since the bridge was captured.
    pub fn host_elapsed_ns(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Simulated time for the current host instant.
    pub fn sim_now_ns(&self) -> u64 {
        self.sim_time_for(self.host_elapsed_ns())
    }

    /// Map an explicit host elapsed value onto the simulated axis.
    pub fn sim_time_for(&self, host_elapsed_ns: u64) -> u64 {
        let scaled =
            (u128::from(host_elapsed_ns) * u128::from(self.scale_num)) / u128::from(self.scale_den);
        self.sim_origin_ns
            .saturating_add(u64::try_from(scaled).unwrap_or(u64::MAX))
    }

    /// Observe the current host instant: `(host_elapsed_ns, sim_ns)`.
    pub fn observe(&self) -> (u64, u64) {
        let host = self.host_elapsed_ns();
        (host, self.sim_time_for(host))
    }
}

/// Identifies one timeline event.
pub type EventId = u64;

/// One recorded event on the unified timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineEvent {
    /// Monotonic event id, starting at 1.
    pub id: EventId,
    /// Session step during which the event was recorded.
    pub step: u64,
    /// Global observation time on the simulation axis (ns).
    pub time_ns: u64,
    /// The domain-local clock value at the observation (ns).
    pub domain_time_ns: u64,
    /// Clock domain that produced the event.
    pub domain: ClockDomain,
    /// Event kind (stable identifier, for example `scheduler.advance`).
    pub kind: String,
    /// The event that directly caused this one, if known.
    pub cause: Option<EventId>,
    /// Logical transaction/correlation id shared by a causal chain.
    pub correlation_id: Option<String>,
    /// Human-readable detail.
    pub detail: String,
    /// Host-clock-derived observation; excluded from the canonical digest.
    pub observed: bool,
}

impl TimelineEvent {
    /// Stable one-line JSON representation used in `timeline.jsonl`.
    pub fn json_line(&self) -> String {
        let cause = self
            .cause
            .map(|cause| JsonValue::Number(cause.to_string()))
            .unwrap_or(JsonValue::Null);
        let mut fields = BTreeMap::new();
        fields.insert("cause".to_string(), cause.clone());
        fields.insert(
            "correlation_id".to_string(),
            self.correlation_id
                .as_ref()
                .map(|id| JsonValue::String(id.clone()))
                .unwrap_or(JsonValue::Null),
        );
        fields.insert("detail".to_string(), JsonValue::String(self.detail.clone()));
        fields.insert(
            "domain".to_string(),
            JsonValue::String(self.domain.name().to_string()),
        );
        fields.insert(
            "domain_time_ns".to_string(),
            JsonValue::Number(self.domain_time_ns.to_string()),
        );
        fields.insert("id".to_string(), JsonValue::Number(self.id.to_string()));
        fields.insert("kind".to_string(), JsonValue::String(self.kind.clone()));
        fields.insert("observed".to_string(), JsonValue::Bool(self.observed));
        fields.insert("parent_id".to_string(), cause);
        fields.insert("seq".to_string(), JsonValue::Number(self.id.to_string()));
        fields.insert("step".to_string(), JsonValue::Number(self.step.to_string()));
        fields.insert(
            "time_ns".to_string(),
            JsonValue::Number(self.time_ns.to_string()),
        );
        canonical_json(&JsonValue::Object(fields))
    }

    /// Canonical line used for the legacy FNV replay digest (excludes observed events).
    fn canonical_line(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}|{}",
            self.id,
            self.time_ns,
            self.domain_time_ns,
            self.domain.name(),
            self.kind,
            self.cause
                .map(|cause| cause.to_string())
                .unwrap_or_else(|| "-".to_string()),
            self.detail
        )
    }
}

/// Aggregate timeline information.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineSummary {
    /// Total events, including observations.
    pub events: usize,
    /// Host-clock-derived observations.
    pub observed: usize,
    /// Canonical events (events - observed).
    pub canonical: usize,
    /// First event time (ns).
    pub start_ns: u64,
    /// Last event time (ns).
    pub end_ns: u64,
    /// FNV-1a digest over the seed and canonical events.
    pub digest: u64,
    /// Events dropped after the retention cap was reached.
    pub truncated: u64,
}

/// Default maximum retained timeline events; further events are counted as
/// truncated instead of growing memory without bound.
pub const DEFAULT_TIMELINE_MAX_EVENTS: usize = 65_536;

/// Deterministic, ordered event timeline.
#[derive(Debug)]
pub struct Timeline {
    seed: u64,
    step: u64,
    next_id: EventId,
    max_events: usize,
    truncated: u64,
    events: Vec<TimelineEvent>,
    last_domain_time: std::collections::HashMap<&'static str, u64>,
    last_time_ns: u64,
}

struct EventFields<'a> {
    time_ns: u64,
    domain_time_ns: u64,
    domain: ClockDomain,
    kind: &'a str,
    cause: Option<EventId>,
    correlation_id: Option<String>,
    detail: String,
    observed: bool,
}

impl Default for Timeline {
    fn default() -> Self {
        Self::new(0)
    }
}

impl Timeline {
    /// Create a timeline with a replay seed.
    pub fn new(seed: u64) -> Self {
        Self::with_max_events(seed, DEFAULT_TIMELINE_MAX_EVENTS)
    }

    /// Create a timeline with an explicit retained-event cap.
    pub fn with_max_events(seed: u64, max_events: usize) -> Self {
        Self {
            seed,
            step: 0,
            next_id: 1,
            max_events: max_events.max(1),
            truncated: 0,
            events: Vec::new(),
            last_domain_time: std::collections::HashMap::new(),
            last_time_ns: 0,
        }
    }

    /// Configured maximum number of retained events.
    pub fn max_events(&self) -> usize {
        self.max_events
    }

    /// Number of events dropped after the retention cap was reached.
    pub fn truncated(&self) -> u64 {
        self.truncated
    }

    /// The replay seed recorded with this timeline.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Replace the replay seed (used before events are recorded).
    pub fn set_seed(&mut self, seed: u64) {
        self.seed = seed;
    }

    /// Session step stamped on subsequently recorded events.
    pub fn step(&self) -> u64 {
        self.step
    }

    /// Set the session step stamped on subsequently recorded events.
    pub fn set_step(&mut self, step: u64) {
        self.step = step;
    }

    /// Highest simulation time recorded on this timeline so far.
    pub fn last_time_ns(&self) -> u64 {
        self.last_time_ns
    }

    /// All events in insertion order.
    pub fn events(&self) -> &[TimelineEvent] {
        &self.events
    }

    /// Number of events, including observations.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether the timeline is empty.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Record a canonical event; the domain clock equals the event time.
    pub fn record(
        &mut self,
        time_ns: u64,
        domain: ClockDomain,
        kind: &str,
        detail: impl Into<String>,
    ) -> EventId {
        self.push(EventFields {
            time_ns,
            domain_time_ns: time_ns,
            domain,
            kind,
            cause: None,
            correlation_id: None,
            detail: detail.into(),
            observed: false,
        })
    }

    /// Record a canonical event carrying a correlation id.
    pub fn record_correlated(
        &mut self,
        time_ns: u64,
        domain: ClockDomain,
        kind: &str,
        correlation_id: impl Into<String>,
        detail: impl Into<String>,
    ) -> EventId {
        self.push(EventFields {
            time_ns,
            domain_time_ns: time_ns,
            domain,
            kind,
            cause: None,
            correlation_id: Some(correlation_id.into()),
            detail: detail.into(),
            observed: false,
        })
    }

    /// Record a canonical event caused by `cause`.
    ///
    /// The cause must already exist and must not be later in time.
    pub fn record_caused(
        &mut self,
        cause: EventId,
        time_ns: u64,
        domain: ClockDomain,
        kind: &str,
        detail: impl Into<String>,
    ) -> RhetResult<EventId> {
        self.push_caused(
            cause,
            EventFields {
                time_ns,
                domain_time_ns: time_ns,
                domain,
                kind,
                cause: None,
                correlation_id: None,
                detail: detail.into(),
                observed: false,
            },
        )
    }

    /// Record a canonical event caused by `cause` with a correlation id.
    pub fn record_caused_correlated(
        &mut self,
        cause: EventId,
        time_ns: u64,
        domain: ClockDomain,
        kind: &str,
        correlation_id: impl Into<String>,
        detail: impl Into<String>,
    ) -> RhetResult<EventId> {
        self.push_caused(
            cause,
            EventFields {
                time_ns,
                domain_time_ns: time_ns,
                domain,
                kind,
                cause: None,
                correlation_id: Some(correlation_id.into()),
                detail: detail.into(),
                observed: false,
            },
        )
    }

    /// Record a host-clock observation (excluded from the canonical digest).
    pub fn record_observed(
        &mut self,
        time_ns: u64,
        domain: ClockDomain,
        kind: &str,
        detail: impl Into<String>,
    ) -> EventId {
        self.push(EventFields {
            time_ns,
            domain_time_ns: time_ns,
            domain,
            kind,
            cause: None,
            correlation_id: None,
            detail: detail.into(),
            observed: true,
        })
    }

    /// Record a canonical cross-domain sample at `domain_time_ns`.
    ///
    /// The domain's clock must not move backwards.
    pub fn record_domain_sample(
        &mut self,
        time_ns: u64,
        domain: ClockDomain,
        domain_time_ns: u64,
        kind: &str,
        detail: impl Into<String>,
    ) -> RhetResult<EventId> {
        self.push_sample(EventFields {
            time_ns,
            domain_time_ns,
            domain,
            kind,
            cause: None,
            correlation_id: None,
            detail: detail.into(),
            observed: false,
        })
    }

    /// Record an observed cross-domain sample (excluded from the digest).
    pub fn record_observed_domain_sample(
        &mut self,
        time_ns: u64,
        domain: ClockDomain,
        domain_time_ns: u64,
        kind: &str,
        detail: impl Into<String>,
    ) -> RhetResult<EventId> {
        self.push_sample(EventFields {
            time_ns,
            domain_time_ns,
            domain,
            kind,
            cause: None,
            correlation_id: None,
            detail: detail.into(),
            observed: true,
        })
    }

    /// Worst-case (true) if the recorded global times never move backwards.
    pub fn is_monotonic(&self) -> bool {
        self.events
            .windows(2)
            .all(|pair| pair[0].time_ns <= pair[1].time_ns)
    }

    /// Worst-case (true) if a domain's clock values never move backwards.
    pub fn domain_monotonic(&self, domain: ClockDomain) -> bool {
        let mut last = None;
        for event in self.events.iter().filter(|event| event.domain == domain) {
            if let Some(previous) = last {
                if event.domain_time_ns < previous {
                    return false;
                }
            }
            last = Some(event.domain_time_ns);
        }
        true
    }

    /// FNV-1a digest over the seed and canonical (non-observed) events.
    pub fn canonical_digest(&self) -> u64 {
        let mut hash = fnv1a64_update(FNV1A64_OFFSET_BASIS, &self.seed.to_le_bytes());
        for event in self.events.iter().filter(|event| !event.observed) {
            hash = fnv1a64_update(hash, event.canonical_line().as_bytes());
            hash = fnv1a64_update(hash, b"\n");
        }
        hash
    }

    /// Events sorted by `(step, seq)`.
    pub fn events_in_order(&self) -> Vec<&TimelineEvent> {
        let mut events: Vec<&TimelineEvent> = self.events.iter().collect();
        events.sort_by_key(|event| (event.step, event.id));
        events
    }

    /// Canonical (deterministic) events sorted by `(step, seq)`.
    pub fn canonical_events(&self) -> Vec<&TimelineEvent> {
        let mut events: Vec<&TimelineEvent> =
            self.events.iter().filter(|event| !event.observed).collect();
        events.sort_by_key(|event| (event.step, event.id));
        events
    }

    /// Observed (non-canonical) events sorted by `(step, seq)`.
    pub fn observed_events(&self) -> Vec<&TimelineEvent> {
        let mut events: Vec<&TimelineEvent> =
            self.events.iter().filter(|event| event.observed).collect();
        events.sort_by_key(|event| (event.step, event.id));
        events
    }

    /// SHA-256 digest of the canonical timeline (seed + canonical JSONL events).
    pub fn canonical_sha256(&self) -> String {
        crate::digest::sha256_prefixed(self.canonical_material().as_bytes())
    }

    /// Canonical material used by [`Self::canonical_sha256`].
    ///
    /// The format is `seed=<n>\n` followed by one canonical event JSON line
    /// per canonical event, sorted by `(step, seq)`. Observed events are
    /// excluded.
    pub fn canonical_material(&self) -> String {
        let mut out = format!("seed={}\n", self.seed);
        for event in self.canonical_events() {
            out.push_str(&event.json_line());
            out.push('\n');
        }
        out
    }

    /// Summary used by CLI logs and reports.
    pub fn summary(&self) -> TimelineSummary {
        let canonical = self.events.iter().filter(|event| !event.observed).count();
        TimelineSummary {
            events: self.events.len(),
            observed: self.events.len() - canonical,
            canonical,
            start_ns: self.events.first().map(|event| event.time_ns).unwrap_or(0),
            end_ns: self.events.last().map(|event| event.time_ns).unwrap_or(0),
            digest: self.canonical_digest(),
            truncated: self.truncated,
        }
    }

    /// Deterministic JSONL rendering, one event per line.
    ///
    /// The header carries both the legacy FNV digest and the A6 SHA-256
    /// canonical digest. Events are sorted by `(step, seq)` and include
    /// observed events with `"observed":true`; canonical digests exclude them.
    pub fn to_jsonl(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{{\"timeline\":1,\"schema_version\":1,\"seed\":{},\"max_events\":{},\
             \"truncated\":{},\"digest\":\"{:016x}\",\
             \"digest_alg\":\"sha256\",\"canonical_digest\":\"{}\"}}",
            self.seed,
            self.max_events,
            self.truncated,
            self.canonical_digest(),
            self.canonical_sha256()
        );
        for event in self.events_in_order() {
            let _ = writeln!(out, "{}", event.json_line());
        }
        out
    }

    /// Write the JSONL timeline to `path`.
    pub fn write_jsonl(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, self.to_jsonl())
    }

    /// A thread-safe timeline handle shared between units and the CLI.
    pub fn handle(seed: u64) -> TimelineHandle {
        Arc::new(Mutex::new(Self::new(seed)))
    }

    fn push(&mut self, fields: EventFields<'_>) -> EventId {
        let EventFields {
            time_ns,
            domain_time_ns,
            domain,
            kind,
            cause,
            correlation_id,
            detail,
            observed,
        } = fields;
        let id = self.next_id;
        self.next_id += 1;
        let step = self.step;
        self.last_time_ns = self.last_time_ns.max(time_ns);
        self.last_domain_time
            .entry(domain.name())
            .and_modify(|last| *last = (*last).max(domain_time_ns))
            .or_insert(domain_time_ns);
        if self.events.len() >= self.max_events {
            self.truncated = self.truncated.saturating_add(1);
            return id;
        }
        self.events.push(TimelineEvent {
            id,
            step,
            time_ns,
            domain_time_ns,
            domain,
            kind: kind.to_string(),
            cause,
            correlation_id,
            detail,
            observed,
        });
        id
    }

    fn push_caused(&mut self, cause: EventId, fields: EventFields<'_>) -> RhetResult<EventId> {
        let time_ns = fields.time_ns;
        if cause == 0 || cause >= self.next_id {
            return Err(RhetError::Internal(format!(
                "timeline cause {cause} does not exist"
            )));
        }
        // Events behind the retention cap (or after saturation) are still
        // assigned IDs but no longer stored; retain their causal link as the
        // order was already fixed by the caller when the cause was recorded.
        if cause <= self.events.len() as u64 {
            let cause_event = &self.events[cause as usize - 1];
            if cause_event.id != cause {
                return Err(RhetError::Internal(format!(
                    "timeline cause {cause} does not match event {}",
                    cause_event.id
                )));
            }
            if time_ns < cause_event.time_ns {
                return Err(RhetError::Internal(format!(
                    "timeline event at {time_ns} ns precedes its cause {cause} at {} ns",
                    cause_event.time_ns
                )));
            }
        }
        Ok(self.push(EventFields {
            cause: Some(cause),
            ..fields
        }))
    }

    fn push_sample(&mut self, fields: EventFields<'_>) -> RhetResult<EventId> {
        let domain = fields.domain;
        let domain_time_ns = fields.domain_time_ns;
        if let Some(last) = self.last_domain_time.get(domain.name()) {
            if domain_time_ns < *last {
                return Err(RhetError::Internal(format!(
                    "clock domain '{}' moved backwards: {} -> {} ns",
                    domain.name(),
                    last,
                    domain_time_ns
                )));
            }
        }
        Ok(self.push(fields))
    }
}

/// Thread-safe timeline handle.
pub type TimelineHandle = Arc<Mutex<Timeline>>;
