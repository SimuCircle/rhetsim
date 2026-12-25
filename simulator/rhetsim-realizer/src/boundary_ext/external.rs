use super::*;

mod boundary;
mod events;
mod memory;

pub use boundary::ExternalWindowView;

/// Runtime boundary for an external simulator domain.
///
/// The boundary owns the connection/client, negotiated windows/IRQs, pending
/// event results, IRQ latch state, local side A memory bus handle, checker and
/// metrics. Side-A window views and the boundary object share one
/// [`ExternalBoundaryShared`] state.
pub(crate) struct ExternalBoundaryShared {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    capabilities: BoundaryCapabilities,
    adapter: String,
    inner: Mutex<ExternalInner>,
}

/// Pieces produced when constructing an external-domain boundary.
pub struct ExternalDomainBuild {
    /// Boundary object owned by the platform.
    pub boundary: ExternalDomainBoundary,
    /// Side-A window views (runtime-only units mapped onto the side A bus).
    pub window_views: Vec<ExternalWindowView>,
    /// Shared state handle used by the realizer for IRQ/bus binding.
    pub(crate) shared: Arc<ExternalBoundaryShared>,
}

/// Runtime boundary handle for an external simulator domain.
pub struct ExternalDomainBoundary {
    shared: Arc<ExternalBoundaryShared>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalFaultKind {
    InvalidState,
    ProtocolError,
    Timeout,
}

impl ExternalFaultKind {
    fn name(self) -> &'static str {
        match self {
            Self::InvalidState => "invalid_state",
            Self::ProtocolError => "protocol_error",
            Self::Timeout => "timeout",
        }
    }

    fn canonical_detail(self) -> &'static str {
        match self {
            Self::InvalidState => "external boundary invalid state",
            Self::ProtocolError => "external protocol error",
            Self::Timeout => "external adapter timeout",
        }
    }
}

#[derive(Debug, Clone)]
struct ExternalFault {
    kind: ExternalFaultKind,
    message: String,
    canonical: String,
}

fn canonical_error_label(error: &RhetError) -> &'static str {
    match error {
        RhetError::Timeout(_) => "timeout",
        RhetError::ProtocolError(_) => "protocol_error",
        RhetError::Io(_) => "io_error",
        RhetError::InvalidState(_) => "invalid_state",
        RhetError::InvalidConfig(_) => "invalid_config",
        RhetError::RealizeFailed(_) => "realize_failed",
        RhetError::AddressNotMapped(_) => "address_not_mapped",
        RhetError::PermissionDenied(_) => "permission_denied",
        RhetError::TargetOff(_) => "target_off",
        RhetError::NotSupported(_) => "not_supported",
        _ => "error",
    }
}

#[derive(Clone)]
struct ExternalIrqState {
    id: String,
    line: u32,
    kind: IrqKind,
    irq_line: Option<IrqLine>,
    latched: bool,
}

#[derive(Debug, Default, Clone)]
struct ExternalMetrics {
    counters: BTreeMap<String, u64>,
}

impl ExternalMetrics {
    fn bump(&mut self, name: &str) {
        self.add(name, 1);
    }

    fn add(&mut self, name: &str, value: u64) {
        if value != 0 {
            *self.counters.entry(name.to_string()).or_default() += value;
        }
    }

    fn snapshot(&self) -> Vec<(String, u64)> {
        let mut out = self.counters.clone();
        for name in [
            "handshake_ok",
            "handshake_failed",
            "mem_read",
            "mem_write",
            "mem_atomic",
            "mem_read_bytes",
            "mem_write_bytes",
            "sync",
            "events_received",
            "events_applied",
            "events_dropped",
            "irq_raise",
            "irq_lower",
            "irq_pulse",
            "protocol_errors",
            "timeouts",
            "faults",
        ] {
            out.entry(name.to_string()).or_insert(0);
        }
        out.into_iter().collect()
    }
}

struct ExternalInner {
    id: BoundaryId,
    connect: ExternalConnectConfig,
    hello: ExternalHelloRequest,
    state: BoundaryState,
    power_states: [DomainPowerState; 2],
    client: Option<ExternalClient>,
    epoch: u32,
    fault: Option<ExternalFault>,
    time_ns: u64,
    last_sync: Option<(u32, u64)>,
    next_event_ns: Option<u64>,
    event_results: Vec<EventResult>,
    event_results_bytes: usize,
    next_write_id: u64,
    windows: Vec<WindowDesc>,
    irqs: Vec<ExternalIrqState>,
    local_bus: Option<Arc<MemBus>>,
    checker: Option<Arc<dyn Checker>>,
    timeline: Option<TimelineHandle>,
    metrics: ExternalMetrics,
    adapter_name: Option<String>,
    adapter_version: Option<String>,
    protocol_version: u32,
}

fn endpoint_scheme(endpoint: Option<&str>) -> &'static str {
    match endpoint.map(str::trim) {
        None => "inproc",
        Some("stdio") => "stdio",
        Some("inproc") => "inproc",
        Some(raw) if raw.starts_with("unix:") => "unix",
        Some(_) => "invalid",
    }
}

fn atomic_op_name(op: AtomicOp) -> &'static str {
    match op {
        AtomicOp::Swap => "swap",
        AtomicOp::Add => "add",
        AtomicOp::Xor => "xor",
        AtomicOp::And => "and",
        AtomicOp::Or => "or",
        AtomicOp::Min => "min",
        AtomicOp::Max => "max",
        AtomicOp::MinU => "minu",
        AtomicOp::MaxU => "maxu",
    }
}

fn atomic_width_mask(access_size: u32) -> u64 {
    let bits = access_size.saturating_mul(8);
    if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    }
}

fn atomic_op_from_name(name: &str) -> Option<AtomicOp> {
    match name {
        "swap" => Some(AtomicOp::Swap),
        "add" => Some(AtomicOp::Add),
        "xor" => Some(AtomicOp::Xor),
        "and" => Some(AtomicOp::And),
        "or" => Some(AtomicOp::Or),
        "min" => Some(AtomicOp::Min),
        "max" => Some(AtomicOp::Max),
        "minu" => Some(AtomicOp::MinU),
        "maxu" => Some(AtomicOp::MaxU),
        _ => None,
    }
}

fn mem_access_size_from_wire(size: u32) -> Option<MemAccessSize> {
    match size {
        1 => Some(MemAccessSize::U8),
        2 => Some(MemAccessSize::U16),
        4 => Some(MemAccessSize::U32),
        8 => Some(MemAccessSize::U64),
        _ => None,
    }
}

fn event_error_status(error: &RhetError) -> ResponseStatus {
    match error {
        RhetError::AddressNotMapped(_) => ResponseStatus::Unmapped,
        RhetError::PermissionDenied(_) => ResponseStatus::PermissionDenied,
        RhetError::TargetOff(_) => ResponseStatus::TargetOff,
        RhetError::InvalidState(_) => ResponseStatus::InvalidState,
        RhetError::NotSupported(_) => ResponseStatus::NotSupported,
        RhetError::ProtocolError(_) => ResponseStatus::ProtocolError,
        RhetError::Timeout(_) => ResponseStatus::InternalError,
        _ => ResponseStatus::InternalError,
    }
}

impl ExternalInner {
    fn new(
        id: BoundaryId,
        connect: ExternalConnectConfig,
        hello: ExternalHelloRequest,
        timeline: Option<TimelineHandle>,
    ) -> Self {
        let windows = hello.windows.clone();
        let irqs = hello
            .irqs
            .iter()
            .map(|irq| ExternalIrqState {
                id: irq.id.clone(),
                line: irq.line,
                kind: irq.kind,
                irq_line: None,
                latched: false,
            })
            .collect();
        let protocol_version = hello.protocol_version;
        Self {
            id,
            connect,
            hello,
            state: BoundaryState::Created,
            power_states: [DomainPowerState::On; 2],
            client: None,
            epoch: 0,
            fault: None,
            time_ns: 0,
            last_sync: None,
            next_event_ns: None,
            event_results: Vec::new(),
            event_results_bytes: 0,
            next_write_id: 1,
            windows,
            irqs,
            local_bus: None,
            checker: None,
            timeline,
            metrics: ExternalMetrics::default(),
            adapter_name: None,
            adapter_version: None,
            protocol_version,
        }
    }

    fn timeline_event(&self, time_ns: u64, kind: &str, detail: String) {
        if let Some(timeline) = &self.timeline {
            let mut timeline = timeline.lock_or_recover();
            timeline.record(time_ns, ClockDomain::Sim, kind, detail);
        }
    }

    fn timeline_observed(&self, time_ns: u64, kind: &str, detail: String) {
        if let Some(timeline) = &self.timeline {
            let mut timeline = timeline.lock_or_recover();
            timeline.record_observed(time_ns, ClockDomain::Sim, kind, detail);
        }
    }

    fn checker_violation(&self, rule: &'static str, addr: u64, detail: String) {
        if let Some(checker) = &self.checker {
            checker.record(Violation {
                rule,
                addr,
                size: MemAccessSize::U8,
                kind: MemAccessKind::Read,
                initiator: 0,
                detail: detail.clone(),
            });
        }
        self.timeline_event(
            self.time_ns,
            "boundary.ext.checker",
            format!(
                "boundary={} epoch={} rule={rule} addr={addr:#x} detail={detail}",
                self.id, self.epoch
            ),
        );
    }

    fn fault_error(&self) -> Option<RhetError> {
        self.fault.as_ref().map(|fault| match fault.kind {
            ExternalFaultKind::Timeout => RhetError::Timeout(fault.message.clone()),
            ExternalFaultKind::ProtocolError => RhetError::ProtocolError(fault.message.clone()),
            ExternalFaultKind::InvalidState => RhetError::InvalidState(format!(
                "boundary '{}' faulted: {}",
                self.id, fault.message
            )),
        })
    }

    fn record_fault(&mut self, error: RhetError) -> RhetError {
        let (kind, message) = match &error {
            RhetError::Timeout(message) => {
                self.metrics.bump("timeouts");
                (ExternalFaultKind::Timeout, message.clone())
            }
            RhetError::ProtocolError(message) => {
                self.metrics.bump("protocol_errors");
                (ExternalFaultKind::ProtocolError, message.clone())
            }
            RhetError::Io(error) => {
                self.metrics.bump("protocol_errors");
                (
                    ExternalFaultKind::ProtocolError,
                    format!("external transport I/O error: {error}"),
                )
            }
            RhetError::InvalidState(message) => {
                self.metrics.bump("protocol_errors");
                (ExternalFaultKind::ProtocolError, message.clone())
            }
            other => {
                self.metrics.bump("protocol_errors");
                (ExternalFaultKind::InvalidState, other.to_string())
            }
        };
        self.metrics.bump("faults");
        let canonical = kind.canonical_detail().to_string();
        self.fault = Some(ExternalFault {
            kind,
            message: message.clone(),
            canonical: canonical.clone(),
        });
        self.client = None;
        self.clear_event_results();
        self.last_sync = None;
        self.next_event_ns = None;
        self.lower_level_irqs("fault");
        self.checker_violation(
            if kind == ExternalFaultKind::Timeout {
                "external_timeout"
            } else {
                "external_fault"
            },
            0,
            canonical.clone(),
        );
        self.timeline_event(
            self.time_ns,
            "boundary.ext.fault",
            format!(
                "boundary={} epoch={} fault_kind={} fault={canonical}",
                self.id,
                self.epoch,
                kind.name()
            ),
        );
        match kind {
            ExternalFaultKind::Timeout => RhetError::Timeout(message),
            ExternalFaultKind::ProtocolError => RhetError::ProtocolError(message),
            ExternalFaultKind::InvalidState => {
                RhetError::InvalidState(format!("boundary '{}' faulted: {message}", self.id))
            }
        }
    }

    fn lower_level_irqs(&mut self, reason: &str) {
        let mut lowered = Vec::new();
        for irq in &mut self.irqs {
            if irq.kind == IrqKind::Level && irq.latched {
                irq.latched = false;
                if let Some(line) = &irq.irq_line {
                    let _ = line.lower();
                }
                self.metrics.bump("irq_lower");
                lowered.push((irq.id.clone(), irq.line));
            }
        }
        for (irq_id, line) in lowered {
            self.timeline_event(
                self.time_ns,
                "boundary.ext.irq",
                format!(
                    "boundary={} epoch={} irq={irq_id} line={line} action=lower reason={reason}",
                    self.id, self.epoch
                ),
            );
        }
    }

    fn ensure_healthy(&self) -> RhetResult<()> {
        if let Some(error) = self.fault_error() {
            return Err(error);
        }
        Ok(())
    }

    fn side_power_off(&self) -> Option<DomainPowerState> {
        self.power_states
            .into_iter()
            .find(|state| *state != DomainPowerState::On)
    }

    fn ensure_armed(&self) -> RhetResult<()> {
        self.ensure_healthy()?;
        if self.state != BoundaryState::Armed {
            return Err(RhetError::InvalidState(format!(
                "boundary '{}' is not armed",
                self.id
            )));
        }
        if let Some(state) = self.side_power_off() {
            return Err(RhetError::TargetOff(format!(
                "boundary '{}' side a domain is {}",
                self.id,
                state.name()
            )));
        }
        Ok(())
    }

    fn clear_event_results(&mut self) {
        self.event_results.clear();
        self.event_results_bytes = 0;
    }

    fn take_event_results(&mut self) -> Vec<EventResult> {
        self.event_results_bytes = 0;
        std::mem::take(&mut self.event_results)
    }

    fn restore_event_results(&mut self, results: Vec<EventResult>) {
        for result in results {
            let _ = self.push_event_result(result);
        }
    }

    fn next_event_deadline(&self) -> Option<u64> {
        if self.state != BoundaryState::Armed || self.fault.is_some() {
            return None;
        }
        self.next_event_ns.filter(|next| *next > self.time_ns)
    }

    fn client_call<T>(
        &mut self,
        call: impl FnOnce(&mut ExternalClient) -> RhetResult<T>,
    ) -> RhetResult<T> {
        let result = self.client.as_mut().map(call);
        match result {
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => Err(self.record_fault(error)),
            None => Err(RhetError::InvalidState(format!(
                "boundary '{}' has no active transport",
                self.id
            ))),
        }
    }

    fn status_error(
        &mut self,
        status: ResponseStatus,
        detail: Option<String>,
        offset: u64,
    ) -> RhetError {
        let detail_or = |fallback: &str| {
            detail
                .as_deref()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| fallback.to_string())
        };
        let error = match status {
            ResponseStatus::Ok => RhetError::Internal("external ok status mapped to error".into()),
            ResponseStatus::Unmapped => RhetError::AddressNotMapped(offset),
            ResponseStatus::PermissionDenied => {
                RhetError::PermissionDenied(detail_or("external adapter denied access"))
            }
            ResponseStatus::TargetOff => RhetError::TargetOff(detail_or("external target is off")),
            ResponseStatus::InvalidState => {
                RhetError::InvalidState(detail_or("external adapter invalid state"))
            }
            ResponseStatus::NotSupported => RhetError::NotSupported("external adapter operation"),
            ResponseStatus::ProtocolError => {
                RhetError::ProtocolError(detail_or("external adapter protocol error"))
            }
            ResponseStatus::InternalError => {
                RhetError::Internal(detail_or("external adapter internal error"))
            }
        };
        if status == ResponseStatus::ProtocolError {
            self.record_fault(error)
        } else {
            error
        }
    }

    fn arm(&mut self) -> RhetResult<()> {
        self.ensure_healthy()?;
        self.last_sync = None;
        if self.state == BoundaryState::Armed {
            return Err(RhetError::InvalidState(format!(
                "boundary '{}' is already armed",
                self.id
            )));
        }
        let rearm_from_quiesced = self.state == BoundaryState::Quiesced;
        if let Some(missing) = self.irqs.iter().find(|irq| irq.irq_line.is_none()) {
            return Err(RhetError::RealizeFailed(format!(
                "boundary '{}': external irq '{}' sink line is not bound",
                self.id, missing.id
            )));
        }
        if self.client.is_none() {
            match connect_transport(&self.connect) {
                Ok(transport) => self.client = Some(ExternalClient::new(transport)),
                Err(error) => {
                    self.metrics.bump("handshake_failed");
                    if matches!(error, RhetError::Timeout(_)) {
                        self.metrics.bump("timeouts");
                    }
                    self.timeline_event(
                        self.time_ns,
                        "boundary.ext.arm_failed",
                        format!(
                            "boundary={} epoch={} error={}",
                            self.id,
                            self.epoch,
                            canonical_error_label(&error)
                        ),
                    );
                    return Err(error);
                }
            }
        }
        if rearm_from_quiesced {
            self.epoch = match self.epoch.checked_add(1) {
                Some(epoch) => epoch,
                None => {
                    let error =
                        RhetError::ProtocolError("external handshake epoch overflow".into());
                    return Err(self.record_fault(error));
                }
            };
        }
        let mut hello = self.hello.clone();
        hello.epoch = self.epoch;
        hello.time_ns = self.time_ns;
        hello.event_results = self.take_event_results();
        let result = self
            .client
            .as_mut()
            .map(|client| client.handshake(&hello))
            .unwrap_or_else(|| {
                Err(RhetError::InvalidState(format!(
                    "boundary '{}' has no active transport",
                    self.id
                )))
            });
        match result {
            Ok(response) => {
                let ExternalHelloResponse {
                    events,
                    next_event_ns,
                    adapter_name,
                    adapter_version,
                    protocol_version,
                    ..
                } = response;
                self.adapter_name = adapter_name;
                self.adapter_version = adapter_version;
                self.protocol_version = protocol_version.unwrap_or(1);
                self.next_event_ns = next_event_ns;
                if let Err(error) = self.apply_events_or_fault(events) {
                    self.client = None;
                    self.state = BoundaryState::Created;
                    return Err(error);
                }
                self.metrics.bump("handshake_ok");
                self.state = BoundaryState::Armed;
                self.timeline_event(
                    self.time_ns,
                    "boundary.ext.arm",
                    format!(
                        "boundary={} epoch={} adapter={} name={} version={} protocol={} windows={} irqs={}",
                        self.id,
                        self.epoch,
                        self.connect.adapter,
                        self.adapter_name.as_deref().unwrap_or("-"),
                        self.adapter_version.as_deref().unwrap_or("-"),
                        self.protocol_version,
                        self.windows.len(),
                        self.irqs.len()
                    ),
                );
                Ok(())
            }
            Err(error) => {
                let pending = std::mem::take(&mut hello.event_results);
                self.restore_event_results(pending);
                self.metrics.bump("handshake_failed");
                if matches!(error, RhetError::Timeout(_)) {
                    self.metrics.bump("timeouts");
                }
                if matches!(error, RhetError::ProtocolError(_)) {
                    self.metrics.bump("protocol_errors");
                }
                self.client = None;
                self.state = BoundaryState::Created;
                self.timeline_event(
                    self.time_ns,
                    "boundary.ext.arm_failed",
                    format!(
                        "boundary={} epoch={} error={}",
                        self.id,
                        self.epoch,
                        canonical_error_label(&error)
                    ),
                );
                Err(error)
            }
        }
    }

    fn quiesce(&mut self) -> RhetResult<()> {
        self.ensure_healthy()?;
        if self.state != BoundaryState::Armed {
            return Err(RhetError::InvalidState(format!(
                "boundary '{}' is not armed",
                self.id
            )));
        }
        let time_ns = self.time_ns;
        let call = self.client.as_mut().map(ExternalClient::quiesce);
        let response = match call {
            Some(Ok(response)) => response,
            Some(Err(error)) => return Err(self.record_fault(error)),
            None => {
                return Err(RhetError::InvalidState(format!(
                    "boundary '{}' has no armed transport",
                    self.id
                )))
            }
        };
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = None;
        self.lower_level_irqs("quiesce");
        self.state = BoundaryState::Quiesced;
        self.metrics.bump("quiesce");
        self.timeline_event(
            time_ns,
            "boundary.ext.quiesce",
            format!("boundary={} epoch={}", self.id, self.epoch),
        );
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        if let Some(error) = self.fault_error() {
            return Err(error);
        }
        let time_ns = self.time_ns;
        if self.client.is_none() {
            self.clear_event_results();
            self.lower_level_irqs("reset");
            self.last_sync = None;
            self.next_event_ns = None;
            self.power_states = [DomainPowerState::On; 2];
            self.state = BoundaryState::Created;
            return Ok(());
        }
        let next_epoch = match self.epoch.checked_add(1) {
            Some(epoch) => epoch,
            None => {
                let error = RhetError::ProtocolError("external handshake epoch overflow".into());
                return Err(self.record_fault(error));
            }
        };
        // Reset clears pending results from the old epoch; events delivered in
        // the reset response are applied below and their new receipts remain
        // queued for the next request.
        self.clear_event_results();
        let call = self.client.as_mut().map(|client| client.reset(next_epoch));
        let response = match call {
            Some(Ok(response)) => response,
            Some(Err(error)) => {
                self.clear_event_results();
                self.lower_level_irqs("reset");
                self.last_sync = None;
                self.next_event_ns = None;
                self.power_states = [DomainPowerState::On; 2];
                self.state = BoundaryState::Created;
                return Err(self.record_fault(error));
            }
            None => {
                self.state = BoundaryState::Created;
                return Ok(());
            }
        };
        if let Err(error) = self.apply_events_or_fault(response.events) {
            self.state = BoundaryState::Created;
            return Err(error);
        }
        self.next_event_ns = None;
        self.lower_level_irqs("reset");
        self.last_sync = None;
        self.epoch = next_epoch;
        self.power_states = [DomainPowerState::On; 2];
        self.state = BoundaryState::Created;
        self.metrics.bump("reset");
        self.timeline_event(
            time_ns,
            "boundary.ext.reset",
            format!("boundary={} epoch={next_epoch}", self.id),
        );
        Ok(())
    }

    fn shutdown(&mut self) -> RhetResult<()> {
        let time_ns = self.time_ns;
        let pending = if self.client.is_some() {
            self.take_event_results()
        } else {
            Vec::new()
        };
        let call = self
            .client
            .as_mut()
            .map(|client| client.shutdown_with_results(pending));
        let result = match call {
            Some(Ok(response)) => {
                let apply = self.apply_events(response.events);
                self.next_event_ns = response.next_event_ns;
                apply
            }
            Some(Err(error)) => Err(error),
            None => Ok(()),
        };
        self.lower_level_irqs("shutdown");
        self.client = None;
        self.clear_event_results();
        self.last_sync = None;
        self.next_event_ns = None;
        self.fault = None;
        self.power_states = [DomainPowerState::On; 2];
        self.state = BoundaryState::Created;
        if result.is_ok() {
            self.metrics.bump("shutdown");
            self.timeline_event(
                time_ns,
                "boundary.ext.shutdown",
                format!("boundary={} epoch={}", self.id, self.epoch),
            );
        }
        result
    }

    fn sync_time(&mut self, time_ns: u64) -> RhetResult<()> {
        if let Some(error) = self.fault_error() {
            return Err(error);
        }
        if self.state != BoundaryState::Armed {
            return Ok(());
        }
        if self.last_sync == Some((self.epoch, time_ns)) {
            return Ok(());
        }
        if time_ns < self.time_ns {
            let error = RhetError::ProtocolError(format!(
                "boundary '{}' sync time {time_ns} went backwards from {}",
                self.id, self.time_ns
            ));
            return Err(self.record_fault(error));
        }
        let results = self.take_event_results();
        let call = self
            .client
            .as_mut()
            .map(|client| client.sync(time_ns, results));
        let response = match call {
            Some(Ok(response)) => response,
            Some(Err(error)) => return Err(self.record_fault(error)),
            None => {
                return Err(RhetError::InvalidState(format!(
                    "boundary '{}' has no active transport",
                    self.id
                )))
            }
        };
        self.apply_events_or_fault(response.events)?;
        self.next_event_ns = response.next_event_ns;
        self.time_ns = time_ns;
        self.metrics.bump("sync");
        if response.status != ResponseStatus::Ok {
            return Err(self.status_error(response.status, response.detail, 0));
        }
        self.last_sync = Some((self.epoch, time_ns));
        Ok(())
    }
}
