//! Build context passed to component factories.

use crate::clock::Clock;
use crate::config::ComponentConfig;
use crate::registry::DomainPath;
use crate::trace::{Trace, TraceSink};
use rhetsim_core::backend::execution::BackendKind;
use rhetsim_core::backend::timing::{FidelityLevel, TimingKind};
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::error::{RhetError, RhetResult};
use rhetsim_core::service::SharedServices;
use rhetsim_core::time::TimelineHandle;
use rhetsim_core::unit::UnitId;
use std::path::Path;
use std::sync::Arc;

/// Resources and metadata available while constructing a component.
pub struct ComponentBuildCtx<'a> {
    /// Fully qualified unit id.
    pub id: &'a UnitId,
    /// Owning domain.
    pub domain: &'a DomainPath,
    /// Canonical manifest kind.
    pub kind: &'a str,
    /// Raw manifest configuration object.
    pub config: &'a serde_json::Value,
    /// Execution backend requested by the manifest.
    pub backend: BackendKind,
    /// Timing kind requested by the manifest.
    pub timing: TimingKind,
    /// Resolved fidelity level.
    pub fidelity: FidelityLevel,
    /// Directory of the author manifest, for relative paths.
    pub manifest_dir: &'a Path,
    /// Loaded boot context of the owning domain, when the domain declares
    /// boot assets.
    pub boot: Option<&'a rhetsim_core::boot::BootContext>,
    /// DMA/initiator memory bus, if the component participates in one.
    pub mem_bus: Option<Arc<MemBus>>,
    /// Security world of the owning domain, from the platform's security
    /// boundary declarations (defaults to Normal).
    pub world: rhetsim_core::security::SecurityWorld,
    /// Function-reset routing, when the platform hosts `pcie_function`
    /// boundaries.
    pub function_reset: Option<Arc<dyn rhetsim_core::function_reset::FunctionResetLookup>>,
    /// Deterministic virtual clock provided by the platform.
    pub clock: Option<Clock>,
    /// Optional process-wide timeline sink.
    pub timeline: Option<TimelineHandle>,
    /// Optional trace sink for tests and tooling.
    pub trace_sink: Option<Arc<dyn TraceSink>>,
    /// Type-erased platform services shared across domains during realization.
    pub services: SharedServices,
}

impl ComponentBuildCtx<'_> {
    /// Decode the raw config into the component's typed configuration.
    pub fn config<C: ComponentConfig>(&self) -> RhetResult<C> {
        let empty = serde_json::Value::Object(serde_json::Map::new());
        let value = if self.config.is_null() {
            &empty
        } else {
            self.config
        };
        let config: C = serde_json::from_value(value.clone()).map_err(|error| {
            RhetError::InvalidConfig(format!(
                "unit '{}' (kind '{}'): {error}",
                self.id, self.kind
            ))
        })?;
        config.validate().map_err(|error| {
            RhetError::InvalidConfig(format!(
                "unit '{}' (kind '{}'): {error}",
                self.id, self.kind
            ))
        })?;
        Ok(config)
    }

    /// Clock handle; a zeroed manual clock when the platform did not inject one.
    pub fn clock(&self) -> Clock {
        self.clock.clone().unwrap_or_default()
    }

    /// Trace handle for this component kind, tagged with the qualified unit id.
    pub fn trace(&self, target: &'static str) -> Trace {
        let trace = match &self.trace_sink {
            Some(sink) => Trace::with_sink(target, Arc::clone(sink)),
            None => Trace::new(target),
        };
        trace.with_unit(self.id.as_str())
    }
}
