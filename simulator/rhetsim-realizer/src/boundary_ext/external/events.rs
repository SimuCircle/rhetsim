use super::*;

impl ExternalInner {
    pub(super) fn apply_events_or_fault(&mut self, events: Vec<Event>) -> RhetResult<()> {
        match self.apply_events(events) {
            Ok(()) => Ok(()),
            Err(error) => Err(self.record_fault(error)),
        }
    }

    pub(super) fn apply_events(&mut self, events: Vec<Event>) -> RhetResult<()> {
        self.metrics.add("events_received", events.len() as u64);
        for event in events {
            self.apply_event(event)?;
        }
        Ok(())
    }

    pub(super) fn push_event_result(&mut self, result: EventResult) -> RhetResult<()> {
        if self.event_results.len() >= MAX_EVENT_RESULTS {
            return Err(RhetError::ProtocolError(format!(
                "boundary '{}' event_results queue exceeds limit {MAX_EVENT_RESULTS}",
                self.id
            )));
        }
        let result_bytes = event_result_wire_len(&result)?;
        let total = self.event_results_bytes.checked_add(result_bytes).ok_or_else(|| {
            RhetError::ProtocolError(format!(
                "boundary '{}' event_results serialized size exceeds limit {MAX_EVENT_RESULTS_BYTES}",
                self.id
            ))
        })?;
        if total > MAX_EVENT_RESULTS_BYTES {
            return Err(RhetError::ProtocolError(format!(
                "boundary '{}' event_results serialized size {total} exceeds limit {MAX_EVENT_RESULTS_BYTES}",
                self.id
            )));
        }
        self.event_results_bytes = total;
        self.event_results.push(result);
        Ok(())
    }

    pub(super) fn apply_event(&mut self, event: Event) -> RhetResult<()> {
        match event {
            Event::LocalMem {
                id: event_id,
                time_ns,
                seq: _,
                window,
                offset,
                op,
                len,
                data,
                access_size,
                atomic_op,
                src,
                expected,
                new_value,
            } => self.apply_local_mem_event(
                event_id,
                time_ns,
                window,
                offset,
                &op,
                len,
                data.as_deref(),
                access_size,
                atomic_op.as_deref(),
                src,
                expected,
                new_value,
            ),
            Event::Irq {
                id: event_id,
                time_ns,
                seq: _,
                irq_id,
                action,
            } => self.apply_irq_event(event_id, time_ns, &irq_id, &action),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_local_mem_event(
        &mut self,
        event_id: u64,
        time_ns: u64,
        window_id: u32,
        offset: u64,
        op: &str,
        len: u32,
        data: Option<&str>,
        access_size: Option<u32>,
        atomic_op: Option<&str>,
        src: Option<u64>,
        expected: Option<u64>,
        new_value: Option<u64>,
    ) -> RhetResult<()> {
        let Some(window) = self
            .windows
            .iter()
            .find(|candidate| candidate.id == window_id)
            .cloned()
        else {
            let message = format!(
                "boundary '{}': event {} references unknown window {window_id}",
                self.id, event_id
            );
            self.checker_violation("external_protocol", offset, message.clone());
            return Err(RhetError::ProtocolError(message));
        };
        if window.side != WindowSide::B {
            let message = format!(
                "boundary '{}': event {} window {window_id} is not a side-b window",
                self.id, event_id
            );
            self.checker_violation("external_protocol", offset, message.clone());
            return Err(RhetError::ProtocolError(message));
        }
        if let Some(state) = self.side_power_off() {
            self.metrics.bump("events_dropped");
            self.checker_violation(
                "external_target_off",
                offset,
                format!(
                    "local_mem event {event_id} dropped: side a domain is {}",
                    state.name()
                ),
            );
            return self.push_event_result(EventResult {
                event_id,
                status: ResponseStatus::TargetOff,
                detail: Some("side a domain is not on".into()),
                data: None,
                old: None,
            });
        }
        let Some(bus) = self.local_bus.clone() else {
            let message = format!(
                "boundary '{}' has no side A memory bus for local_mem event {event_id}",
                self.id
            );
            self.checker_violation("external_protocol", offset, message.clone());
            return Err(RhetError::ProtocolError(message));
        };
        let width = match op {
            "atomic" => u64::from(access_size.unwrap_or(0)),
            _ => u64::from(len),
        };
        let Some(end) = offset.checked_add(width) else {
            self.metrics.bump("events_dropped");
            self.checker_violation(
                "external_unmapped",
                offset,
                format!("local_mem event {event_id} range overflows"),
            );
            return self.push_event_result(EventResult {
                event_id,
                status: ResponseStatus::Unmapped,
                detail: Some("event range overflows".into()),
                data: None,
                old: None,
            });
        };
        if end > window.size {
            self.metrics.bump("events_dropped");
            self.checker_violation(
                "external_unmapped",
                offset,
                format!(
                    "local_mem event {event_id} offset {offset:#x} len {width} exceeds window size {:#x}",
                    window.size
                ),
            );
            return self.push_event_result(EventResult {
                event_id,
                status: ResponseStatus::Unmapped,
                detail: Some("event range is outside the side-b window".into()),
                data: None,
                old: None,
            });
        }
        let Some(local_addr) = window.target_base.checked_add(offset) else {
            let message = format!(
                "boundary '{}': side-b window {window_id} target overflows",
                self.id
            );
            self.checker_violation("external_unmapped", offset, message.clone());
            return Err(RhetError::ProtocolError(message));
        };
        let result = match op {
            "read" => match bus.read_bytes(
                local_addr,
                len as usize,
                EXTERNAL_INITIATOR,
                SecurityWorld::Normal,
            ) {
                Ok(bytes) => EventResult {
                    event_id,
                    status: ResponseStatus::Ok,
                    detail: None,
                    data: Some(encode_hex(&bytes)),
                    old: None,
                },
                Err(error) => {
                    let status = event_error_status(&error);
                    self.metrics.bump("events_dropped");
                    self.checker_violation("external_local_mem", local_addr, error.to_string());
                    EventResult {
                        event_id,
                        status,
                        detail: Some(error.to_string()),
                        data: None,
                        old: None,
                    }
                }
            },
            "write" => {
                let bytes = decode_hex(data.unwrap_or(""))?;
                match bus.write_bytes(
                    local_addr,
                    &bytes,
                    EXTERNAL_INITIATOR,
                    SecurityWorld::Normal,
                ) {
                    Ok(()) => EventResult {
                        event_id,
                        status: ResponseStatus::Ok,
                        detail: None,
                        data: None,
                        old: None,
                    },
                    Err(error) => {
                        let status = event_error_status(&error);
                        self.metrics.bump("events_dropped");
                        self.checker_violation("external_local_mem", local_addr, error.to_string());
                        EventResult {
                            event_id,
                            status,
                            detail: Some(error.to_string()),
                            data: None,
                            old: None,
                        }
                    }
                }
            }
            "atomic" => {
                let Some(mem_size) = mem_access_size_from_wire(access_size.unwrap_or(0)) else {
                    let message = format!(
                        "boundary '{}': local_mem atomic event {event_id} has invalid access_size",
                        self.id
                    );
                    self.checker_violation("external_protocol", offset, message.clone());
                    return Err(RhetError::ProtocolError(message));
                };
                let access = if atomic_op == Some("cas") {
                    bus.atomic_cas(
                        local_addr,
                        mem_size,
                        expected.unwrap_or(0),
                        new_value.unwrap_or(0),
                        EXTERNAL_INITIATOR,
                        SecurityWorld::Normal,
                    )
                } else {
                    let Some(op) = atomic_op.and_then(atomic_op_from_name) else {
                        let message = format!(
                            "boundary '{}': local_mem atomic event {event_id} has invalid op",
                            self.id
                        );
                        self.checker_violation("external_protocol", offset, message.clone());
                        return Err(RhetError::ProtocolError(message));
                    };
                    bus.atomic_rmw(
                        local_addr,
                        mem_size,
                        op,
                        src.unwrap_or(0),
                        EXTERNAL_INITIATOR,
                        SecurityWorld::Normal,
                    )
                };
                match access {
                    Ok(old) => EventResult {
                        event_id,
                        status: ResponseStatus::Ok,
                        detail: None,
                        data: None,
                        old: Some(old & atomic_width_mask(access_size.unwrap_or(0))),
                    },
                    Err(error) => {
                        let status = event_error_status(&error);
                        self.metrics.bump("events_dropped");
                        self.checker_violation("external_local_mem", local_addr, error.to_string());
                        EventResult {
                            event_id,
                            status,
                            detail: Some(error.to_string()),
                            data: None,
                            old: None,
                        }
                    }
                }
            }
            other => {
                let message = format!(
                    "boundary '{}': local_mem event {event_id} has unsupported op '{other}'",
                    self.id
                );
                self.checker_violation("external_protocol", offset, message.clone());
                return Err(RhetError::ProtocolError(message));
            }
        };
        let applied = result.status == ResponseStatus::Ok;
        let result_status = result.status;
        self.push_event_result(result)?;
        if applied {
            self.metrics.bump("events_applied");
            self.timeline_event(
                time_ns,
                "boundary.ext.local_mem",
                format!(
                    "boundary={} epoch={} event_id={event_id} window={window_id} offset={offset:#x} op={op} len={len} status={}",
                    self.id,
                    self.epoch,
                    result_status.name()
                ),
            );
        }
        Ok(())
    }

    pub(super) fn apply_irq_event(
        &mut self,
        event_id: u64,
        time_ns: u64,
        irq_id: &str,
        action: &str,
    ) -> RhetResult<()> {
        let Some(index) = self.irqs.iter().position(|irq| irq.id == irq_id) else {
            let message = format!(
                "boundary '{}': event {} references undeclared irq '{irq_id}'",
                self.id, event_id
            );
            self.checker_violation("external_protocol", 0, message.clone());
            return Err(RhetError::ProtocolError(message));
        };
        let kind = self.irqs[index].kind;
        let valid = match kind {
            IrqKind::Level => matches!(action, "raise" | "lower"),
            IrqKind::Edge => action == "pulse",
        };
        if !valid {
            let message = format!(
                "boundary '{}': event {} action '{action}' is invalid for {} irq '{irq_id}'",
                self.id,
                event_id,
                kind.name()
            );
            self.checker_violation("external_protocol", 0, message.clone());
            return Err(RhetError::ProtocolError(message));
        }
        if let Some(state) = self.side_power_off() {
            self.metrics.bump("events_dropped");
            self.checker_violation(
                "external_target_off",
                0,
                format!(
                    "irq event {event_id} dropped: side a domain is {}",
                    state.name()
                ),
            );
            return Ok(());
        }
        let line = self.irqs[index].irq_line.clone();
        let line = line.ok_or_else(|| {
            let message = format!(
                "boundary '{}': irq '{irq_id}' has no bound sink line",
                self.id
            );
            self.checker_violation("external_protocol", 0, message.clone());
            RhetError::ProtocolError(message)
        })?;
        let line_number = self.irqs[index].line;
        let mut changed = true;
        match action {
            "raise" => {
                self.metrics.bump("irq_raise");
                if self.irqs[index].latched {
                    changed = false;
                } else {
                    line.raise()?;
                    self.irqs[index].latched = true;
                }
            }
            "lower" => {
                self.metrics.bump("irq_lower");
                if !self.irqs[index].latched {
                    changed = false;
                } else {
                    line.lower()?;
                    self.irqs[index].latched = false;
                }
            }
            "pulse" => {
                self.metrics.bump("irq_pulse");
                line.pulse()?;
            }
            _ => unreachable!("action validated above"),
        }
        self.metrics.bump("events_applied");
        if changed {
            self.timeline_event(
                time_ns,
                "boundary.ext.irq",
                format!(
                    "boundary={} epoch={} event_id={event_id} irq={irq_id} line={line_number} action={action}",
                    self.id, self.epoch
                ),
            );
        }
        Ok(())
    }
}
