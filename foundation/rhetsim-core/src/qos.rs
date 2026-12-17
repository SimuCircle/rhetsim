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
