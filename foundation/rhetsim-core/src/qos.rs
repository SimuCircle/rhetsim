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

use crate::error::{OmniError, OmniResult};
use crate::sync::MutexExt;
use std::sync::Mutex;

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
///   request beyond the depth returns [`OmniError::Busy`].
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
    fn plan(&self, requests: &[QosRequest]) -> OmniResult<Vec<QosCompletion>>;

    /// Service time for one request under this model's profile.
    fn service_ns(&self, bytes: u64) -> u64 {
        self.profile().service_ns(bytes)
    }
}

/// Deterministic pure-accounting QoS test double.
///
/// Semantics:
/// - one non-preemptive server; service time is `latency_ns + transfer_ns`;
/// - arrivals at the same timestamp preserve input order unless
///   [`QosArbitration::StrictPriority`] selects by priority;
/// - an arrival strictly before the active completion is queued; waiting
///   requests beyond `queue_depth` fail with [`OmniError::Busy`];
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

    fn plan(&self, requests: &[QosRequest]) -> OmniResult<Vec<QosCompletion>> {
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
                    return Err(OmniError::Busy(format!(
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
                        return Err(OmniError::Busy(format!(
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
/// - [`TimedQosAdapter::submit`] admits one transaction on the adapter's
///   current clock axis (the axis is advanced externally by
///   [`SharedTimingModel::advance_ns`]); a queue overflow propagates
///   [`OmniError::Busy`] unchanged from the wrapped model;
/// - [`SharedTimingModel::next_event_ns`] is the earliest uncompleted
///   `ready_ns`;
/// - [`SharedTimingModel::advance_ns`] completes every request whose
///   deadline has passed and [`SharedTimingModel::take_events`] reports the
///   completed count since the last call;
/// - [`TimedQosAdapter::drain_completions`] yields the deterministic
///   `ready_ns` breakdown for evidence/timeline recording.
///
/// Determinism: every admission re-plans the wrapped model over the full
/// submitted stream, so results are identical to a single offline
/// [`QosModel::plan`] over all transactions, for any submission interleaving
/// (the completed prefix is skipped by position, never pruned, because
/// serialization state depends on it). The stream is kept in memory for the
/// lifetime of the adapter; evidence workloads are bounded.
pub struct TimedQosAdapter {
    model: Box<dyn QosModel>,
    state: Mutex<AdapterState>,
}

#[derive(Default)]
struct AdapterState {
    next_id: u64,
    now_ns: u64,
    /// Every submitted request, in submission order (plan input).
    submitted: Vec<QosRequest>,
    /// Number of completions already emitted (skip position in the plan).
    emitted: usize,
    /// Completed requests not yet drained.
    ready: Vec<QosCompletion>,
    /// Completions since the last `take_events`.
    events: u32,
    /// Earliest un-emitted `ready_ns`, if any.
    next_event: Option<u64>,
}

impl TimedQosAdapter {
    /// Wrap a QoS model in the runtime timed adapter.
    pub fn new(model: Box<dyn QosModel>) -> Self {
        Self {
            model,
            state: Mutex::new(AdapterState::default()),
        }
    }

    /// Current adapter clock (advanced externally).
    pub fn now_ns(&self) -> u64 {
        self.state.lock_or_recover().now_ns
    }

    /// Submit one fabric transaction of `bytes` at the adapter's current
    /// clock; returns the transaction id. A queue overflow propagates the
    /// wrapped model's [`OmniError::Busy`] and admits nothing.
    pub fn submit(&self, bytes: u64, priority: u8) -> OmniResult<u64> {
        let mut state = self.state.lock_or_recover();
        let id = state.next_id;
        state.next_id += 1;
        let arrival = state.now_ns;
        state
            .submitted
            .push(QosRequest::new(id, bytes, arrival).priority(priority));
        if let Err(error) = self.replan(&mut state) {
            state.submitted.pop();
            return Err(error);
        }
        Ok(id)
    }

    /// Deterministic completion breakdowns of all completed transactions
    /// since the last drain, in completion order.
    pub fn drain_completions(&self) -> Vec<QosCompletion> {
        std::mem::take(&mut self.state.lock_or_recover().ready)
    }

    /// Re-plan the wrapped model over the full submitted stream and emit
    /// every completion whose deadline has passed. Completions come in
    /// completion order, so the not-yet-emitted prefix ends at the first
    /// future deadline.
    fn replan(&self, state: &mut AdapterState) -> OmniResult<()> {
        let completions = self.model.plan(&state.submitted)?;
        let mut ready = std::mem::take(&mut state.ready);
        let mut index = state.emitted;
        while index < completions.len() && completions[index].ready_ns <= state.now_ns {
            state.events += 1;
            ready.push(completions[index]);
            index += 1;
        }
        state.emitted = index;
        state.ready = ready;
        state.next_event = completions
            .get(state.emitted)
            .map(|completion| completion.ready_ns);
        Ok(())
    }
}

impl crate::bus::timing_coordinator::SharedTimingModel for TimedQosAdapter {
    fn next_event_ns(&self) -> Option<u64> {
        self.state.lock_or_recover().next_event
    }

    fn advance_ns(&self, now_ns: u64) -> OmniResult<()> {
        let mut state = self.state.lock_or_recover();
        if now_ns <= state.now_ns {
            return Ok(());
        }
        state.now_ns = now_ns;
        self.replan(&mut state)
    }

    fn timing_kind(&self) -> crate::backend::timing::TimingKind {
        crate::backend::timing::TimingKind::Loose
    }

    fn take_events(&self) -> u32 {
        std::mem::take(&mut self.state.lock_or_recover().events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unconstrained_profile_has_zero_delay() {
        let model = DeterministicQos::new(QosProfile::unconstrained());
        let completions = model
            .plan(&[QosRequest::new(1, 64, 5), QosRequest::new(2, 128, 5)])
            .expect("plan");
        assert_eq!(completions.len(), 2);
        assert!(completions
            .iter()
            .all(|completion| completion.ready_ns == 5 && completion.service_ns == 0));
        assert_eq!(completions[0].id, 1);
        assert_eq!(completions[1].id, 2);
    }

    #[test]
    fn bandwidth_and_latency_break_down_service_time() {
        let profile = QosProfile::new(8, 120, 0, QosArbitration::Fifo);
        assert_eq!(profile.transfer_ns(64), 8);
        assert_eq!(profile.transfer_ns(65), 9, "ceil(65 / 8) = 9");
        assert_eq!(profile.service_ns(64), 128);
        let model = DeterministicQos::new(profile);
        let completions = model.plan(&[QosRequest::new(7, 64, 10)]).expect("plan");
        assert_eq!(
            completions,
            vec![QosCompletion {
                id: 7,
                arrival_ns: 10,
                start_ns: 10,
                ready_ns: 138,
                latency_ns: 120,
                transfer_ns: 8,
                service_ns: 128,
                queue_delay_ns: 0,
            }]
        );
    }

    #[test]
    fn fifo_queues_arrivals_and_reports_queue_delay() {
        let profile = QosProfile::new(10, 0, 0, QosArbitration::Fifo);
        let model = DeterministicQos::new(profile);
        let completions = model
            .plan(&[
                QosRequest::new(1, 100, 0), // 10 ns
                QosRequest::new(2, 50, 10), // arrives at completion time, starts at 10
                QosRequest::new(3, 20, 15), // queued behind #2 until 15+? #2 ready 15
            ])
            .expect("plan");
        assert_eq!(completions.len(), 3);
        assert_eq!(completions[0].id, 1);
        assert_eq!(completions[0].ready_ns, 10);
        assert_eq!(completions[1].id, 2);
        assert_eq!(completions[1].start_ns, 10);
        assert_eq!(completions[1].ready_ns, 15);
        assert_eq!(completions[2].id, 3);
        assert_eq!(completions[2].start_ns, 15);
        assert_eq!(completions[2].queue_delay_ns, 0);

        // Request 3 arrives strictly before the active completion at 10.
        let queued = model
            .plan(&[
                QosRequest::new(1, 100, 0), // 10 ns
                QosRequest::new(3, 20, 5),  // waiting
            ])
            .expect("plan");
        assert_eq!(queued[1].id, 3);
        assert_eq!(queued[1].start_ns, 10);
        assert_eq!(queued[1].queue_delay_ns, 5);
        assert_eq!(queued[1].ready_ns, 12);
    }

    #[test]
    fn strict_priority_reorders_waiting_requests() {
        let profile = QosProfile::new(10, 0, 0, QosArbitration::StrictPriority);
        let model = DeterministicQos::new(profile);
        let completions = model
            .plan(&[
                QosRequest::new(1, 100, 0),            // active: ready 10
                QosRequest::new(2, 50, 1),             // low priority waiting
                QosRequest::new(3, 50, 2).priority(5), // high priority waiting
            ])
            .expect("plan");
        let ids: Vec<u64> = completions.iter().map(|completion| completion.id).collect();
        assert_eq!(ids, vec![1, 3, 2]);
        assert_eq!(completions[1].start_ns, 10);
        assert_eq!(completions[1].ready_ns, 15);
        assert_eq!(completions[2].start_ns, 15);
        assert_eq!(completions[2].ready_ns, 20);
        assert_eq!(completions[2].queue_delay_ns, 14);
    }

    #[test]
    fn queue_depth_returns_busy_on_overflow() {
        let profile = QosProfile::new(10, 0, 1, QosArbitration::Fifo);
        let model = DeterministicQos::new(profile);
        // One active + one waiting is within the depth.
        assert!(model
            .plan(&[QosRequest::new(1, 100, 0), QosRequest::new(2, 10, 1),])
            .is_ok());
        // One active + two waiting exceeds depth 1.
        let error = model
            .plan(&[
                QosRequest::new(1, 100, 0),
                QosRequest::new(2, 10, 1),
                QosRequest::new(3, 10, 2),
            ])
            .expect_err("queue overflow");
        assert!(matches!(error, OmniError::Busy(_)), "{error}");
        assert!(error.to_string().contains("queue overflow"), "{error}");
    }

    #[test]
    fn adapter_advances_deadlines_and_reports_completions() {
        use crate::bus::timing_coordinator::SharedTimingModel;
        // 8 GB/s + 120 ns latency: 64 B => service 128 ns.
        let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(QosProfile::new(
            8,
            120,
            0,
            QosArbitration::Fifo,
        ))));
        assert_eq!(adapter.next_event_ns(), None);
        let first = adapter.submit(64, 0).expect("submit");
        assert_eq!(first, 0);
        assert_eq!(adapter.next_event_ns(), Some(128));
        assert_eq!(adapter.take_events(), 0, "not advanced past the deadline");
        adapter.advance_ns(128).expect("advance");
        assert_eq!(adapter.take_events(), 1);
        assert_eq!(adapter.next_event_ns(), None);
        let completions = adapter.drain_completions();
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].ready_ns, 128);
        assert_eq!(completions[0].latency_ns, 120);
        assert_eq!(completions[0].transfer_ns, 8);
        assert_eq!(completions[0].queue_delay_ns, 0);
        // Drain clears; a second drain is empty.
        assert!(adapter.drain_completions().is_empty());
    }

    #[test]
    fn adapter_queues_fifo_requests_until_advanced() {
        use crate::bus::timing_coordinator::SharedTimingModel;
        let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(QosProfile::new(
            10,
            0,
            0,
            QosArbitration::Fifo,
        ))));
        adapter.submit(100, 0).expect("first"); // ready at 10
        adapter.submit(50, 0).expect("second"); // ready at 15
        adapter.advance_ns(10).expect("advance");
        assert_eq!(adapter.take_events(), 1);
        let completions = adapter.drain_completions();
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].id, 0);
        adapter.advance_ns(15).expect("advance");
        assert_eq!(adapter.take_events(), 1);
        let completions = adapter.drain_completions();
        assert_eq!(completions[0].id, 1);
        assert_eq!(completions[0].start_ns, 10);
        assert_eq!(completions[0].queue_delay_ns, 10);
        assert_eq!(completions[0].ready_ns, 15);
    }

    #[test]
    fn adapter_matches_one_shot_plan_for_any_interleaving() {
        use crate::bus::timing_coordinator::SharedTimingModel;
        let profile = QosProfile::new(10, 0, 0, QosArbitration::StrictPriority);
        let requests = [
            (100u64, 0u8), // active, ready 10
            (50u64, 1u8),  // low priority waiting
            (50u64, 5u8),  // high priority waiting
        ];
        let model = DeterministicQos::new(profile);
        let one_shot: Vec<QosCompletion> = model
            .plan(
                &requests
                    .iter()
                    .enumerate()
                    .map(|(index, (bytes, priority))| {
                        QosRequest::new(index as u64, *bytes, 0).priority(*priority)
                    })
                    .collect::<Vec<_>>(),
            )
            .expect("plan");
        let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(profile)));
        for (bytes, priority) in requests {
            adapter.submit(bytes, priority).expect("submit");
        }
        adapter.advance_ns(u64::MAX).expect("advance all");
        let incremental = adapter.drain_completions();
        assert_eq!(incremental, one_shot, "incremental == one-shot plan");
        assert_eq!(adapter.take_events(), 3);
    }

    #[test]
    fn adapter_propagates_busy_on_queue_overflow() {
        use crate::bus::timing_coordinator::SharedTimingModel;
        let adapter = TimedQosAdapter::new(Box::new(DeterministicQos::new(QosProfile::new(
            10,
            0,
            1,
            QosArbitration::Fifo,
        ))));
        adapter.submit(100, 0).expect("active");
        adapter.submit(10, 0).expect("one waiting fits");
        let error = adapter.submit(10, 0).expect_err("overflow");
        assert!(matches!(error, OmniError::Busy(_)), "{error}");
        assert!(error.to_string().contains("queue overflow"), "{error}");
        // The rejected transaction was not admitted.
        assert_eq!(adapter.drain_completions().len(), 0);
        adapter.advance_ns(u64::MAX).expect("advance");
        assert_eq!(adapter.take_events(), 2);
    }

    #[test]
    fn plan_is_deterministic_across_input_order_ties() {
        let profile = QosProfile::new(4, 10, 0, QosArbitration::StrictPriority);
        let model = DeterministicQos::new(profile);
        let requests = vec![
            QosRequest::new(1, 8, 0).priority(1),
            QosRequest::new(2, 8, 0).priority(9),
            QosRequest::new(3, 8, 0).priority(1),
        ];
        let first = model.plan(&requests).expect("plan");
        let second = model.plan(&requests).expect("plan");
        assert_eq!(first, second);
        let ids: Vec<u64> = first.iter().map(|completion| completion.id).collect();
        assert_eq!(ids, vec![2, 1, 3]);
    }
}
