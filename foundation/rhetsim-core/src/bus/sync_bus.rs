//! SyncBus — 时序同步总线
//!
//! 协调混合精度仿真中不同 TimingModel 的全局时序。参与者按 UnitId 注册，
//! 运行时通过 `Unit::timing_model()` 绑定到具体 Unit；调度器按最小的
//! `next_event_ns` 推进虚拟时间。

use crate::backend::timing::TimingKind;
use crate::checker::{Checker, Violation};
use crate::error::{RhetError, RhetResult};
use crate::mem::{MemAccessKind, MemAccessSize};
use crate::sync::MutexExt;
use crate::time::{ClockDomain, TimelineHandle};
use crate::unit::{Unit, UnitId};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// 参与全局时序同步的 Unit
pub struct SyncParticipant {
    /// 参与同步的 Unit ID
    pub unit_id: UnitId,
}

/// 时序同步总线
pub struct SyncBus {
    /// 总线 ID
    pub id: String,
    /// 参与同步的 Unit 列表
    pub participants: Vec<SyncParticipant>,
    /// 时间量子（纳秒）
    pub time_quantum_ns: u64,
    current_time_ns: u64,
    /// Deterministic participant order: insertion order of bind/add.
    order: Vec<UnitId>,
    bindings: BTreeMap<UnitId, Arc<Mutex<Box<dyn Unit>>>>,
    timeline: Option<TimelineHandle>,
    checker: Option<Arc<dyn Checker>>,
}

impl SyncBus {
    /// 创建指定时间量子的同步总线
    pub fn new(id: impl Into<String>, time_quantum_ns: u64) -> Self {
        Self {
            id: id.into(),
            participants: Vec::new(),
            time_quantum_ns,
            current_time_ns: 0,
            order: Vec::new(),
            bindings: BTreeMap::new(),
            timeline: None,
            checker: None,
        }
    }

    /// Attach a checker. Backwards time advances are recorded as
    /// `timing_backwards` violations (the advance still fails).
    pub fn set_checker(&mut self, checker: Arc<dyn Checker>) {
        self.checker = Some(checker);
    }

    /// The attached checker, if any.
    pub fn checker(&self) -> Option<&Arc<dyn Checker>> {
        self.checker.as_ref()
    }

    /// Attach a deterministic timeline. Advance events are recorded on it.
    pub fn set_timeline(&mut self, timeline: Option<TimelineHandle>) {
        self.timeline = timeline;
    }

    /// The attached timeline, if any.
    pub fn timeline(&self) -> Option<&TimelineHandle> {
        self.timeline.as_ref()
    }

    /// 注册一个同步参与者
    pub fn add_participant(&mut self, unit_id: UnitId) {
        if !self.participants.iter().any(|p| p.unit_id == unit_id) {
            self.participants.push(SyncParticipant {
                unit_id: unit_id.clone(),
            });
        }
        self.track_order(unit_id);
    }

    /// 绑定一个已注册的 Unit。未在 participants 中注册的 Unit 会被忽略。
    pub fn bind_unit(&mut self, unit: Arc<Mutex<Box<dyn Unit>>>) {
        let id = {
            let guard = unit.lock_or_recover();
            guard.id().clone()
        };
        if self.participants.iter().any(|p| p.unit_id == id) {
            self.track_order(id.clone());
            self.bindings.insert(id, unit);
        }
    }

    /// 批量绑定已注册的 Unit。
    pub fn bind_units(&mut self, units: &[Arc<Mutex<Box<dyn Unit>>>]) {
        for unit in units {
            self.bind_unit(Arc::clone(unit));
        }
    }

    /// 添加并绑定一个 Unit（用于调度器自动构建时序总线）。
    pub fn add_unit(&mut self, unit: Arc<Mutex<Box<dyn Unit>>>) {
        let id = {
            let guard = unit.lock_or_recover();
            guard.id().clone()
        };
        if !self.participants.iter().any(|p| p.unit_id == id) {
            self.participants.push(SyncParticipant {
                unit_id: id.clone(),
            });
        }
        self.track_order(id.clone());
        self.bindings.insert(id, unit);
    }

    fn track_order(&mut self, id: UnitId) {
        if !self.order.contains(&id) {
            self.order.push(id);
        }
    }

    /// Bound units in deterministic insertion order.
    fn ordered_bindings(&self) -> impl Iterator<Item = &Arc<Mutex<Box<dyn Unit>>>> {
        self.order.iter().filter_map(|id| self.bindings.get(id))
    }

    /// 当前全局时间（纳秒）
    pub fn current_time_ns(&self) -> u64 {
        self.current_time_ns
    }

    /// 是否存在非 Untimed 的已绑定参与者。
    pub fn has_timed_participants(&self) -> bool {
        for unit in self.ordered_bindings() {
            let mut guard = unit.lock_or_recover();
            if let Some(model) = guard.capability_mut::<crate::unit::TimingModelCapability>() {
                if model.timing_kind() != TimingKind::Untimed {
                    return true;
                }
            }
        }
        false
    }

    /// 所有参与者中最早的绝对事件时间。
    pub fn next_event_ns(&self) -> Option<u64> {
        let mut next = None;
        for unit in self.ordered_bindings() {
            let mut guard = unit.lock_or_recover();
            let Some(model) = guard.capability_mut::<crate::unit::TimingModelCapability>() else {
                continue;
            };
            if model.timing_kind() == TimingKind::Untimed {
                continue;
            }
            let Some(event) = model.next_event_ns() else {
                continue;
            };
            next = Some(next.map_or(event, |current: u64| current.min(event)));
        }
        next
    }

    /// 推进到指定时间并通知所有已绑定参与者。
    ///
    /// Time is monotonic: moving backwards is rejected. Participants are
    /// notified in deterministic insertion order.
    pub fn advance_to(&mut self, now_ns: u64) -> RhetResult<()> {
        if now_ns < self.current_time_ns {
            let detail = format!(
                "sync bus '{}': time would move backwards ({} -> {} ns)",
                self.id, self.current_time_ns, now_ns
            );
            if let Some(checker) = &self.checker {
                let _ = checker.report(Violation {
                    rule: "timing_backwards",
                    addr: now_ns,
                    size: MemAccessSize::U64,
                    kind: MemAccessKind::Write,
                    initiator: 0,
                    detail: detail.clone(),
                });
            }
            return Err(RhetError::Internal(detail));
        }
        // Validate every participant before mutating any of them, so an
        // advance error cannot leave partial participant state behind.
        for unit in self.ordered_bindings() {
            let mut guard = unit.lock_or_recover();
            if let Some(model) = guard.capability_mut::<crate::unit::TimingModelCapability>() {
                model.validate_advance(now_ns)?;
            }
        }
        for unit in self.ordered_bindings() {
            let mut guard = unit.lock_or_recover();
            if let Some(model) = guard.capability_mut::<crate::unit::TimingModelCapability>() {
                model.advance(now_ns)?;
            }
        }
        self.current_time_ns = now_ns;
        if let Some(timeline) = &self.timeline {
            {
                let mut timeline = timeline.lock_or_recover();
                timeline.record(
                    now_ns,
                    ClockDomain::Sim,
                    "sync.advance",
                    format!(
                        "bus={} to={} participants={}",
                        self.id,
                        now_ns,
                        self.bindings.len()
                    ),
                );
            }
        }
        Ok(())
    }

    /// Take completion/IRQ events raised by every participant.
    pub fn take_events(&mut self) -> u32 {
        let mut events = 0u32;
        for unit in self.ordered_bindings() {
            let mut guard = unit.lock_or_recover();
            if let Some(model) = guard.capability_mut::<crate::unit::TimingModelCapability>() {
                events = events.saturating_add(model.take_events());
            }
        }
        events
    }

    /// 推进一个时间量子，并通知参与者。
    pub fn tick(&mut self) -> RhetResult<u64> {
        let next = self.current_time_ns.saturating_add(self.time_quantum_ns);
        self.advance_to(next)?;
        Ok(next)
    }

    /// 按最小 next-event 推进到 `deadline_ns`，返回经过的时间。
    pub fn run_until(&mut self, deadline_ns: u64) -> RhetResult<u64> {
        if deadline_ns <= self.current_time_ns {
            return Ok(0);
        }
        let start = self.current_time_ns;
        let mut idle = 0u32;

        while self.current_time_ns < deadline_ns {
            let now = self.current_time_ns;
            let target = match self.next_event_ns() {
                Some(event) if event > now => event.min(deadline_ns),
                Some(_) => now,
                None => deadline_ns,
            };

            if target > now {
                self.advance_to(target)?;
                idle = 0;
            } else {
                // An event is due now; let participants process it in `advance`.
                self.advance_to(now)?;
                idle += 1;
                if idle > 1024 {
                    return Err(RhetError::Internal(format!(
                        "sync bus '{}': participant made no progress at {now} ns",
                        self.id
                    )));
                }
            }
        }

        Ok(deadline_ns - start)
    }
}
