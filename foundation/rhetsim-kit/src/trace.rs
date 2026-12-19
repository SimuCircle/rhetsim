//! Trace handle for component authors.
//!
//! Components emit structured events through a handle tied to their kind.
//! The default backend uses `tracing`; tests and tooling can attach a
//! recording sink without changing the component.

use std::sync::Arc;

/// One structured trace event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceEvent {
    /// Component kind (the tracing target).
    pub target: String,
    /// Qualified unit id of the emitting component, when traced through
    /// [`crate::ComponentBuildCtx::trace`].
    pub unit: Option<String>,
    /// Event category, e.g. `mmio`, `irq`, `dma`.
    pub category: String,
    /// Human-readable message.
    pub message: String,
}

/// Receiver for trace events.
pub trait TraceSink: Send + Sync {
    /// Emit one event.
    fn emit(&self, event: TraceEvent);
}

/// Component-scoped trace handle.
#[derive(Clone)]
pub struct Trace {
    target: &'static str,
    unit: Option<String>,
    sink: Option<Arc<dyn TraceSink>>,
}

impl Trace {
    /// Create a handle backed by `tracing`.
    pub fn new(target: &'static str) -> Self {
        Self {
            target,
            unit: None,
            sink: None,
        }
    }

    /// Create a handle that forwards to a recording sink.
    pub fn with_sink(target: &'static str, sink: Arc<dyn TraceSink>) -> Self {
        Self {
            target,
            unit: None,
            sink: Some(sink),
        }
    }

    /// Attach the qualified unit id that owns this trace handle.
    pub fn with_unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = Some(unit.into());
        self
    }

    /// Whether trace emission is active.
    pub fn enabled(&self) -> bool {
        self.sink.is_some() || tracing::level_enabled!(tracing::Level::TRACE)
    }

    /// Emit one event.
    pub fn event(&self, category: &str, message: impl Into<String>) {
        let message = message.into();
        if let Some(sink) = &self.sink {
            sink.emit(TraceEvent {
                target: self.target.to_string(),
                unit: self.unit.clone(),
                category: category.to_string(),
                message,
            });
        } else if tracing::level_enabled!(tracing::Level::TRACE) {
            tracing::trace!(target: "rhetsim.component", kind = self.target, category, "{message}");
        }
    }
}
