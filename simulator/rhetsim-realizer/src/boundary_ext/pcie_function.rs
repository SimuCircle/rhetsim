use super::*;

pub use rhetsim_core::function_reset::FunctionResetSink;

/// Translation/IRQ state owned by one PCIe function.
pub struct PcieFunctionRouting {
    translation: Option<Arc<TranslationState>>,
    irq: Option<Arc<IrqDomainState>>,
    stream: u32,
    epoch: AtomicU64,
}

impl PcieFunctionRouting {
    /// Create routing state for `stream`.
    pub fn new(
        translation: Option<Arc<TranslationState>>,
        irq: Option<Arc<IrqDomainState>>,
        stream: u32,
    ) -> Self {
        Self {
            translation,
            irq,
            stream,
            epoch: AtomicU64::new(0),
        }
    }

    /// Number of function resets performed.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// `MsiSender` for this function's stream, when an IrqDomain is bound.
    pub fn msi_sender(&self) -> Option<Arc<dyn MsiSender>> {
        self.irq.as_ref().map(|irq| {
            Arc::new(RemapMsiSender::new(Arc::clone(irq), self.stream)) as Arc<dyn MsiSender>
        })
    }
}

impl FunctionResetSink for PcieFunctionRouting {
    fn reset_function(&self) -> RhetResult<()> {
        if let Some(translation) = &self.translation {
            translation.reset_stream(self.stream);
        }
        if let Some(irq) = &self.irq {
            irq.reset_stream(self.stream);
        }
        self.epoch.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

/// PCIe function boundary: function-level reset routing.
pub struct PcieFunctionBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    routing: Arc<PcieFunctionRouting>,
    power_states: [DomainPowerState; 2],
    capabilities: BoundaryCapabilities,
}

impl PcieFunctionBoundary {
    /// Create a PCIe-function boundary.
    pub fn new(
        id: BoundaryId,
        sides: [BoundarySide; 2],
        routing: Arc<PcieFunctionRouting>,
    ) -> Self {
        Self {
            id,
            sides,
            state: BoundaryState::Created,
            routing,
            power_states: [DomainPowerState::On; 2],
            capabilities: BoundaryKind::PcieFunction.capabilities(),
        }
    }

    /// Shared function routing state for the adapter device.
    pub fn routing(&self) -> &Arc<PcieFunctionRouting> {
        &self.routing
    }

    /// Add the DMA-port capability when the manifest declares a port.
    pub fn with_dma_port(mut self) -> Self {
        self.capabilities |= BoundaryCapabilities::DMA_PORT;
        self
    }
}

impl Boundary for PcieFunctionBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::PcieFunction
    }

    fn capabilities(&self) -> BoundaryCapabilities {
        self.capabilities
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
        self.power_states = [DomainPowerState::On; 2];
        self.state = BoundaryState::Created;
        Ok(())
    }

    fn power_ops(&mut self) -> Option<&mut dyn BoundaryPowerOps> {
        Some(self)
    }

    fn function_reset_ops(&mut self) -> Option<&mut dyn BoundaryFunctionResetOps> {
        Some(self)
    }
}

impl BoundaryPowerOps for PcieFunctionBoundary {
    fn set_power_state(&mut self, side: BoundarySideId, state: DomainPowerState) -> RhetResult<()> {
        self.power_states[side.index()] = state;
        Ok(())
    }
}

impl BoundaryFunctionResetOps for PcieFunctionBoundary {
    fn reset_function(&mut self, _side: BoundarySideId) -> RhetResult<()> {
        self.routing.reset_function()
    }
}
