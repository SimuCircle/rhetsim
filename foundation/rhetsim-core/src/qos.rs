//! Timing/QoS foundation contract and deterministic test double (A3).
//!
//! A [`QosProfile`] describes the timing envelope of a fabric/boundary or
//! shared timed resource: fixed latency, serialization bandwidth, queue depth
//! and arbitration policy. [`QosModel`] is the contract consumed by boundaries
//! and timed components; [`DeterministicQos`] is the pure accounting test
//! double used by the platform (`FabricPortBoundary`) and tests.
//!
//! The model never advances time or owns a clock. Callers pass arrival times
//! on their local `ClockDomain` axis and receive deterministic completion
//! times on the same axis; scheduling and global time remain owned by
//! `SyncBus`/`TimingCoordinator`/`Scheduler`.

use crate::error::{RhetError, RhetResult};
use crate::sync::MutexExt;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// Arbitration policy for concurrent requests on one timed resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum QosArbitration {
    /// First in, first out by arrival time and input order.
    #[default]
    Fifo,
    /// Higher `priority` first; ties use arrival time and input order.
    StrictPriority,
}

impl QosArbitration {
    /// Stable lower-case name used in reports and manifests.
    pub fn name(self) -> &'static str {
        match self {
            Self::Fifo => "fifo",
            Self::StrictPriority => "strict_priority",
        }
    }
}

/// Declarative QoS timing profile of one resource.
///
/// Field semantics:
/// - `bandwidth_gbps`: serialization bandwidth; `0` means unconstrained.
///   As with `MemoryTiming`, `1 GB/s == 1 byte/ns`.
/// - `latency_ns`: fixed per-request injection latency.
/// - `queue_depth`: maximum waiting requests (`0` means unbounded); a waiting
///   request beyond the depth returns [`RhetError::Busy`].
/// - `arbitration`: selection policy among waiting requests when the resource
///   becomes free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct QosProfile {
    /// Serialization bandwidth in GB/s (`0` = unconstrained).
    pub bandwidth_gbps: u64,
    /// Fixed per-request latency in nanoseconds.
    pub latency_ns: u64,
    /// Maximum waiting requests (`0` = unbounded).
    pub queue_depth: u32,
    /// Arbitration policy for queued requests.
    pub arbitration: QosArbitration,
}

impl QosProfile {
    /// A profile with no latency, bandwidth limit, queue limit or shaping.
    pub const fn unconstrained() -> Self {
        Self {
            bandwidth_gbps: 0,
            latency_ns: 0,
            queue_depth: 0,
            arbitration: QosArbitration::Fifo,
        }
    }

    /// Create a profile.
    pub const fn new(
        bandwidth_gbps: u64,
        latency_ns: u64,
        queue_depth: u32,
        arbitration: QosArbitration,
    ) -> Self {
        Self {
            bandwidth_gbps,
            latency_ns,
            queue_depth,
            arbitration,
        }
    }

    /// Serialization time for `bytes` under this profile.
    ///
    /// Unbounded bandwidth (`0`) returns zero transfer time; otherwise
    /// `ceil(bytes / bandwidth_gbps)` because 1 GB/s is 1 byte/ns.
    pub fn transfer_ns(&self, bytes: u64) -> u64 {
        if self.bandwidth_gbps == 0 {
            return 0;
        }
        let bytes = u128::from(bytes);
        let bandwidth = u128::from(self.bandwidth_gbps);
        u64::try_from(bytes.div_ceil(bandwidth)).unwrap_or(u64::MAX)
    }

    /// Total service time of one request (`latency_ns + transfer_ns`).
    pub fn service_ns(&self, bytes: u64) -> u64 {
        self.latency_ns.saturating_add(self.transfer_ns(bytes))
    }
}

/// One timing/QoS request on a local clock axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct QosRequest {
    /// Caller-defined request id echoed in the completion.
    pub id: u64,
    /// Transfer size in bytes.
    pub bytes: u64,
    /// Arrival time on the caller's local nanosecond axis.
    pub arrival_ns: u64,
    /// Arbitration priority; larger values win under
    /// [`QosArbitration::StrictPriority`].
    pub priority: u8,
}

impl QosRequest {
    /// Create a FIFO-priority request.
    pub fn new(id: u64, bytes: u64, arrival_ns: u64) -> Self {
        Self {
            id,
            bytes,
            arrival_ns,
            priority: 0,
        }
    }

    /// Set the request priority.
    pub fn priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }
}

/// Deterministic completion breakdown for one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QosCompletion {
    /// Request id echoed from [`QosRequest::id`].
    pub id: u64,
    /// Original arrival time.
    pub arrival_ns: u64,
    /// Time the request started service.
    pub start_ns: u64,
    /// Time the request completed (`ready_ns`).
    pub ready_ns: u64,
    /// Fixed latency injected for the request.
    pub latency_ns: u64,
    /// Bandwidth serialization time for the request.
    pub transfer_ns: u64,
    /// Total resource occupancy (`latency_ns + transfer_ns`).
    pub service_ns: u64,
    /// Queueing delay before service (`start_ns - arrival_ns`).
    pub queue_delay_ns: u64,
}

/// Foundation QoS contract for a timed boundary/resource.
pub trait QosModel: Send + Sync {
    /// Declared timing profile.
    fn profile(&self) -> &QosProfile;

    /// Plan deterministic completions for `requests` on the resource.
    ///
    /// Requests are admitted by arrival time; service is non-preemptive and
    /// serialized through one resource. Returned completions are in service
    /// completion order.
    fn plan(&self, requests: &[QosRequest]) -> RhetResult<Vec<QosCompletion>>;

    /// Service time for one request under this model's profile.
    fn service_ns(&self, bytes: u64) -> u64 {
        self.profile().service_ns(bytes)
    }

    /// Completion breakdown for starting `request` at `start_ns`.
    ///
    /// The default implements the deterministic single-server accounting
    /// breakdown; custom models may override it to shape online scheduling.
    fn service_completion(&self, request: &QosRequest, start_ns: u64) -> QosCompletion {
        let latency_ns = self.profile().latency_ns;
        let transfer_ns = self.profile().transfer_ns(request.bytes);
        let service_ns = latency_ns.saturating_add(transfer_ns);
        let ready_ns = start_ns.saturating_add(service_ns);
        QosCompletion {
            id: request.id,
            arrival_ns: request.arrival_ns,
            start_ns,
            ready_ns,
            latency_ns,
            transfer_ns,
            service_ns,
            queue_delay_ns: start_ns.saturating_sub(request.arrival_ns),
        }
    }

    /// Arbitration policy used for online queued requests.
    fn arbitration(&self) -> QosArbitration {
        self.profile().arbitration
    }
}

/// Deterministic pure-accounting QoS test double.
///
/// Semantics:
/// - one non-preemptive server; service time is `latency_ns + transfer_ns`;
/// - arrivals at the same timestamp preserve input order unless
///   [`QosArbitration::StrictPriority`] selects by priority;
/// - an arrival strictly before the active completion is queued; waiting
///   requests beyond `queue_depth` fail with [`RhetError::Busy`];
/// - requests arriving exactly at a completion time are admitted together
///   with existing waiting requests for the next arbitration pick;
/// - the completion list is ordered by completion.
#[derive(Debug, Clone)]
pub struct DeterministicQos {
    profile: QosProfile,
}

impl DeterministicQos {
    /// Create a deterministic QoS accounting test double.
    pub fn new(profile: QosProfile) -> Self {
        Self { profile }
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveRequest {
    index: usize,
    start_ns: u64,
    ready_ns: u64,
}

fn pick_next(waiting: &[usize], requests: &[QosRequest], arbitration: QosArbitration) -> usize {
    let mut best = 0;
    for position in 1..waiting.len() {
        let candidate_index = waiting[position];
        let best_index = waiting[best];
        let candidate = &requests[candidate_index];
        let current = &requests[best_index];
        let better = match arbitration {
            QosArbitration::Fifo => {
                (candidate.arrival_ns, candidate_index) < (current.arrival_ns, best_index)
            }
            QosArbitration::StrictPriority => {
                if candidate.priority != current.priority {
                    candidate.priority > current.priority
                } else {
                    (candidate.arrival_ns, candidate_index) < (current.arrival_ns, best_index)
                }
            }
        };
        if better {
            best = position;
        }
    }
    best
}

impl QosModel for DeterministicQos {
    fn profile(&self) -> &QosProfile {
        &self.profile
    }

    fn plan(&self, requests: &[QosRequest]) -> RhetResult<Vec<QosCompletion>> {
        let mut arrival_order: Vec<usize> = (0..requests.len()).collect();
        arrival_order.sort_by_key(|&index| (requests[index].arrival_ns, index));
        let mut cursor = 0usize;
        let mut waiting: Vec<usize> = Vec::new();
        let mut active: Option<ActiveRequest> = None;
        let mut now_ns = requests
            .first()
            .map(|request| request.arrival_ns)
            .unwrap_or(0);
        let mut completions = Vec::with_capacity(requests.len());

        let admit_until = |now_ns: u64, cursor: &mut usize, waiting: &mut Vec<usize>| {
            while *cursor < arrival_order.len()
                && requests[arrival_order[*cursor]].arrival_ns <= now_ns
            {
                waiting.push(arrival_order[*cursor]);
                *cursor += 1;
            }
        };

        while cursor < arrival_order.len() || active.is_some() || !waiting.is_empty() {
            if active.is_none() {
                if waiting.is_empty() {
                    let next_arrival = requests[arrival_order[cursor]].arrival_ns;
                    if next_arrival > now_ns {
                        now_ns = next_arrival;
                    }
                }
                admit_until(now_ns, &mut cursor, &mut waiting);
                let selected = pick_next(&waiting, requests, self.profile.arbitration);
                let index = waiting.remove(selected);
                let request = &requests[index];
                let transfer_ns = self.profile.transfer_ns(request.bytes);
                let service_ns = self.profile.latency_ns.saturating_add(transfer_ns);
                let ready_ns = now_ns.saturating_add(service_ns);
                active = Some(ActiveRequest {
                    index,
                    start_ns: now_ns,
                    ready_ns,
                });
                if self.profile.queue_depth > 0 && waiting.len() > self.profile.queue_depth as usize
                {
                    return Err(RhetError::Busy(format!(
                        "qos queue overflow: {} waiting requests exceed depth {}",
                        waiting.len(),
                        self.profile.queue_depth
                    )));
                }
            } else {
                let active_request = active.expect("active request");
                let completion_ns = active_request.ready_ns;
                let next_arrival = arrival_order
                    .get(cursor)
                    .map(|&index| requests[index].arrival_ns);
                if let Some(arrival_ns) = next_arrival.filter(|&arrival| arrival < completion_ns) {
                    now_ns = arrival_ns;
                    admit_until(now_ns, &mut cursor, &mut waiting);
                    if self.profile.queue_depth > 0
                        && waiting.len() > self.profile.queue_depth as usize
                    {
                        return Err(RhetError::Busy(format!(
                            "qos queue overflow: {} waiting requests exceed depth {}",
                            waiting.len(),
                            self.profile.queue_depth
                        )));
                    }
                } else {
                    let request = &requests[active_request.index];
                    let transfer_ns = self.profile.transfer_ns(request.bytes);
                    let service_ns = self.profile.latency_ns.saturating_add(transfer_ns);
                    completions.push(QosCompletion {
                        id: request.id,
                        arrival_ns: request.arrival_ns,
                        start_ns: active_request.start_ns,
                        ready_ns: completion_ns,
                        latency_ns: self.profile.latency_ns,
                        transfer_ns,
                        service_ns,
                        queue_delay_ns: active_request.start_ns.saturating_sub(request.arrival_ns),
                    });
                    active = None;
                    now_ns = completion_ns;
                }
            }
        }
        Ok(completions)
    }
}

/// Runtime QoS shaper wrapping a [`QosModel`] (A3 timed adapter).
///
/// Fabric transactions are submitted as requests; the adapter exposes the
/// [`SharedTimingModel`] contract so `SyncBus`/`TimingCoordinator` (the only
/// time owners) advance it past deadlines:
///
/// - [`TimedQosAdapter::submit`] / [`TimedQosAdapter::submit_with`] admit one
///   transaction on the adapter's current clock axis (advanced externally by
///   [`SharedTimingModel::advance_ns`]); a queue overflow propagates
///   [`RhetError::Busy`] unchanged from the configured profile;
/// - [`SharedTimingModel::next_event_ns`] is the active request's `ready_ns`;
/// - [`SharedTimingModel::advance_ns`] completes every request whose
///   deadline has passed and [`SharedTimingModel::take_events`] reports the
///   completed count since the last call;
/// - [`TimedQosAdapter::drain_completions`] yields the deterministic
///   `ready_ns` breakdown for evidence/timeline recording.
///
/// Scheduling is online and incremental: the adapter keeps only the active
/// request and bounded waiting queue (completed history is pruned). Requests
/// that arrive at the same adapter timestamp are reselectable until time
/// advances or the completion is emitted, so strict-priority arbitration and
/// the completion boundary match a one-shot [`QosModel::plan`] over the
/// already-arrived stream without replaying the full history. Every request
/// emits exactly one completion.
pub struct TimedQosAdapter {
    model: Arc<dyn QosModel>,
    profile: QosProfile,
    arbitration: QosArbitration,
    traffic_class: Option<String>,
    state: Mutex<AdapterState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct WaitingRequest {
    /// Arbitration rank (`0` for FIFO; inverted priority for strict priority).
    rank: u8,
    arrival_ns: u64,
    id: u64,
    bytes: u64,
    priority: u8,
}

impl WaitingRequest {
    fn into_request(self) -> QosRequest {
        QosRequest {
            id: self.id,
            bytes: self.bytes,
            arrival_ns: self.arrival_ns,
            priority: self.priority,
        }
    }
}

struct ActiveService {
    request: QosRequest,
    completion: QosCompletion,
}

#[derive(Default)]
struct AdapterState {
    next_id: u64,
    reserved: usize,
    now_ns: u64,
    active: Option<ActiveService>,
    waiting: BTreeSet<WaitingRequest>,
    /// Completed requests not yet drained.
    ready: Vec<QosCompletion>,
    /// Completions since the last `take_events`.
    events: u32,
}

impl TimedQosAdapter {
    /// Wrap a QoS model in the runtime timed adapter.
    pub fn new(model: Box<dyn QosModel>) -> Self {
        Self::from_shared(Arc::from(model))
    }

    /// Wrap a shared QoS model instance (for query/runtime parity).
    pub fn from_shared(model: Arc<dyn QosModel>) -> Self {
        let profile = *model.profile();
        let arbitration = model.arbitration();
        Self {
            model,
            profile,
            arbitration,
            traffic_class: None,
            state: Mutex::new(AdapterState::default()),
        }
    }

    /// Attach the declarative traffic class label carried into evidence.
    pub fn with_traffic_class(mut self, class: impl Into<String>) -> Self {
        self.traffic_class = Some(class.into());
        self
    }

    /// Declarative traffic class label, when configured.
    pub fn traffic_class(&self) -> Option<&str> {
        self.traffic_class.as_deref()
    }

    /// Shared wrapped model instance.
    pub fn model_arc(&self) -> Arc<dyn QosModel> {
        Arc::clone(&self.model)
    }

    /// Timing profile declared by the wrapped model.
    pub fn profile(&self) -> QosProfile {
        self.profile
    }

    /// Number of admitted requests not yet completed (active + waiting).
    pub fn pending_len(&self) -> usize {
        let state = self.state.lock_or_recover();
        usize::from(state.active.is_some()) + state.waiting.len()
    }

    /// Current adapter clock (advanced externally).
    pub fn now_ns(&self) -> u64 {
        self.state.lock_or_recover().now_ns
    }

    /// Submit one fabric transaction of `bytes` at the adapter's current
    /// clock; returns the transaction id. A queue overflow propagates the
    /// configured profile's [`RhetError::Busy`] and admits nothing.
    pub fn submit(&self, bytes: u64, priority: u8) -> RhetResult<u64> {
        self.submit_with(bytes, priority, || Ok(()))
            .map(|(id, ())| id)
    }

    /// Admit one transaction and execute `action` before committing it.
    ///
    /// The admission/overflow check happens first; `action` runs only when
    /// the request can be queued, and the request is committed only when
    /// `action` succeeds. A failed action (for example a DMA target access
    /// fault) leaves the adapter state untouched.
    pub fn submit_with<T>(
        &self,
        bytes: u64,
        priority: u8,
        action: impl FnOnce() -> RhetResult<T>,
    ) -> RhetResult<(u64, T)> {
        struct Reservation<'a> {
            state: &'a Mutex<AdapterState>,
            armed: bool,
        }
        impl Drop for Reservation<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let mut state = self.state.lock_or_recover();
                    state.reserved = state.reserved.saturating_sub(1);
                }
            }
        }

        let (mut reservation, arrival_ns) = {
            let mut state = self.state.lock_or_recover();
            let pending =
                usize::from(state.active.is_some()) + state.waiting.len() + state.reserved;
            if self.profile.queue_depth > 0 && pending > self.profile.queue_depth as usize {
                let waiting = state.waiting.len() + state.reserved + 1;
                return Err(RhetError::Busy(format!(
                    "qos queue overflow: {waiting} waiting requests exceed depth {}",
                    self.profile.queue_depth
                )));
            }
            state.reserved += 1;
            (
                Reservation {
                    state: &self.state,
                    armed: true,
                },
                state.now_ns,
            )
        };
        // Execute the caller's callback (DMA target access) outside the
        // adapter lock so re-entrant callbacks cannot deadlock.
        let value = action()?;
        let mut state = self.state.lock_or_recover();
        reservation.armed = false;
        state.reserved = state.reserved.saturating_sub(1);
        let id = state.next_id;
        state.next_id += 1;
        let request = QosRequest::new(id, bytes, arrival_ns).priority(priority);
        let entry = self.waiting_entry(&request);

        if let Some(active) = state.active.take() {
            if active.completion.start_ns == state.now_ns {
                // No time has elapsed since the active service started:
                // re-run arbitration with all same-timestamp requests,
                // matching a one-shot plan for the arrivals already seen.
                state.waiting.insert(self.waiting_entry(&active.request));
                state.waiting.insert(entry);
                let now = state.now_ns;
                self.promote(&mut state, now);
            } else {
                state.active = Some(active);
                state.waiting.insert(entry);
            }
        } else {
            state.waiting.insert(entry);
            let now = state.now_ns;
            self.promote(&mut state, now);
        }
        Ok((id, value))
    }

    /// Deterministic completion breakdowns of all completed transactions
    /// since the last drain, in completion order.
    pub fn drain_completions(&self) -> Vec<QosCompletion> {
        let mut state = self.state.lock_or_recover();
        self.process_due(&mut state);
        std::mem::take(&mut state.ready)
    }

    fn waiting_entry(&self, request: &QosRequest) -> WaitingRequest {
        let rank = match self.arbitration {
            QosArbitration::Fifo => 0,
            QosArbitration::StrictPriority => u8::MAX - request.priority,
        };
        WaitingRequest {
            rank,
            arrival_ns: request.arrival_ns,
            id: request.id,
            bytes: request.bytes,
            priority: request.priority,
        }
    }

    fn promote(&self, state: &mut AdapterState, start_ns: u64) {
        let Some(entry) = state.waiting.pop_first() else {
            return;
        };
        let request = entry.into_request();
        let start_ns = start_ns.max(request.arrival_ns);
        let completion = self.model.service_completion(&request, start_ns);
        state.active = Some(ActiveService {
            request,
            completion,
        });
    }

    fn process_due(&self, state: &mut AdapterState) {
        while let Some(active) = state.active.as_ref() {
            if active.completion.ready_ns > state.now_ns {
                break;
            }
            let active = state.active.take().expect("active service checked above");
            state.events = state.events.saturating_add(1);
            let next_start = active.completion.ready_ns;
            state.ready.push(active.completion);
            self.promote(state, next_start);
        }
    }
}

impl crate::bus::timing_coordinator::SharedTimingModel for TimedQosAdapter {
    fn next_event_ns(&self) -> Option<u64> {
        self.state
            .lock_or_recover()
            .active
            .as_ref()
            .map(|active| active.completion.ready_ns)
    }

    fn validate_advance(&self, now_ns: u64) -> RhetResult<()> {
        let state = self.state.lock_or_recover();
        if now_ns < state.now_ns {
            return Err(RhetError::Internal(format!(
                "qos adapter time would move backwards ({} -> {now_ns} ns)",
                state.now_ns
            )));
        }
        Ok(())
    }

    fn advance_ns(&self, now_ns: u64) -> RhetResult<()> {
        let mut state = self.state.lock_or_recover();
        if now_ns < state.now_ns {
            return Err(RhetError::Internal(format!(
                "qos adapter time would move backwards ({} -> {now_ns} ns)",
                state.now_ns
            )));
        }
        state.now_ns = now_ns;
        self.process_due(&mut state);
        Ok(())
    }

    fn timing_kind(&self) -> crate::backend::timing::TimingKind {
        crate::backend::timing::TimingKind::Loose
    }

    fn take_events(&self) -> u32 {
        let mut state = self.state.lock_or_recover();
        self.process_due(&mut state);
        std::mem::take(&mut state.events)
    }
}
