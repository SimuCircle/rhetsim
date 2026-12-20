//! Virtual CPU test fixture.
//!
//! A minimal executable component implementing only foundation contracts
//! (`Unit`, `BootProtocol`, `ExecutionBackend`, `SystemDescriber`,
//! `IrqProvider`, `ShutdownSink`). It is registered only in test catalogs,
//! never in the production `builtin_catalog`.

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_core::host::{ExitKind, ExitRequest, ShutdownSink};
use rhetsim_core::irq::{IrqLineDesc, IrqLineId, IrqLineSource, IrqProvider};
use rhetsim_core::mem::MemAccessSize;
use rhetsim_core::security::SecurityWorld;
use rhetsim_core::sync::MutexExt;
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_kit::behavior::{
    AssetRequirement, BootBehavior, BootRequirements, ComponentBehavior, ServiceRequirement,
};
use rhetsim_kit::boot::{AssetKind, BootContext, BootProtocol};
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormat, SystemDescFormats,
    SystemDescSink, SystemDescUnit, SystemDescriber, SystemDescriptionBehavior,
    SystemDescriptionRequirement,
};
use rhetsim_kit::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ProfileDescriptor,
};
use std::sync::{Arc, Mutex};

/// Canonical kind of the fixture CPU.
pub const KIND: &str = "rhetsim-fixture-vcpu";
/// Write one byte to an absolute guest address: opcode, addr(u64 LE), value.
pub const OP_WRITE8: u8 = 0x01;
/// Request power-off with a status byte: opcode, code.
pub const OP_POWEROFF: u8 = 0x02;
/// Halt without an exit request.
pub const OP_HALT: u8 = 0x03;

struct VirtualExitSink {
    request: Mutex<Option<ExitRequest>>,
}

impl VirtualExitSink {
    fn new() -> Self {
        Self {
            request: Mutex::new(None),
        }
    }

    fn request(&self, request: ExitRequest) {
        *self.request.lock_or_recover() = Some(request);
    }

    fn clear(&self) {
        *self.request.lock_or_recover() = None;
    }
}

impl ShutdownSink for VirtualExitSink {
    fn take_exit_request(&self) -> Option<ExitRequest> {
        self.request.lock_or_recover().take()
    }
}

struct VirtualIrqProvider;

static NO_IRQ_LINES: [IrqLineDesc; 0] = [];

impl IrqProvider for VirtualIrqProvider {
    fn irq_lines(&self) -> &[IrqLineDesc] {
        &NO_IRQ_LINES
    }

    fn line(&self, _hart: u32, _id: &IrqLineId) -> Option<Arc<dyn IrqLineSource>> {
        None
    }
}

/// Minimal virtual machine core.
pub struct VirtualCpu {
    id: UnitId,
    bus: Option<Arc<MemBus>>,
    program: Vec<u8>,
    pc: usize,
    halted: bool,
    sink: Arc<VirtualExitSink>,
}

impl VirtualCpu {
    /// Create a virtual CPU bound to an optional memory bus.
    pub fn new(id: &str, bus: Option<Arc<MemBus>>) -> Self {
        Self {
            id: UnitId::new(id),
            bus,
            program: Vec::new(),
            pc: 0,
            halted: false,
            sink: Arc::new(VirtualExitSink::new()),
        }
    }

    fn validate_program(program: &[u8]) -> OmniResult<()> {
        let mut pc = 0usize;
        while pc < program.len() {
            match program[pc] {
                OP_WRITE8 => {
                    if pc + 10 > program.len() {
                        return Err(OmniError::InvalidConfig(format!(
                            "virtual CPU program truncated write at {pc}"
                        )));
                    }
                    pc += 10;
                }
                OP_POWEROFF => {
                    if pc + 2 > program.len() {
                        return Err(OmniError::InvalidConfig(format!(
                            "virtual CPU program truncated poweroff at {pc}"
                        )));
                    }
                    pc += 2;
                }
                OP_HALT => pc += 1,
                other => {
                    return Err(OmniError::InvalidConfig(format!(
                        "virtual CPU program has unknown opcode 0x{other:02x} at {pc}"
                    )));
                }
            }
        }
        Ok(())
    }

    fn restart(&mut self) {
        self.pc = 0;
        self.halted = false;
        self.sink.clear();
    }
}

impl Unit for VirtualCpu {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        KIND
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::EXECUTABLE | UnitCaps::DEBUGGABLE | UnitCaps::IRQ_PROVIDER
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.restart();
        Ok(())
    }

    fn execution_backend(&mut self) -> Option<&mut dyn ExecutionBackend> {
        Some(self)
    }

    fn as_boot_protocol(&mut self) -> Option<&mut dyn BootProtocol> {
        Some(self)
    }

    fn as_irq_provider(&self) -> Option<Arc<dyn IrqProvider>> {
        Some(Arc::new(VirtualIrqProvider))
    }

    fn shutdown_sink(&self) -> Option<Arc<dyn ShutdownSink>> {
        Some(Arc::clone(&self.sink) as Arc<dyn ShutdownSink>)
    }
}

impl BootProtocol for VirtualCpu {
    fn prepare_boot(&mut self, ctx: &BootContext) -> OmniResult<()> {
        let firmware = ctx.asset(AssetKind::FIRMWARE).ok_or_else(|| {
            OmniError::InvalidConfig("virtual CPU requires a firmware asset".to_string())
        })?;
        Self::validate_program(&firmware.data)?;
        self.program = firmware.data.clone();
        self.restart();
        Ok(())
    }
}

impl ExecutionBackend for VirtualCpu {
    fn exec(&mut self, budget_ns: u64) -> OmniResult<u64> {
        let mut executed = 0u64;
        while executed < budget_ns && !self.halted {
            if self.pc >= self.program.len() {
                self.halted = true;
                break;
            }
            let op = self.program[self.pc];
            match op {
                OP_WRITE8 => {
                    if self.pc + 10 > self.program.len() {
                        return Err(OmniError::InvalidConfig(
                            "virtual CPU program truncated write".to_string(),
                        ));
                    }
                    let mut addr_bytes = [0u8; 8];
                    addr_bytes.copy_from_slice(&self.program[self.pc + 1..self.pc + 9]);
                    let addr = u64::from_le_bytes(addr_bytes);
                    let value = self.program[self.pc + 9];
                    self.pc += 10;
                    let bus = self.bus.as_ref().ok_or_else(|| {
                        OmniError::InvalidConfig(
                            "virtual CPU has no memory bus for MMIO write".to_string(),
                        )
                    })?;
                    bus.write(
                        addr,
                        MemAccessSize::U8,
                        u64::from(value),
                        0,
                        SecurityWorld::Normal,
                    )?;
                }
                OP_POWEROFF => {
                    if self.pc + 2 > self.program.len() {
                        return Err(OmniError::InvalidConfig(
                            "virtual CPU program truncated poweroff".to_string(),
                        ));
                    }
                    let code = u32::from(self.program[self.pc + 1]);
                    self.pc += 2;
                    self.sink.request(ExitRequest {
                        kind: ExitKind::PowerOff,
                        code: Some(code),
                    });
                    self.halted = true;
                }
                OP_HALT => {
                    self.pc += 1;
                    self.halted = true;
                }
                other => {
                    return Err(OmniError::InvalidConfig(format!(
                        "virtual CPU unknown opcode 0x{other:02x}"
                    )));
                }
            }
            executed += 1;
        }
        Ok(executed)
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.restart();
        Ok(())
    }

    fn save_state(&self) -> OmniResult<Vec<u8>> {
        let mut data = (self.pc as u64).to_le_bytes().to_vec();
        data.push(u8::from(self.halted));
        Ok(data)
    }

    fn load_state(&mut self, data: &[u8]) -> OmniResult<()> {
        if data.len() < 9 {
            return Err(OmniError::SnapshotError(
                "virtual CPU state must be 9 bytes".to_string(),
            ));
        }
        let mut pc = [0u8; 8];
        pc.copy_from_slice(&data[..8]);
        self.pc = u64::from_le_bytes(pc) as usize;
        self.halted = data[8] != 0;
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "virtual-cpu"
    }

    fn supports_pause(&self) -> bool {
        true
    }

    fn pause(&mut self) -> OmniResult<()> {
        Ok(())
    }

    fn resume(&mut self) -> OmniResult<()> {
        Ok(())
    }
}

struct VirtualCpuDescriber {
    unit_id: String,
    hart_index: usize,
}

pub fn behavior_formats() -> Vec<SystemDescFormat> {
    vec![SystemDescFormat::Dtb]
}

pub fn describer(unit: &SystemDescUnit) -> OmniResult<Box<dyn SystemDescriber>> {
    let hart_index = unit.hart_index.ok_or_else(|| {
        OmniError::InvalidConfig(format!(
            "virtual CPU '{}': unit is not an executable boot core",
            unit.id
        ))
    })?;
    Ok(Box::new(VirtualCpuDescriber {
        unit_id: unit.id.clone(),
        hart_index,
    }))
}

impl SystemDescriber for VirtualCpuDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        _ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> OmniResult<()> {
        let path = format!("/cpus/cpu@{}", self.hart_index);
        out.bind_unit(&self.unit_id, &path);
        out.add_node("/cpus")?;
        out.set_property("/cpus", "#address-cells", PropValue::cells(&[1]))?;
        out.set_property("/cpus", "#size-cells", PropValue::cells(&[0]))?;
        out.add_node(&path)?;
        out.set_property(&path, "device_type", PropValue::string("cpu"))?;
        out.set_property(&path, "reg", PropValue::cells(&[self.hart_index as u32]))?;
        out.set_property(&path, "status", PropValue::string("okay"))?;
        out.set_property(
            &path,
            "compatible",
            PropValue::string("rhetsim,fixture-vcpu"),
        )?;
        out.set_property(
            &path,
            "phandle",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit(
                self.unit_id.clone(),
            ))]),
        )?;
        Ok(())
    }
}

/// Component class metadata and factory for the virtual CPU fixture.
pub fn virtual_cpu_class() -> Result<ComponentClass, ComponentError> {
    let behavior = ComponentBehavior::new()
        .with_system_description(SystemDescriptionBehavior {
            formats: behavior_formats(),
            interrupt_spec: None,
        })
        .with_boot(BootBehavior {
            description: Some(SystemDescriptionRequirement {
                format: SystemDescFormat::Dtb,
            }),
            requirements: BootRequirements {
                assets: vec![AssetRequirement {
                    kind: AssetKind::new(AssetKind::FIRMWARE),
                    required: true,
                }],
                services: vec![
                    ServiceRequirement {
                        role: ComponentRole::MainMemory,
                        min: 1,
                    },
                    ServiceRequirement {
                        role: ComponentRole::Console,
                        min: 1,
                    },
                    ServiceRequirement {
                        role: ComponentRole::IrqProvider,
                        min: 1,
                    },
                ],
            },
        });
    ComponentClass::builder(KIND, ComponentCategory::Cpu)
        .version(env!("CARGO_PKG_VERSION"))
        .behavior(behavior)
        .caps(UnitCaps::EXECUTABLE | UnitCaps::DEBUGGABLE | UnitCaps::IRQ_PROVIDER)
        .roles(&[
            ComponentRole::Executable,
            ComponentRole::BootProtocol,
            ComponentRole::SystemDescriber,
            ComponentRole::IrqProvider,
            ComponentRole::ShutdownSink,
        ])
        .profiles(&[ProfileDescriptor::new(
            "vcpu-minimal",
            &["fixture"],
            "minimal virtual CPU test profile",
        )])
        .system_describer(describer)
        .unit_factory(|ctx| {
            Ok(Box::new(VirtualCpu::new(
                ctx.id.as_str(),
                ctx.mem_bus.clone(),
            )))
        })
        .build()
}
