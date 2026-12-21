//! Unit capability registry.
//!
//! A `Unit` describes identity and lifecycle only. Cross-cutting views are
//! registered as typed capabilities on a per-type [`CapabilityTable`] and
//! queried through the generic capability traits (`RefCapability`,
//! `MutCapability`, `OwnedCapability`, `IntoCapability`). `UnitCaps` is
//! derived from the registered views instead of being declared separately.

use crate::backend::execution::{DebugBackend, ExecutionBackend};
use crate::backend::mttcg::{MttcgHart, MttcgPlatform};
use crate::backend::timing::TimingModel;
use crate::backend::transaction::TransactionEngine;
use crate::boot::{BootProtocol, MachineCoreControl};
use crate::error::RhetResult;
use crate::host::{BootLimit, ConsoleIo, HostMemory, ShutdownSink, StreamControl};
use crate::irq::{IrqController, IrqProvider, IrqSink, IrqSourceDesc, TimerSource};
use crate::mem::MemTarget;
use crate::metrics::MetricsSource;
use crate::profile::ProfileHook;
use crate::snapshot::UnitSnapshot;
use crate::unit::{RunGate, SlotEndpoint, Unit, UnitCaps};
use std::any::{Any, TypeId};
use std::io::Write;
use std::sync::Arc;

type RefGetter<T> = Box<dyn for<'a> Fn(&'a dyn Any) -> Option<&'a T> + Send + Sync>;
type MutGetter<T> = Box<dyn for<'a> Fn(&'a mut dyn Any) -> Option<&'a mut T> + Send + Sync>;
type ArcGetter<T> = Box<dyn for<'a> Fn(&'a dyn Any) -> Option<Arc<T>> + Send + Sync>;
type SliceGetter = Box<dyn for<'a> Fn(&'a dyn Any) -> Option<&'a [IrqSourceDesc]> + Send + Sync>;
type WriterGetter = Box<dyn for<'a> Fn(&'a dyn Any) -> Option<Box<dyn Write + Send>> + Send + Sync>;
type SharedGetter = Box<dyn Fn(&dyn Any) -> Option<Arc<dyn Any + Send + Sync>> + Send + Sync>;
type MttcgGetter = Box<
    dyn Fn(Box<dyn Any>, usize, Arc<dyn MttcgPlatform>) -> Option<Box<dyn MttcgHart>> + Send + Sync,
>;
type MttcgConvert<T> = fn(Box<T>, usize, Arc<dyn MttcgPlatform>) -> Option<Box<dyn MttcgHart>>;

/// Snapshot capability (`SNAPSHOTTABLE`).
pub trait SnapshotStore: Send + Sync {
    /// Capture this unit's state.
    fn save_snapshot(&self) -> RhetResult<UnitSnapshot>;
    /// Restore this unit's state from a snapshot.
    fn load_snapshot(&mut self, snapshot: &UnitSnapshot) -> RhetResult<()>;
}

/// QMP-style unit property capability.
pub trait UnitProperties: Send + Sync {
    /// Read a property (`None` when unknown).
    fn get_property(&self, key: &str) -> Option<String>;
    /// Set a property.
    fn set_property(&mut self, key: &str, value: &str) -> RhetResult<()>;
}

/// Host-side polling capability (for devices fed from host input).
pub trait HostPoll: Send + Sync {
    /// Poll the host-side source once.
    fn poll_host(&self);
    /// Whether the run loop should poll this unit periodically.
    fn needs_host_poll(&self) -> bool {
        true
    }
}

struct SharedCapability {
    type_id: TypeId,
    getter: SharedGetter,
}

/// Registered capability views of one unit type.
#[derive(Default)]
pub struct CapabilityTable {
    mem_target: Option<RefGetter<dyn MemTarget + 'static>>,
    irq_source_descs: Option<SliceGetter>,
    irq_sink: Option<ArcGetter<dyn IrqSink + 'static>>,
    console_io: Option<ArcGetter<dyn ConsoleIo + 'static>>,
    console_writer: Option<WriterGetter>,
    shutdown_sink: Option<ArcGetter<dyn ShutdownSink + 'static>>,
    host_memory: Option<ArcGetter<dyn HostMemory + 'static>>,
    run_gate: Option<ArcGetter<dyn RunGate + 'static>>,
    execution_backend: Option<MutGetter<dyn ExecutionBackend + 'static>>,
    debug_backend: Option<MutGetter<dyn DebugBackend + 'static>>,
    boot_protocol: Option<MutGetter<dyn BootProtocol + 'static>>,
    machine_control: Option<MutGetter<dyn MachineCoreControl + 'static>>,
    irq_provider: Option<ArcGetter<dyn IrqProvider + 'static>>,
    irq_controller: Option<ArcGetter<dyn IrqController + 'static>>,
    timer_source: Option<ArcGetter<dyn TimerSource + 'static>>,
    transaction_engine: Option<RefGetter<dyn TransactionEngine + 'static>>,
    timing_model: Option<MutGetter<dyn TimingModel + 'static>>,
    metrics_source: Option<RefGetter<dyn MetricsSource + 'static>>,
    profile_hook: Option<RefGetter<dyn ProfileHook + 'static>>,
    slot_endpoint: Option<MutGetter<dyn SlotEndpoint + 'static>>,
    snapshot: Option<MutGetter<dyn SnapshotStore + 'static>>,
    properties: Option<MutGetter<dyn UnitProperties + 'static>>,
    host_poll: Option<RefGetter<dyn HostPoll + 'static>>,
    stream_control: Option<ArcGetter<dyn StreamControl + 'static>>,
    boot_limit: Option<ArcGetter<dyn BootLimit + 'static>>,
    composite: bool,
    mttcg_hart: Option<MttcgGetter>,
    shared: Vec<SharedCapability>,
}

impl CapabilityTable {
    /// Create an empty capability table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register an addressable `MemTarget` view.
    pub fn mem_target(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<&'a (dyn MemTarget + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.mem_target = Some(Box::new(getter));
        self
    }

    /// Register an interrupt-source description view.
    pub fn irq_source_descs(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<&'a [IrqSourceDesc]> + Send + Sync + 'static,
    ) -> Self {
        self.irq_source_descs = Some(Box::new(getter));
        self
    }

    /// Register an `IrqSink` view.
    pub fn irq_sink(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<dyn IrqSink + 'static>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.irq_sink = Some(Box::new(getter));
        self
    }

    /// Register a console I/O view.
    pub fn console_io(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<dyn ConsoleIo + 'static>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.console_io = Some(Box::new(getter));
        self
    }

    /// Register a host-side console writer view.
    pub fn console_writer(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Box<dyn Write + Send>> + Send + Sync + 'static,
    ) -> Self {
        self.console_writer = Some(Box::new(getter));
        self
    }

    /// Register a shutdown sink view.
    pub fn shutdown_sink(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<dyn ShutdownSink + 'static>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.shutdown_sink = Some(Box::new(getter));
        self
    }

    /// Register a `HostMemory` view.
    pub fn host_memory(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<dyn HostMemory + 'static>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.host_memory = Some(Box::new(getter));
        self
    }

    /// Register a `RunGate` view.
    pub fn run_gate(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<dyn RunGate + 'static>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.run_gate = Some(Box::new(getter));
        self
    }

    /// Register an execution backend view.
    pub fn execution_backend(
        mut self,
        getter: impl for<'a> Fn(&'a mut dyn Any) -> Option<&'a mut (dyn ExecutionBackend + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.execution_backend = Some(Box::new(getter));
        self
    }

    /// Register a debug backend view.
    pub fn debug_backend(
        mut self,
        getter: impl for<'a> Fn(&'a mut dyn Any) -> Option<&'a mut (dyn DebugBackend + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.debug_backend = Some(Box::new(getter));
        self
    }

    /// Register an architecture boot protocol view.
    pub fn boot_protocol(
        mut self,
        getter: impl for<'a> Fn(&'a mut dyn Any) -> Option<&'a mut (dyn BootProtocol + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.boot_protocol = Some(Box::new(getter));
        self
    }

    /// Register a machine-core control view.
    pub fn machine_control(
        mut self,
        getter: impl for<'a> Fn(&'a mut dyn Any) -> Option<&'a mut (dyn MachineCoreControl + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.machine_control = Some(Box::new(getter));
        self
    }

    /// Register a per-hart interrupt provider view.
    pub fn irq_provider(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<dyn IrqProvider + 'static>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.irq_provider = Some(Box::new(getter));
        self
    }

    /// Register a controller-side CPU interface view.
    pub fn irq_controller(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<dyn IrqController + 'static>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.irq_controller = Some(Box::new(getter));
        self
    }

    /// Register a timer source view.
    pub fn timer_source(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<dyn TimerSource + 'static>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.timer_source = Some(Box::new(getter));
        self
    }

    /// Register a transaction engine view.
    pub fn transaction_engine(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<&'a (dyn TransactionEngine + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.transaction_engine = Some(Box::new(getter));
        self
    }

    /// Register a timing model view.
    pub fn timing_model(
        mut self,
        getter: impl for<'a> Fn(&'a mut dyn Any) -> Option<&'a mut (dyn TimingModel + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.timing_model = Some(Box::new(getter));
        self
    }

    /// Register a metrics source view.
    pub fn metrics_source(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<&'a (dyn MetricsSource + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.metrics_source = Some(Box::new(getter));
        self
    }

    /// Register a profile hook view.
    pub fn profile_hook(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<&'a (dyn ProfileHook + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.profile_hook = Some(Box::new(getter));
        self
    }

    /// Register a hotplug slot endpoint view.
    pub fn slot_endpoint(
        mut self,
        getter: impl for<'a> Fn(&'a mut dyn Any) -> Option<&'a mut (dyn SlotEndpoint + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.slot_endpoint = Some(Box::new(getter));
        self
    }

    /// Register a snapshot store view.
    pub fn snapshot(
        mut self,
        getter: impl for<'a> Fn(&'a mut dyn Any) -> Option<&'a mut (dyn SnapshotStore + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.snapshot = Some(Box::new(getter));
        self
    }

    /// Register a unit property view.
    pub fn properties(
        mut self,
        getter: impl for<'a> Fn(&'a mut dyn Any) -> Option<&'a mut (dyn UnitProperties + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.properties = Some(Box::new(getter));
        self
    }

    /// Register a host-poll view.
    pub fn host_poll(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<&'a (dyn HostPoll + 'static)>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.host_poll = Some(Box::new(getter));
        self
    }

    /// Register a stream-control view.
    pub fn stream_control(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<dyn StreamControl + 'static>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.stream_control = Some(Box::new(getter));
        self
    }

    /// Register a boot-limit view.
    pub fn boot_limit(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<dyn BootLimit + 'static>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.boot_limit = Some(Box::new(getter));
        self
    }

    /// Register the composite capability marker.
    pub fn composite(mut self) -> Self {
        self.composite = true;
        self
    }

    /// Register a consuming MTTCG hart conversion.
    pub fn mttcg_hart<T: Any + Send + Sync>(mut self, convert: MttcgConvert<T>) -> Self {
        self.mttcg_hart = Some(Box::new(
            move |any: Box<dyn Any>, hart: usize, platform: Arc<dyn MttcgPlatform>| {
                let unit = any.downcast::<T>().ok()?;
                convert(unit, hart, platform)
            },
        ));
        self
    }

    /// Register a typed shared handle.
    pub fn shared<T: Any + Send + Sync>(
        mut self,
        getter: impl for<'a> Fn(&'a dyn Any) -> Option<Arc<T>> + Send + Sync + 'static,
    ) -> Self {
        let entry = Box::new(move |any: &dyn Any| -> Option<Arc<dyn Any + Send + Sync>> {
            let value = getter(any)?;
            Some(value as Arc<dyn Any + Send + Sync>)
        });
        self.shared.push(SharedCapability {
            type_id: TypeId::of::<T>(),
            getter: entry,
        });
        self
    }

    fn shared_lookup<T: Any + Send + Sync>(&self, unit: &dyn Any) -> Option<Arc<T>> {
        let entry = self
            .shared
            .iter()
            .find(|entry| entry.type_id == TypeId::of::<T>())?;
        (entry.getter)(unit)?.downcast::<T>().ok()
    }

    /// Capability flags declared by the registered entries of this table.
    ///
    /// This is the static schema used for class metadata: it depends only on
    /// which views are registered, not on any unit instance.
    pub fn declared_caps(&self) -> UnitCaps {
        let mut caps = UnitCaps::empty();
        if self.mem_target.is_some() {
            caps |= UnitCaps::ADDRESSABLE;
        }
        if self.execution_backend.is_some() || self.mttcg_hart.is_some() {
            caps |= UnitCaps::EXECUTABLE;
        }
        if self.irq_source_descs.is_some() {
            caps |= UnitCaps::IRQ_SOURCE;
        }
        if self.irq_sink.is_some() {
            caps |= UnitCaps::IRQ_SINK;
        }
        if self.composite {
            caps |= UnitCaps::COMPOSITE;
        }
        if self.debug_backend.is_some() {
            caps |= UnitCaps::DEBUGGABLE;
        }
        if self.snapshot.is_some() {
            caps |= UnitCaps::SNAPSHOTTABLE;
        }
        if self.transaction_engine.is_some() {
            caps |= UnitCaps::TRANSACTIONAL;
        }
        if self.timing_model.is_some() {
            caps |= UnitCaps::TIMED;
        }
        if self.irq_provider.is_some() || self.irq_controller.is_some() {
            caps |= UnitCaps::IRQ_PROVIDER;
        }
        if self.slot_endpoint.is_some() {
            caps |= UnitCaps::SLOT_ENDPOINT;
        }
        caps
    }

    /// Derive the unit capability flags from the actual registered views.
    ///
    /// Dynamic views (`mem_target`, `irq_source_descs`) may narrow the static
    /// declaration; the result is always a subset of [`Self::declared_caps`].
    pub fn caps(&self, unit: &dyn Any) -> UnitCaps {
        let mut caps = self.declared_caps();
        if caps.contains(UnitCaps::ADDRESSABLE)
            && !self
                .mem_target
                .as_ref()
                .is_some_and(|getter| getter(unit).is_some())
        {
            caps.remove(UnitCaps::ADDRESSABLE);
        }
        if caps.contains(UnitCaps::IRQ_SOURCE)
            && !self
                .irq_source_descs
                .as_ref()
                .is_some_and(|getter| getter(unit).is_some_and(|descs| !descs.is_empty()))
        {
            caps.remove(UnitCaps::IRQ_SOURCE);
        }
        caps
    }
}

/// Per-unit-type capability table provider.
///
/// This trait is object-safe so `dyn Unit` can expose capability queries.
pub trait UnitCapabilities {
    /// Registered capability table for this unit type.
    fn capabilities(&self) -> &'static CapabilityTable;
}

/// Static capability schema for a unit type.
///
/// This trait is not object-safe: it exposes the capabilities declared by a
/// concrete unit type without requiring an instance, for class registration.
pub trait UnitCapsSchema: Sized {
    /// Registered capability table for this unit type.
    #[doc(hidden)]
    fn capability_table() -> &'static CapabilityTable;

    /// Capability flags declared by this unit type's registered views.
    fn declared_caps() -> UnitCaps {
        Self::capability_table().declared_caps()
    }
}

/// Borrowed capability lookup.
pub trait RefCapability: 'static {
    /// Borrowed capability view type.
    type View: ?Sized + 'static;
    /// Look up the view for `unit`.
    fn get<'a>(table: &CapabilityTable, unit: &'a dyn Any) -> Option<&'a Self::View>;
}

/// Mutable capability lookup.
pub trait MutCapability: 'static {
    /// Mutable capability view type.
    type View: ?Sized + 'static;
    /// Look up the mutable view for `unit`.
    fn get_mut<'a>(table: &CapabilityTable, unit: &'a mut dyn Any) -> Option<&'a mut Self::View>;
}

/// Owned capability lookup (shared handles and owned views).
pub trait OwnedCapability: 'static {
    /// Returned owned capability value.
    type Value;
    /// Look up the value for `unit`.
    fn get(table: &CapabilityTable, unit: &dyn Any) -> Option<Self::Value>;
}

/// Consuming capability lookup.
pub trait IntoCapability: 'static {
    /// Input argument for the conversion.
    type Input;
    /// Conversion result.
    type Output;
    /// Consume `unit` into the capability output.
    fn take(
        table: &CapabilityTable,
        unit: Box<dyn Any>,
        input: Self::Input,
    ) -> Option<Self::Output>;
}

macro_rules! ref_capability {
    ($(#[$meta:meta])* $name:ident, $view:ty, $field:ident) => {
        $(#[$meta])*
        pub struct $name;
        impl RefCapability for $name {
            type View = $view;
            fn get<'a>(table: &CapabilityTable, unit: &'a dyn Any) -> Option<&'a Self::View> {
                (table.$field.as_ref()?)(unit)
            }
        }
    };
}

macro_rules! mut_capability {
    ($(#[$meta:meta])* $name:ident, $view:ty, $field:ident) => {
        $(#[$meta])*
        pub struct $name;
        impl MutCapability for $name {
            type View = $view;
            fn get_mut<'a>(
                table: &CapabilityTable,
                unit: &'a mut dyn Any,
            ) -> Option<&'a mut Self::View> {
                (table.$field.as_ref()?)(unit)
            }
        }
    };
}

macro_rules! arc_capability {
    ($(#[$meta:meta])* $name:ident, $view:ty, $field:ident) => {
        $(#[$meta])*
        pub struct $name;
        impl OwnedCapability for $name {
            type Value = Arc<$view>;
            fn get(table: &CapabilityTable, unit: &dyn Any) -> Option<Self::Value> {
                (table.$field.as_ref()?)(unit)
            }
        }
    };
}

ref_capability!(
    /// `MemTarget` (`ADDRESSABLE`) capability.
    MemTargetCapability,
    dyn MemTarget,
    mem_target
);
ref_capability!(
    /// IRQ source description slice (`IRQ_SOURCE`) capability.
    IrqSourceDescsCapability,
    [IrqSourceDesc],
    irq_source_descs
);
ref_capability!(
    /// `TransactionEngine` (`TRANSACTIONAL`) capability.
    TransactionEngineCapability,
    dyn TransactionEngine,
    transaction_engine
);
ref_capability!(
    /// `MetricsSource` capability.
    MetricsSourceCapability,
    dyn MetricsSource,
    metrics_source
);
ref_capability!(
    /// `ProfileHook` capability.
    ProfileHookCapability,
    dyn ProfileHook,
    profile_hook
);
ref_capability!(
    /// `HostPoll` capability.
    HostPollCapability,
    dyn HostPoll,
    host_poll
);

mut_capability!(
    /// `ExecutionBackend` (`EXECUTABLE`) capability.
    ExecutionBackendCapability,
    dyn ExecutionBackend,
    execution_backend
);
mut_capability!(
    /// `DebugBackend` (`DEBUGGABLE`) capability.
    DebugBackendCapability,
    dyn DebugBackend,
    debug_backend
);
mut_capability!(
    /// `BootProtocol` capability.
    BootProtocolCapability,
    dyn BootProtocol,
    boot_protocol
);
mut_capability!(
    /// `MachineCoreControl` capability.
    MachineCoreControlCapability,
    dyn MachineCoreControl,
    machine_control
);
mut_capability!(
    /// `TimingModel` (`TIMED`) capability.
    TimingModelCapability,
    dyn TimingModel,
    timing_model
);
mut_capability!(
    /// `SlotEndpoint` capability.
    SlotEndpointCapability,
    dyn SlotEndpoint,
    slot_endpoint
);
mut_capability!(
    /// Snapshot store (`SNAPSHOTTABLE`) capability.
    SnapshotCapability,
    dyn SnapshotStore,
    snapshot
);
mut_capability!(
    /// QMP property capability.
    UnitPropertiesCapability,
    dyn UnitProperties,
    properties
);

arc_capability!(
    /// `IrqSink` (`IRQ_SINK`) capability.
    IrqSinkCapability,
    dyn IrqSink + 'static,
    irq_sink
);
arc_capability!(
    /// `ConsoleIo` capability.
    ConsoleIoCapability,
    dyn ConsoleIo + 'static,
    console_io
);
arc_capability!(
    /// `ShutdownSink` capability.
    ShutdownSinkCapability,
    dyn ShutdownSink + 'static,
    shutdown_sink
);
arc_capability!(
    /// `HostMemory` capability.
    HostMemoryCapability,
    dyn HostMemory + 'static,
    host_memory
);
arc_capability!(
    /// `RunGate` capability.
    RunGateCapability,
    dyn RunGate + 'static,
    run_gate
);
arc_capability!(
    /// `IrqProvider` (`IRQ_PROVIDER`) capability.
    IrqProviderCapability,
    dyn IrqProvider + 'static,
    irq_provider
);
arc_capability!(
    /// `IrqController` (`IRQ_PROVIDER`) capability.
    IrqControllerCapability,
    dyn IrqController + 'static,
    irq_controller
);
arc_capability!(
    /// `TimerSource` capability.
    TimerSourceCapability,
    dyn TimerSource + 'static,
    timer_source
);
arc_capability!(
    /// `StreamControl` capability.
    StreamControlCapability,
    dyn StreamControl + 'static,
    stream_control
);
arc_capability!(
    /// `BootLimit` capability.
    BootLimitCapability,
    dyn BootLimit + 'static,
    boot_limit
);

/// Owned console-writer capability.
pub struct ConsoleWriterCapability;
impl OwnedCapability for ConsoleWriterCapability {
    type Value = Box<dyn Write + Send>;
    fn get(table: &CapabilityTable, unit: &dyn Any) -> Option<Self::Value> {
        (table.console_writer.as_ref()?)(unit)
    }
}

/// Consuming MTTCG hart conversion capability.
pub struct MttcgHartCapability;
impl IntoCapability for MttcgHartCapability {
    type Input = (usize, Arc<dyn MttcgPlatform>);
    type Output = Box<dyn MttcgHart>;
    fn take(
        table: &CapabilityTable,
        unit: Box<dyn Any>,
        input: Self::Input,
    ) -> Option<Self::Output> {
        (table.mttcg_hart.as_ref()?)(unit, input.0, input.1)
    }
}

impl dyn Unit {
    /// Query a borrowed capability view.
    pub fn capability<C: RefCapability>(&self) -> Option<&C::View> {
        C::get(self.capabilities(), self as &dyn Any)
    }

    /// Query a mutable capability view.
    pub fn capability_mut<C: MutCapability>(&mut self) -> Option<&mut C::View> {
        C::get_mut(self.capabilities(), self as &mut dyn Any)
    }

    /// Query an owned capability view.
    pub fn capability_owned<C: OwnedCapability>(&self) -> Option<C::Value> {
        C::get(self.capabilities(), self as &dyn Any)
    }

    /// Consume a capability that converts the unit.
    pub fn into_capability<C: IntoCapability>(
        self: Box<Self>,
        input: C::Input,
    ) -> Option<C::Output> {
        let table = self.capabilities();
        C::take(table, self as Box<dyn Any>, input)
    }

    /// Typed shared handle exposed by this unit.
    pub fn shared<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.capabilities().shared_lookup::<T>(self as &dyn Any)
    }
}

/// Ergonomic capability queries for concrete `Unit` types.
pub trait UnitExt: Unit + Sized {
    /// Query a borrowed capability view.
    fn capability<C: RefCapability>(&self) -> Option<&C::View> {
        C::get(self.capabilities(), self)
    }

    /// Query a mutable capability view.
    fn capability_mut<C: MutCapability>(&mut self) -> Option<&mut C::View> {
        C::get_mut(self.capabilities(), self)
    }

    /// Query an owned capability view.
    fn capability_owned<C: OwnedCapability>(&self) -> Option<C::Value> {
        C::get(self.capabilities(), self)
    }

    /// Consume a capability that converts the unit.
    fn into_capability<C: IntoCapability>(self, input: C::Input) -> Option<C::Output> {
        let table = self.capabilities();
        C::take(table, Box::new(self), input)
    }

    /// Typed shared handle exposed by this unit.
    fn shared<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.capabilities().shared_lookup::<T>(self)
    }
}

impl<T: Unit> UnitExt for T {}

/// Build a per-unit capability table and implement [`UnitCapabilities`]
/// and [`UnitCapsSchema`].
///
/// The macro emits a static, type-specific table shared by both traits;
/// component authors list only the views they provide. New capabilities are
/// added to the registry without touching the `Unit` trait.
#[macro_export]
macro_rules! unit_capabilities {
    ($ty:ty { $($rest:tt)* }) => {
        impl $crate::capability::UnitCapsSchema for $ty {
            fn capability_table() -> &'static $crate::capability::CapabilityTable {
                static TABLE: ::std::sync::OnceLock<$crate::capability::CapabilityTable> =
                    ::std::sync::OnceLock::new();
                TABLE.get_or_init(|| {
                    $crate::__unit_capability_table!(
                        $ty,
                        $crate::capability::CapabilityTable::new(),
                        $($rest)*
                    )
                })
            }
        }

        impl $crate::capability::UnitCapabilities for $ty {
            fn capabilities(&self) -> &'static $crate::capability::CapabilityTable {
                <Self as $crate::capability::UnitCapsSchema>::capability_table()
            }
        }
    };
}

/// Internal entry builder for [`unit_capabilities!`].
#[doc(hidden)]
#[macro_export]
macro_rules! __unit_capability_table {
    ($ty:ty, $table:expr,) => {
        $table
    };
    ($ty:ty, $table:expr, mem_target: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a $ty) -> Option<&'a (dyn $crate::mem::MemTarget + 'static)> = $body;
        let table = $table.mem_target(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, irq_source_descs: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a $ty) -> Option<&'a [$crate::irq::IrqSourceDesc]> = $body;
        let table = $table.irq_source_descs(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, irq_sink: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<dyn $crate::irq::IrqSink + 'static>> = $body;
        let table = $table.irq_sink(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, console_io: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<dyn $crate::host::ConsoleIo + 'static>> = $body;
        let table = $table.console_io(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, console_writer: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::boxed::Box<dyn ::std::io::Write + Send>> = $body;
        let table = $table.console_writer(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, shutdown_sink: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<dyn $crate::host::ShutdownSink + 'static>> = $body;
        let table = $table.shutdown_sink(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, host_memory: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<dyn $crate::host::HostMemory + 'static>> = $body;
        let table = $table.host_memory(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, run_gate: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<dyn $crate::unit::RunGate + 'static>> = $body;
        let table = $table.run_gate(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, execution_backend: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a mut $ty) -> Option<&'a mut (dyn $crate::backend::execution::ExecutionBackend + 'static)> = $body;
        let table = $table.execution_backend(move |any: &mut dyn ::std::any::Any| {
            let this = any.downcast_mut::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, debug_backend: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a mut $ty) -> Option<&'a mut (dyn $crate::backend::execution::DebugBackend + 'static)> = $body;
        let table = $table.debug_backend(move |any: &mut dyn ::std::any::Any| {
            let this = any.downcast_mut::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, boot_protocol: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a mut $ty) -> Option<&'a mut (dyn $crate::boot::BootProtocol + 'static)> = $body;
        let table = $table.boot_protocol(move |any: &mut dyn ::std::any::Any| {
            let this = any.downcast_mut::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, machine_control: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a mut $ty) -> Option<&'a mut (dyn $crate::boot::MachineCoreControl + 'static)> = $body;
        let table = $table.machine_control(move |any: &mut dyn ::std::any::Any| {
            let this = any.downcast_mut::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, irq_provider: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<dyn $crate::irq::IrqProvider + 'static>> = $body;
        let table = $table.irq_provider(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, irq_controller: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<dyn $crate::irq::IrqController + 'static>> = $body;
        let table = $table.irq_controller(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, timer_source: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<dyn $crate::irq::TimerSource + 'static>> = $body;
        let table = $table.timer_source(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, transaction_engine: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a $ty) -> Option<&'a (dyn $crate::backend::transaction::TransactionEngine + 'static)> = $body;
        let table = $table.transaction_engine(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, timing_model: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a mut $ty) -> Option<&'a mut (dyn $crate::backend::timing::TimingModel + 'static)> = $body;
        let table = $table.timing_model(move |any: &mut dyn ::std::any::Any| {
            let this = any.downcast_mut::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, metrics_source: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a $ty) -> Option<&'a (dyn $crate::metrics::MetricsSource + 'static)> = $body;
        let table = $table.metrics_source(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, profile_hook: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a $ty) -> Option<&'a (dyn $crate::profile::ProfileHook + 'static)> = $body;
        let table = $table.profile_hook(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, slot_endpoint: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a mut $ty) -> Option<&'a mut (dyn $crate::unit::SlotEndpoint + 'static)> = $body;
        let table = $table.slot_endpoint(move |any: &mut dyn ::std::any::Any| {
            let this = any.downcast_mut::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, snapshot: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a mut $ty) -> Option<&'a mut (dyn $crate::capability::SnapshotStore + 'static)> = $body;
        let table = $table.snapshot(move |any: &mut dyn ::std::any::Any| {
            let this = any.downcast_mut::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, properties: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a mut $ty) -> Option<&'a mut (dyn $crate::capability::UnitProperties + 'static)> = $body;
        let table = $table.properties(move |any: &mut dyn ::std::any::Any| {
            let this = any.downcast_mut::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, host_poll: $body:expr, $($rest:tt)*) => {{
        let getter: for<'a> fn(&'a $ty) -> Option<&'a (dyn $crate::capability::HostPoll + 'static)> = $body;
        let table = $table.host_poll(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, stream_control: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<dyn $crate::host::StreamControl + 'static>> = $body;
        let table = $table.stream_control(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, boot_limit: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<dyn $crate::host::BootLimit + 'static>> = $body;
        let table = $table.boot_limit(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, mttcg_hart: $body:expr, $($rest:tt)*) => {{
        let convert: fn(::std::boxed::Box<$ty>, usize, ::std::sync::Arc<dyn $crate::backend::mttcg::MttcgPlatform>) -> Option<::std::boxed::Box<dyn $crate::backend::mttcg::MttcgHart>> = $body;
        let table = $table.mttcg_hart::<$ty>(convert);
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, shared<$target:ty>: $body:expr, $($rest:tt)*) => {{
        let getter: fn(&$ty) -> Option<::std::sync::Arc<$target>> = $body;
        let table = $table.shared::<$target>(move |any: &dyn ::std::any::Any| {
            let this = any.downcast_ref::<$ty>()?;
            getter(this)
        });
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
    ($ty:ty, $table:expr, composite, $($rest:tt)*) => {{
        let table = $table.composite();
        $crate::__unit_capability_table!($ty, table, $($rest)*)
    }};
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{RhetError, RhetResult};
    use crate::irq::{IrqKind, IrqSourceDesc};
    use crate::mem::{MemAccessSize, MemTarget};
    use crate::unit::{Unit, UnitId};
    use std::sync::Arc;

    struct DummyUnit {
        id: UnitId,
        text: Arc<String>,
        value: Arc<u32>,
    }

    impl DummyUnit {
        fn new() -> Self {
            Self {
                id: UnitId::new("dummy0"),
                text: Arc::new("dummy".to_string()),
                value: Arc::new(7),
            }
        }
    }

    impl Unit for DummyUnit {
        fn id(&self) -> &UnitId {
            &self.id
        }

        fn kind(&self) -> &'static str {
            "test-dummy"
        }
    }

    impl MemTarget for DummyUnit {
        fn target_id(&self) -> u32 {
            1
        }

        fn base(&self) -> u64 {
            0x1000
        }

        fn size(&self) -> u64 {
            0x100
        }

        fn read(&self, _offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
            Ok(0)
        }

        fn write(&self, _offset: u64, _size: MemAccessSize, _value: u64) -> RhetResult<()> {
            Ok(())
        }
    }

    impl UnitProperties for DummyUnit {
        fn get_property(&self, key: &str) -> Option<String> {
            match key {
                "console" => Some("on".to_string()),
                _ => None,
            }
        }

        fn set_property(&mut self, key: &str, value: &str) -> RhetResult<()> {
            match key {
                "console" if value == "off" || value == "on" => Ok(()),
                _ => Err(RhetError::NotSupported("set_property")),
            }
        }
    }

    impl HostPoll for DummyUnit {
        fn poll_host(&self) {}
    }

    crate::unit::unit_capabilities! {
        DummyUnit {
            mem_target: |this| Some(this),
            irq_source_descs: |_this| Some({
                static DESCS: std::sync::OnceLock<Vec<IrqSourceDesc>> = std::sync::OnceLock::new();
                DESCS.get_or_init(|| {
                    vec![IrqSourceDesc {
                        name: "irq".to_string(),
                        kind: IrqKind::LevelSensitive,
                    }]
                })
            }),
            properties: |this| Some(this),
            host_poll: |this| Some(this),
            shared<String>: |this| Some(Arc::clone(&this.text)),
            shared<u32>: |this| Some(Arc::clone(&this.value)),
        }
    }

    struct OptionalMemUnit {
        id: UnitId,
        enabled: bool,
    }

    impl Unit for OptionalMemUnit {
        fn id(&self) -> &UnitId {
            &self.id
        }

        fn kind(&self) -> &'static str {
            "test-optional-mem"
        }
    }

    impl MemTarget for OptionalMemUnit {
        fn target_id(&self) -> u32 {
            2
        }

        fn base(&self) -> u64 {
            0
        }

        fn size(&self) -> u64 {
            0x10
        }

        fn read(&self, _offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
            Ok(0)
        }

        fn write(&self, _offset: u64, _size: MemAccessSize, _value: u64) -> RhetResult<()> {
            Ok(())
        }
    }

    crate::unit::unit_capabilities! {
        OptionalMemUnit {
            mem_target: |this| {
                this.enabled.then_some(this as &dyn MemTarget)
            },
        }
    }

    struct HartFactoryUnit {
        id: UnitId,
    }

    impl Unit for HartFactoryUnit {
        fn id(&self) -> &UnitId {
            &self.id
        }

        fn kind(&self) -> &'static str {
            "test-hart-factory"
        }
    }

    crate::unit::unit_capabilities! {
        HartFactoryUnit {
            mttcg_hart: |_, _, _| None,
        }
    }

    struct CompositeUnit {
        id: UnitId,
    }

    impl Unit for CompositeUnit {
        fn id(&self) -> &UnitId {
            &self.id
        }

        fn kind(&self) -> &'static str {
            "test-composite"
        }
    }

    crate::unit::unit_capabilities! {
        CompositeUnit {
            composite,
        }
    }

    #[test]
    fn caps_are_derived_from_registered_views() {
        assert_eq!(
            DummyUnit::declared_caps(),
            UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE
        );
        let mut unit: Box<dyn Unit> = Box::new(DummyUnit::new());
        assert_eq!(UnitCaps::of(unit.as_ref()), DummyUnit::declared_caps());
        let mem = unit
            .capability::<MemTargetCapability>()
            .expect("mem target capability");
        assert_eq!(mem.base(), 0x1000);
        assert_eq!(mem.size(), 0x100);
        let descs = unit
            .capability::<IrqSourceDescsCapability>()
            .expect("irq source capability");
        assert_eq!(descs.len(), 1);
        assert_eq!(descs[0].name, "irq");
        assert!(unit
            .capability_mut::<ExecutionBackendCapability>()
            .is_none());
        let props = unit
            .capability_mut::<UnitPropertiesCapability>()
            .expect("properties capability");
        assert_eq!(props.get_property("console").as_deref(), Some("on"));
        props.set_property("console", "off").expect("set property");
    }

    #[test]
    fn typed_shared_handles_are_keyed_by_type() {
        let unit: Box<dyn Unit> = Box::new(DummyUnit::new());
        let text = unit.shared::<String>().expect("String shared handle");
        assert_eq!(text.as_str(), "dummy");
        let value = unit.shared::<u32>().expect("u32 shared handle");
        assert_eq!(*value, 7);
        assert!(unit.shared::<bool>().is_none());
    }

    #[test]
    fn caps_follow_dynamic_and_consuming_registrations() {
        assert_eq!(OptionalMemUnit::declared_caps(), UnitCaps::ADDRESSABLE);
        let mut optional = OptionalMemUnit {
            id: UnitId::new("opt0"),
            enabled: false,
        };
        assert!(!UnitCaps::of(&optional).contains(UnitCaps::ADDRESSABLE));
        assert!(OptionalMemUnit::declared_caps().contains(UnitCaps::of(&optional)));
        assert!(optional.capability::<MemTargetCapability>().is_none());
        optional.enabled = true;
        assert_eq!(UnitCaps::of(&optional), UnitCaps::ADDRESSABLE);
        assert!(optional.capability::<MemTargetCapability>().is_some());

        assert_eq!(HartFactoryUnit::declared_caps(), UnitCaps::EXECUTABLE);
        let factory: Box<dyn Unit> = Box::new(HartFactoryUnit {
            id: UnitId::new("hart0"),
        });
        assert_eq!(UnitCaps::of(factory.as_ref()), UnitCaps::EXECUTABLE);

        assert_eq!(CompositeUnit::declared_caps(), UnitCaps::COMPOSITE);
        let composite: Box<dyn Unit> = Box::new(CompositeUnit {
            id: UnitId::new("composite0"),
        });
        assert_eq!(UnitCaps::of(composite.as_ref()), UnitCaps::COMPOSITE);
        assert!(composite.shared::<String>().is_none());
    }
}
