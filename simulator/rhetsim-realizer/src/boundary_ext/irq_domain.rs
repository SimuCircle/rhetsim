use super::*;

/// One interrupt-domain route.
#[derive(Clone)]
pub struct IrqRoute {
    /// Target INTID.
    pub intid: u32,
    /// Optional level line raised on delivery.
    pub line: Option<IrqLine>,
    /// Manifest-programmed route: preserved across guest function resets.
    pub static_route: bool,
}

/// IRQ remap state backed by `IrqRemapTable`.
pub struct IrqDomainState {
    remap: IrqRemapTable,
    intid_base: u32,
    vectors: u32,
    routes: Mutex<BTreeMap<(u32, u32), IrqRoute>>,
}

impl IrqDomainState {
    /// Create a domain covering `vectors` INTIDs from `intid_base`.
    pub fn new(intid_base: u32, vectors: u32) -> Self {
        Self {
            remap: IrqRemapTable::new(),
            intid_base,
            vectors,
            routes: Mutex::new(BTreeMap::new()),
        }
    }

    fn routes(&self) -> std::sync::MutexGuard<'_, BTreeMap<(u32, u32), IrqRoute>> {
        self.routes.lock_or_recover()
    }

    fn program_internal(
        &self,
        stream: u32,
        vector: u32,
        intid: u32,
        desc: MsiDesc,
        line: Option<IrqLine>,
        static_route: bool,
    ) -> RhetResult<()> {
        if vector >= self.vectors {
            return Err(RhetError::InvalidConfig(format!(
                "IRQ domain vector {vector} outside 0..{}",
                self.vectors
            )));
        }
        let end = self
            .intid_base
            .checked_add(self.vectors)
            .ok_or_else(|| RhetError::InvalidConfig("IRQ domain INTID range overflows".into()))?;
        if intid < self.intid_base || intid >= end {
            return Err(RhetError::InvalidConfig(format!(
                "INTID {intid} outside {:#x}..{end:#x}",
                self.intid_base
            )));
        }
        self.remap.program(DeviceId(stream), vector, desc)?;
        self.routes().insert(
            (stream, vector),
            IrqRoute {
                intid,
                line,
                static_route,
            },
        );
        Ok(())
    }

    /// Program `(stream, vector)` to `intid`, optionally raising `line`.
    ///
    /// This is the guest/runtime programming path: function-level reset
    /// removes the route together with its remap entry.
    pub fn program(
        &self,
        stream: u32,
        vector: u32,
        intid: u32,
        desc: MsiDesc,
        line: Option<IrqLine>,
    ) -> RhetResult<()> {
        self.program_internal(stream, vector, intid, desc, line, false)
    }

    /// Program a manifest-owned static route.
    ///
    /// Manifest routes (and their bound sink lines) survive function-level
    /// resets; only the guest-programmable remap entries are invalidated by
    /// [`Self::reset_stream`].
    pub fn program_static(
        &self,
        stream: u32,
        vector: u32,
        intid: u32,
        desc: MsiDesc,
        line: Option<IrqLine>,
    ) -> RhetResult<()> {
        self.program_internal(stream, vector, intid, desc, line, true)
    }

    /// Bind the `IrqSink` line for an already-programmed route.
    ///
    /// The manifest names a domain-local sink; the realizer resolves it once
    /// the sink unit exists and binds the line here. The line's IRQ number is
    /// the routed INTID.
    pub fn bind_line(&self, stream: u32, vector: u32, line: IrqLine) -> RhetResult<()> {
        let mut routes = self.routes();
        let route = routes.get_mut(&(stream, vector)).ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "IRQ domain route stream {stream:#x} vector {vector} is not programmed"
            ))
        })?;
        route.line = Some(line);
        Ok(())
    }

    fn routed_intid(&self, stream: u32, vector: u32) -> RhetResult<u32> {
        let routes = self.routes();
        routes
            .get(&(stream, vector))
            .map(|route| route.intid)
            .ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "stream {stream:#x} vector {vector} has no IRQ route"
                ))
            })
    }

    fn pulse_route(&self, stream: u32, vector: u32) -> RhetResult<u32> {
        let route = {
            let routes = self.routes();
            routes.get(&(stream, vector)).cloned().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "stream {stream:#x} vector {vector} has no IRQ route"
                ))
            })?
        };
        let line = route.line.as_ref().ok_or_else(|| {
            RhetError::InvalidConfig(format!(
                "IRQ route stream {stream:#x} vector {vector} has no irq_sink target"
            ))
        })?;
        // An MSI write is a single edge-style pulse routed at the remapped
        // INTID; controllers latch it as pending and clear it on claim/complete.
        line.sink.pulse(route.intid)?;
        Ok(route.intid)
    }

    fn ensure_remapped(&self, stream: u32, vector: u32) -> RhetResult<()> {
        let is_static = {
            let routes = self.routes();
            routes
                .get(&(stream, vector))
                .is_some_and(|route| route.static_route)
        };
        if !is_static {
            let _ = self.remap.lookup(DeviceId(stream), vector)?;
        }
        Ok(())
    }

    /// Deliver `(stream, vector)`, returning the routed INTID.
    pub fn deliver(&self, stream: u32, vector: u32) -> RhetResult<u32> {
        self.ensure_remapped(stream, vector)?;
        self.pulse_route(stream, vector)
    }

    /// Deliver an MSI message through the explicit route.
    ///
    /// The route is selected by `(stream, desc.vector)`. The message address
    /// must lie in the platform MSI window and its data word must equal the
    /// routed INTID; then the target sink is pulsed at that INTID. Illegal or
    /// unwired routes return an error instead of being silently dropped.
    pub fn deliver_msi(&self, stream: u32, desc: &MsiDesc) -> RhetResult<u32> {
        desc.validate_message()?;
        self.ensure_remapped(stream, desc.vector)?;
        let intid = self.routed_intid(stream, desc.vector)?;
        if desc.data != intid {
            return Err(RhetError::InvalidConfig(format!(
                "MSI data {:#x} does not match routed INTID {intid} for stream {stream:#x} vector {}",
                desc.data, desc.vector
            )));
        }
        self.pulse_route(stream, desc.vector)
    }

    /// Invalidate one stream's guest-programmable state (FLR scope).
    ///
    /// Manifest-programmed static routes and their sink bindings are kept;
    /// guest-programmed routes/remaps for the stream are removed.
    pub fn reset_stream(&self, stream: u32) {
        self.remap.invalidate_device(DeviceId(stream));
        {
            let mut routes = self.routes.lock_or_recover();
            routes.retain(|(attached, _), route| *attached != stream || route.static_route);
        }
    }

    /// Clear all remap entries and routes.
    pub fn clear(&self) {
        self.remap.clear();
        {
            let mut routes = self.routes.lock_or_recover();
            routes.clear();
        }
    }
}

/// `MsiSender` backed by an [`IrqDomainState`].
pub struct RemapMsiSender {
    state: Arc<IrqDomainState>,
    stream: u32,
}

impl RemapMsiSender {
    /// Create a sender for `stream`.
    pub fn new(state: Arc<IrqDomainState>, stream: u32) -> Self {
        Self { state, stream }
    }
}

impl MsiSender for RemapMsiSender {
    fn send_msi(&self, desc: &MsiDesc) -> RhetResult<()> {
        self.state.deliver_msi(self.stream, desc).map(|_| ())
    }
}

/// IRQ-domain boundary (ITS/vGIC test double).
pub struct IrqDomainBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    irq: Arc<IrqDomainState>,
}

impl IrqDomainBoundary {
    /// Create an IRQ-domain boundary with `intid_base`/`vectors`.
    pub fn new(id: BoundaryId, sides: [BoundarySide; 2], intid_base: u32, vectors: u32) -> Self {
        Self::with_state(
            id,
            sides,
            Arc::new(IrqDomainState::new(intid_base, vectors)),
        )
    }

    /// Create an IRQ-domain boundary over shared state.
    pub fn with_state(id: BoundaryId, sides: [BoundarySide; 2], irq: Arc<IrqDomainState>) -> Self {
        Self {
            id,
            sides,
            state: BoundaryState::Created,
            irq,
        }
    }

    /// Shared IRQ-domain state.
    pub fn irq(&self) -> &Arc<IrqDomainState> {
        &self.irq
    }
}

impl Boundary for IrqDomainBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::IrqDomain
    }

    fn capabilities(&self) -> BoundaryCapabilities {
        self.kind().capabilities()
    }

    fn sides(&self) -> &[BoundarySide; 2] {
        &self.sides
    }

    fn state(&self) -> BoundaryState {
        self.state
    }

    fn arm(&mut self) -> RhetResult<()> {
        arm_state(&mut self.state, &self.id)
    }

    fn quiesce(&mut self) -> RhetResult<()> {
        quiesce_state(&mut self.state, &self.id)
    }

    fn reset(&mut self) -> RhetResult<()> {
        self.irq.clear();
        Ok(())
    }
}
