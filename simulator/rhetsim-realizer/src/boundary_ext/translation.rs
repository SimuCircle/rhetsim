use super::*;

/// Translation domain boundary (SMMU/MPU test double).
pub struct TranslationDomainBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    translation: Arc<TranslationState>,
}

impl TranslationDomainBoundary {
    /// Create a translation boundary with default-deny state.
    pub fn new(id: BoundaryId, sides: [BoundarySide; 2]) -> Self {
        Self::with_state(id, sides, Arc::new(TranslationState::new()))
    }

    /// Create a translation boundary over shared state.
    pub fn with_state(
        id: BoundaryId,
        sides: [BoundarySide; 2],
        translation: Arc<TranslationState>,
    ) -> Self {
        Self {
            id,
            sides,
            state: BoundaryState::Created,
            translation,
        }
    }

    /// Shared translation state.
    pub fn translation(&self) -> &Arc<TranslationState> {
        &self.translation
    }
}

impl Boundary for TranslationDomainBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::TranslationDomain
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
        self.translation.clear();
        Ok(())
    }
}
