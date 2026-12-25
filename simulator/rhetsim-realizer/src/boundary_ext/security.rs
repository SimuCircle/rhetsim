use super::*;

/// Security-domain boundary with one world per side.
pub struct SecurityBoundary {
    id: BoundaryId,
    sides: [BoundarySide; 2],
    state: BoundaryState,
    worlds: [MemSecurity; 2],
}

impl SecurityBoundary {
    /// Create a security boundary.
    pub fn new(id: BoundaryId, sides: [BoundarySide; 2], worlds: [MemSecurity; 2]) -> Self {
        Self {
            id,
            sides,
            state: BoundaryState::Created,
            worlds,
        }
    }

    /// Whether `side` may access memory with the `required` attribute.
    ///
    /// Mirrors the MemBus world rule: NonSecure memory is open to every
    /// side, Secure memory needs the Secure side, Realm memory needs the
    /// Realm side. (Root exists only at the platform level and never
    /// crosses a boundary, so it has no counterpart here.)
    pub fn check(&self, side: BoundarySideId, required: MemSecurity) -> RhetResult<()> {
        let world = self.worlds[side.index()];
        let allowed = match required {
            MemSecurity::NonSecure => true,
            MemSecurity::Secure => world == MemSecurity::Secure,
            MemSecurity::Realm => world == MemSecurity::Realm,
        };
        if allowed {
            Ok(())
        } else {
            Err(RhetError::PermissionDenied(format!(
                "boundary '{}' side {} ({:?}) cannot access {:?} memory",
                self.id,
                side.name(),
                world,
                required
            )))
        }
    }
}

impl Boundary for SecurityBoundary {
    fn id(&self) -> &BoundaryId {
        &self.id
    }

    fn kind(&self) -> BoundaryKind {
        BoundaryKind::SecurityDomain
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
        Ok(())
    }

    fn security_ops(&self) -> Option<&dyn BoundarySecurityOps> {
        Some(self)
    }
}

impl BoundarySecurityOps for SecurityBoundary {
    fn security_world(&self, side: BoundarySideId) -> RhetResult<MemSecurity> {
        Ok(self.worlds[side.index()])
    }
}

impl SecurityBoundary {
    /// Domain that hosts `side`, for world derivation during realization.
    pub fn side_domain(&self, side: BoundarySideId) -> &DomainPath {
        &self.sides[side.index()].domain
    }

    /// Declared world of `side`.
    pub fn side_world(&self, side: BoundarySideId) -> MemSecurity {
        self.worlds[side.index()]
    }
}
