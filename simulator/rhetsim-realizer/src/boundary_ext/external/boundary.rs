use super::*;

impl ExternalBoundaryShared {
    fn new(
        id: BoundaryId,
        sides: [BoundarySide; 2],
        capabilities: BoundaryCapabilities,
        connect: ExternalConnectConfig,
        hello: ExternalHelloRequest,
        timeline: Option<TimelineHandle>,
    ) -> Self {
        let adapter = connect.adapter.clone();
        let inner_id = id.clone();
        Self {
            id,
            sides,
            capabilities,
            adapter,
            inner: Mutex::new(ExternalInner::new(inner_id, connect, hello, timeline)),
        }
    }

    pub(crate) fn bind_irq_lines(&self, lines: Vec<(String, IrqLine)>) -> RhetResult<()> {
        let mut inner = self.inner.lock_or_recover();
        for (id, line) in lines {
            if let Some(irq) = inner.irqs.iter_mut().find(|irq| irq.id == id) {
                irq.irq_line = Some(line);
            }
        }
        if let Some(missing) = inner.irqs.iter().find(|irq| irq.irq_line.is_none()) {
            return Err(RhetError::RealizeFailed(format!(
                "boundary '{}': irq '{}' sink line was not resolved",
                inner.id, missing.id
            )));
        }
        Ok(())
    }

    pub(crate) fn attach_mem_bus(&self, side: BoundarySideId, bus: Arc<MemBus>) -> RhetResult<()> {
        if side != BoundarySideId::A {
            return Ok(());
        }
        let mut inner = self.inner.lock_or_recover();
        validate_side_b_coverage(&inner.id, &inner.windows, &bus)?;
        inner.local_bus = Some(bus);
        Ok(())
    }

    fn set_checker(&self, checker: Arc<dyn Checker>) {
        self.inner.lock_or_recover().checker = Some(checker);
    }

    fn metrics_snapshot(&self) -> Vec<(String, u64)> {
        self.inner.lock_or_recover().metrics.snapshot()
    }

    fn evidence(&self) -> serde_json::Value {
        let inner = self.inner.lock_or_recover();
        let metrics: serde_json::Map<String, serde_json::Value> = inner
            .metrics
            .snapshot()
            .into_iter()
            .map(|(name, value)| (name, serde_json::Value::from(value)))
            .collect();
        serde_json::json!({
            "id": self.id.as_str(),
            "kind": "external_domain",
            "adapter": inner.connect.adapter,
            "endpoint_scheme": endpoint_scheme(inner.connect.endpoint.as_deref()),
            "adapter_name": inner.adapter_name,
            "adapter_version": inner.adapter_version,
            "protocol_version": inner.protocol_version,
            "epoch": inner.epoch,
            "state": inner.state.name(),
            "faulted": inner.fault.is_some(),
            "fault_kind": inner.fault.as_ref().map(|fault| fault.kind.name()),
            "fault": inner.fault.as_ref().map(|fault| fault.canonical.clone()),
            "windows": inner
                .windows
                .iter()
                .map(|window| {
                    serde_json::json!({
                        "id": window.id,
                        "side": window.side.name(),
                        "base": window.base,
                        "size": window.size,
                        "target_base": window.target_base,
                    })
                })
                .collect::<Vec<_>>(),
            "irqs": inner
                .irqs
                .iter()
                .map(|irq| {
                    serde_json::json!({
                        "id": irq.id,
                        "line": irq.line,
                        "kind": irq.kind.name(),
                        "latched": irq.latched,
                    })
                })
                .collect::<Vec<_>>(),
            "metrics": metrics,
        })
    }
}

fn validate_side_b_coverage(
    id: &BoundaryId,
    windows: &[WindowDesc],
    bus: &MemBus,
) -> RhetResult<()> {
    let mut ranges: Vec<(u64, u64)> = bus
        .dump_mappings(None)
        .into_iter()
        .filter_map(|mapping| {
            mapping
                .base
                .checked_add(mapping.size)
                .map(|end| (mapping.base, end))
        })
        .collect();
    ranges.sort();
    for window in windows.iter().filter(|window| window.side == WindowSide::B) {
        let start = window.target_base;
        let end = start.checked_add(window.size).ok_or_else(|| {
            RhetError::RealizeFailed(format!(
                "boundary '{id}': side-b window {} target overflows",
                window.id
            ))
        })?;
        let mut cursor = start;
        for (range_start, range_end) in &ranges {
            if *range_end <= cursor {
                continue;
            }
            if *range_start > cursor {
                break;
            }
            cursor = cursor.max(*range_end);
            if cursor >= end {
                break;
            }
        }
        if cursor < end {
            return Err(RhetError::RealizeFailed(format!(
                "boundary '{id}': side-b window {} target [{start:#x}..{end:#x}) is not fully covered by side A memory bus '{}'",
                window.id, bus.id
            )));
        }
    }
    Ok(())
}

/// Side-A window view for one external-domain address window.
pub struct ExternalWindowView {
    id: UnitId,
    shared: Arc<ExternalBoundaryShared>,
    window_id: u32,
    window_size: u64,
}

impl ExternalWindowView {
    fn new(
        id: UnitId,
        shared: Arc<ExternalBoundaryShared>,
        window_id: u32,
        window_size: u64,
    ) -> Self {
        Self {
            id,
            shared,
            window_id,
            window_size,
        }
    }

    /// Window id in manifest declaration order.
    pub fn window_id(&self) -> u32 {
        self.window_id
    }
}

impl Unit for ExternalWindowView {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-boundary-external-window"
    }

    fn realize(&mut self, _ctx: &mut RealizeCtx) -> RhetResult<()> {
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        Ok(())
    }

    fn reset_on_domain_lifecycle(&self) -> bool {
        false
    }
}

rhetsim_kit::unit::unit_capabilities! {
    ExternalWindowView {
        mem_target: |this| {
            Some(this)
        },
    }
}

impl MemTarget for ExternalWindowView {
    fn target_id(&self) -> u32 {
        self.window_id
    }

    fn base(&self) -> u64 {
        0
    }

    fn size(&self) -> u64 {
        self.window_size
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        validate_access_size(size)?;
        let width = size as u64;
        let end = offset
            .checked_add(width)
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > self.window_size {
            return Err(RhetError::AddressNotMapped(offset));
        }
        let mut inner = self.shared.inner.lock_or_recover();
        let data = inner.host_mem_read(self.window_id, offset, width as u32)?;
        let mut buf = [0u8; 8];
        buf[..data.len()].copy_from_slice(&data);
        Ok(u64::from_le_bytes(buf))
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> RhetResult<()> {
        validate_access_size(size)?;
        let width = size as u64;
        let end = offset
            .checked_add(width)
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > self.window_size {
            return Err(RhetError::AddressNotMapped(offset));
        }
        let bytes = val.to_le_bytes();
        let mut inner = self.shared.inner.lock_or_recover();
        inner.host_mem_write(self.window_id, offset, &bytes[..width as usize])
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> RhetResult<()> {
        let mut inner = self.shared.inner.lock_or_recover();
        inner.ensure_armed()?;
        inner.check_host_window(self.window_id, offset, buf.len() as u64)?;
        if buf.is_empty() {
            return Ok(());
        }
        let mut done = 0usize;
        while done < buf.len() {
            let chunk = (buf.len() - done).min(EXTERNAL_MAX_MEM_BYTES);
            let data = inner.host_mem_read(self.window_id, offset + done as u64, chunk as u32)?;
            buf[done..done + chunk].copy_from_slice(&data);
            done += chunk;
        }
        Ok(())
    }

    fn write_bulk(&self, offset: u64, buf: &[u8]) -> RhetResult<()> {
        let mut inner = self.shared.inner.lock_or_recover();
        inner.host_bulk_write(self.window_id, offset, buf)
    }

    fn write_bulk_chunks(&self, chunks: &[(u64, &[u8])]) -> RhetResult<()> {
        let mut inner = self.shared.inner.lock_or_recover();
        inner.host_bulk_write_chunks(self.window_id, chunks)
    }

    fn atomic_rmw(
        &self,
        offset: u64,
        size: MemAccessSize,
        op: AtomicOp,
        src: u64,
    ) -> RhetResult<u64> {
        validate_access_size(size)?;
        let width = size as u64;
        let end = offset
            .checked_add(width)
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > self.window_size {
            return Err(RhetError::AddressNotMapped(offset));
        }
        let mut inner = self.shared.inner.lock_or_recover();
        inner.host_mem_atomic(
            self.window_id,
            offset,
            size as u32,
            atomic_op_name(op),
            Some(src),
            None,
            None,
        )
    }

    fn atomic_cas(
        &self,
        offset: u64,
        size: MemAccessSize,
        expected: u64,
        new: u64,
    ) -> RhetResult<u64> {
        validate_access_size(size)?;
        let width = size as u64;
        let end = offset
            .checked_add(width)
            .ok_or(RhetError::AddressNotMapped(offset))?;
        if end > self.window_size {
            return Err(RhetError::AddressNotMapped(offset));
        }
        let mut inner = self.shared.inner.lock_or_recover();
        inner.host_mem_atomic(
            self.window_id,
            offset,
            size as u32,
            "cas",
            None,
            Some(expected),
            Some(new),
        )
    }
}

impl BoundarySync for ExternalBoundaryShared {
    fn sync(&self, time_ns: u64) -> RhetResult<()> {
        self.inner.lock_or_recover().sync_time(time_ns)
    }

    fn next_event_ns(&self) -> Option<u64> {
        self.inner.lock_or_recover().next_event_deadline()
    }
}

impl ExternalDomainBoundary {
    /// Create an external-domain boundary with its connection config and the
    /// handshake template (`epoch` is filled per arm).
    pub fn new(
        id: BoundaryId,
        sides: [BoundarySide; 2],
        capabilities: BoundaryCapabilities,
        connect: ExternalConnectConfig,
        hello: ExternalHelloRequest,
    ) -> Self {
        let shared = Arc::new(ExternalBoundaryShared::new(
            id,
            sides,
            capabilities,
            connect,
            hello,
            None,
        ));
        Self { shared }
    }

    /// Build an external boundary plus its side-A window implementation views.
    pub fn build(
        id: BoundaryId,
        sides: [BoundarySide; 2],
        capabilities: BoundaryCapabilities,
        connect: ExternalConnectConfig,
        hello: ExternalHelloRequest,
        windows: Vec<(UnitId, u32)>,
        timeline: Option<TimelineHandle>,
    ) -> RhetResult<ExternalDomainBuild> {
        let shared = Arc::new(ExternalBoundaryShared::new(
            id,
            sides,
            capabilities,
            connect,
            hello,
            timeline,
        ));
        let mut window_views = Vec::with_capacity(windows.len());
        for (view_id, window_id) in windows {
            let window = shared
                .inner
                .lock_or_recover()
                .windows
                .iter()
                .find(|window| window.id == window_id)
                .cloned()
                .ok_or_else(|| {
                    RhetError::InvalidConfig(format!(
                        "boundary '{}': window view references unknown window {window_id}",
                        shared.id
                    ))
                })?;
            if window.side != WindowSide::A {
                return Err(RhetError::InvalidConfig(format!(
                    "boundary '{}': window {window_id} view requires a side-a window",
                    shared.id
                )));
            }
            window_views.push(ExternalWindowView::new(
                view_id,
                Arc::clone(&shared),
                window_id,
                window.size,
            ));
        }
        Ok(ExternalDomainBuild {
            boundary: ExternalDomainBoundary {
                shared: Arc::clone(&shared),
            },
            window_views,
            shared,
        })
    }

    /// Bind resolved local IRQ sink lines to the declared external IRQs.
    pub fn bind_irq_lines(&self, lines: Vec<(String, IrqLine)>) -> RhetResult<()> {
        self.shared.bind_irq_lines(lines)
    }

    /// Transport/adapter name (configured adapter).
    pub fn transport_name(&self) -> &str {
        self.shared.adapter.as_str()
    }

    /// Completed `hello` handshake epoch (0 before the first handshake).
    pub fn epoch(&self) -> u32 {
        self.shared.inner.lock_or_recover().epoch
    }

    /// Completed request/response roundtrips on the current connection.
    pub fn roundtrips(&self) -> u64 {
        self.shared
            .inner
            .lock_or_recover()
            .client
            .as_ref()
            .map(ExternalClient::roundtrips)
            .unwrap_or(0)
    }

    /// Best-effort protocol shutdown and transport/process cleanup.
    pub fn shutdown(&mut self) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().shutdown()
    }
}

impl Boundary for ExternalDomainBoundary {
    fn id(&self) -> &BoundaryId {
        &self.shared.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::ExternalDomain
    }

    fn capabilities(&self) -> BoundaryCapabilities {
        self.shared.capabilities
    }

    fn sides(&self) -> &[BoundarySide; 2] {
        &self.shared.sides
    }

    fn state(&self) -> BoundaryState {
        self.shared.inner.lock_or_recover().state
    }

    fn arm(&mut self) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().arm()
    }

    fn quiesce(&mut self) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().quiesce()
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().reset()
    }

    fn power_ops(&mut self) -> Option<&mut dyn BoundaryPowerOps> {
        Some(self)
    }

    fn probe_ops(&self) -> Option<&dyn BoundaryProbeOps> {
        Some(self)
    }

    fn sync(&mut self, time_ns: u64) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().sync_time(time_ns)
    }

    fn next_event_ns(&self) -> Option<u64> {
        self.shared.inner.lock_or_recover().next_event_deadline()
    }

    fn sync_handle(&self) -> Option<Arc<dyn BoundarySync>> {
        Some(Arc::clone(&self.shared) as Arc<dyn BoundarySync>)
    }

    fn attach_mem_bus(&mut self, side: BoundarySideId, bus: Arc<MemBus>) -> RhetResult<()> {
        self.shared.attach_mem_bus(side, bus)
    }

    fn set_checker(&mut self, checker: Arc<dyn Checker>) {
        self.shared.set_checker(checker);
    }

    fn metrics_snapshot(&self) -> Vec<(String, u64)> {
        self.shared.metrics_snapshot()
    }

    fn evidence(&self) -> Option<serde_json::Value> {
        Some(self.shared.evidence())
    }
}

impl BoundaryPowerOps for ExternalDomainBoundary {
    fn set_power_state(&mut self, side: BoundarySideId, state: DomainPowerState) -> RhetResult<()> {
        self.shared.inner.lock_or_recover().power_states[side.index()] = state;
        Ok(())
    }
}

impl BoundaryProbeOps for ExternalDomainBoundary {
    fn probe(&self, _side: BoundarySideId, probe: &BoundaryProbe) -> RhetResult<u64> {
        match probe {
            BoundaryProbe::ExternalRoundTrips => Ok(self.roundtrips()),
            BoundaryProbe::DataRegister { .. } => Err(RhetError::NotSupported(
                "external_domain boundary has no shared data register",
            )),
        }
    }
}

impl Drop for ExternalDomainBoundary {
    fn drop(&mut self) {
        let _ = self.shared.inner.lock_or_recover().shutdown();
    }
}
