//! DMA engine — bulk memory transfer via MemBus
//!
//! Register map (offsets from base):
//!   0x00  SRC_ADDR  (u64, r/w)  — source address
//!   0x08  DST_ADDR  (u64, r/w)  — destination address
//!   0x10  LENGTH    (u32, r/w)  — transfer length in bytes
//!   0x14  CTRL      (u32, w)    — bit 0: start
//!   0x18  STATUS    (u32, r)    — bit 0: done, bit 1: error
//!   0x1C  IRQ_EN    (u32, r/w)  — bit 0: raise IRQ on completion

use rhetsim_kit::backend::timing::FidelityLevel;
use rhetsim_kit::backend::transaction::{
    transaction_error, Completion, CompletionQueue, Request, RequestOp, TransactionEngine,
    TransactionId,
};
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::mem::{GuestMem, MemAccessSize, MemTarget};
use rhetsim_kit::memory_model::FenceKind;
use rhetsim_kit::rhetsim_core::dma_port::{DmaPortGuestMem, DmaPortLookup};
use rhetsim_kit::rhetsim_core::irq::IrqLine;
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::sync::RwLockExt;
use rhetsim_kit::unit::{unit_capabilities, RealizeCtx, Unit, UnitId};
use rhetsim_kit::{
    ComponentCategory, ComponentClass, ComponentError, ComponentRole, ModelDesc, ModelGuarantees,
};
use std::sync::{Arc, RwLock};

const REG_SIZE: u64 = 0x20;
/// Hard cap on one guest-triggered DMA transfer; larger requests fail
/// deterministically instead of running an unbounded synchronous loop.
pub const MAX_DMA_BYTES: u64 = 1 << 20;
const DMA_CHUNK: usize = 64 * 1024;

struct DmaState {
    src_addr: u64,
    dst_addr: u64,
    length: u32,
    status: u32,
    irq_en: u32,
}

pub struct DmaEngine {
    id: UnitId,
    base: u64,
    bus: RwLock<Option<Arc<MemBus>>>,
    world: SecurityWorld,
    initiator: u32,
    dma_port_name: Option<String>,
    dma_port: Option<DmaPortGuestMem>,
    state: RwLock<DmaState>,
    irq_line: Option<IrqLine>,
    queue: CompletionQueue,
}

impl DmaEngine {
    pub fn new(id: &str, base: u64, bus: Arc<MemBus>) -> Self {
        Self::with_bus(id, base, Some(bus))
    }

    fn unbound(id: &str, base: u64) -> Self {
        Self::with_bus(id, base, None)
    }

    fn with_bus(id: &str, base: u64, bus: Option<Arc<MemBus>>) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            bus: RwLock::new(bus),
            world: SecurityWorld::Normal,
            initiator: 0,
            dma_port_name: None,
            dma_port: None,
            state: RwLock::new(DmaState {
                src_addr: 0,
                dst_addr: 0,
                length: 0,
                status: 0,
                irq_en: 0,
            }),
            irq_line: None,
            queue: CompletionQueue::new(),
        }
    }

    /// Attach the initiating memory bus after construction.
    pub fn set_bus(&self, bus: Arc<MemBus>) {
        *self.bus.write_or_recover() = Some(bus);
    }

    /// Set the bus initiator id used for `visible_to` filtering.
    pub fn set_initiator(&mut self, initiator: u32) {
        self.initiator = initiator;
    }

    /// Bind a boundary-owned DMA port for translated accesses.
    pub fn attach_dma_port(
        &mut self,
        lookup: Arc<dyn DmaPortLookup>,
        port: impl Into<String>,
        world: SecurityWorld,
    ) {
        self.world = world;
        self.dma_port = Some(DmaPortGuestMem::new(lookup, port, world));
    }

    pub fn attach_irq(&mut self, line: IrqLine) {
        self.irq_line = Some(line);
    }

    pub fn is_done(&self) -> bool {
        self.state.read_or_recover().status & 1 != 0
    }

    fn do_transfer(&self) {
        let (src, dst, len) = {
            let mut s = self.state.write_or_recover();
            s.status = 0;
            (s.src_addr, s.dst_addr, s.length as u64)
        };
        let request = Request::new(RequestOp::DmaCopy { src, dst, len });
        let _ = self.submit(request);
    }

    fn execute(&self, id: TransactionId, request: Request) -> RhetResult<Completion> {
        match request.op {
            RequestOp::DmaCopy { src, dst, len } => self.execute_copy(id, request, src, dst, len),
            _ => Err(RhetError::NotSupported("dma transaction op")),
        }
    }

    fn execute_copy(
        &self,
        id: TransactionId,
        request: Request,
        src: u64,
        dst: u64,
        len: u64,
    ) -> RhetResult<Completion> {
        let bus = self.bus.read_or_recover().clone();
        if self.dma_port.is_none() && bus.is_none() {
            return Err(RhetError::NotSupported("dma bus not attached"));
        }
        let mut error = if len > MAX_DMA_BYTES {
            Some(transaction_error(&RhetError::InvalidConfig(format!(
                "DMA transfer length {len} exceeds the {MAX_DMA_BYTES}-byte cap"
            ))))
        } else if src.checked_add(len).is_none() {
            Some(transaction_error(&RhetError::AddressNotMapped(src)))
        } else if dst.checked_add(len).is_none() {
            Some(transaction_error(&RhetError::AddressNotMapped(dst)))
        } else {
            None
        };
        if error.is_none() {
            if let Some(port) = self.dma_port.as_ref() {
                let mut offset = 0u64;
                while offset < len {
                    let chunk = (len - offset).min(DMA_CHUNK as u64) as usize;
                    let (Some(read_addr), Some(write_addr)) =
                        (src.checked_add(offset), dst.checked_add(offset))
                    else {
                        error = Some(transaction_error(&RhetError::AddressNotMapped(src)));
                        break;
                    };
                    let data = match port.read_guest(read_addr, chunk) {
                        Ok(data) if data.len() == chunk => data,
                        Ok(_) => {
                            error = Some(transaction_error(&RhetError::InvalidState(
                                "DMA port returned a short read".into(),
                            )));
                            break;
                        }
                        Err(err) => {
                            error = Some(transaction_error(&err));
                            break;
                        }
                    };
                    if let Err(err) = port.write_guest(write_addr, &data) {
                        error = Some(transaction_error(&err));
                        break;
                    }
                    offset += chunk as u64;
                }
            } else {
                let bus = bus
                    .as_ref()
                    .ok_or(RhetError::NotSupported("dma bus not attached"))?;
                let full_words = len / 8;
                let tail = len % 8;
                for i in 0..full_words {
                    let off = i * 8;
                    let (Some(read_addr), Some(write_addr)) =
                        (src.checked_add(off), dst.checked_add(off))
                    else {
                        error = Some(transaction_error(&RhetError::AddressNotMapped(src)));
                        break;
                    };
                    match bus.read(read_addr, MemAccessSize::U64, self.initiator, self.world) {
                        Ok(val) => {
                            if let Err(err) = bus.write(
                                write_addr,
                                MemAccessSize::U64,
                                val,
                                self.initiator,
                                self.world,
                            ) {
                                error = Some(transaction_error(&err));
                                break;
                            }
                        }
                        Err(err) => {
                            error = Some(transaction_error(&err));
                            break;
                        }
                    }
                }
                if error.is_none() {
                    let base_off = full_words * 8;
                    for i in 0..tail {
                        let Some(off) = base_off.checked_add(i) else {
                            error = Some(transaction_error(&RhetError::AddressNotMapped(src)));
                            break;
                        };
                        let (Some(read_addr), Some(write_addr)) =
                            (src.checked_add(off), dst.checked_add(off))
                        else {
                            error = Some(transaction_error(&RhetError::AddressNotMapped(src)));
                            break;
                        };
                        match bus.read(read_addr, MemAccessSize::U8, self.initiator, self.world) {
                            Ok(val) => {
                                if let Err(err) = bus.write(
                                    write_addr,
                                    MemAccessSize::U8,
                                    val,
                                    self.initiator,
                                    self.world,
                                ) {
                                    error = Some(transaction_error(&err));
                                    break;
                                }
                            }
                            Err(err) => {
                                error = Some(transaction_error(&err));
                                break;
                            }
                        }
                    }
                }
            }
        }

        let irq_en = {
            let mut s = self.state.write_or_recover();
            s.status = 1 | if error.is_some() { 2 } else { 0 };
            s.irq_en
        };

        // The DMA writes must be visible to the IRQ handler before the line is
        // raised; this is the contract point for weakly ordered targets.
        if let Some(bus) = bus.as_ref() {
            bus.fence(FenceKind::Full);
        }
        if irq_en & 1 != 0 {
            if let Some(ref line) = self.irq_line {
                let _ = line.raise();
            }
        }

        match error {
            Some(error) => Ok(Completion::error(id, request, error)),
            // L0 placeholder: one byte of functional work costs one simulated
            // ns. L1+ memory models replace this duration.
            None => Ok(Completion::ok(id, request, len, len, 0)),
        }
    }
}

impl TransactionEngine for DmaEngine {
    fn submit(&self, request: Request) -> RhetResult<Completion> {
        self.queue
            .complete_now(request, |id, request| self.execute(id, request))
    }

    fn submit_async(&self, request: Request) -> RhetResult<TransactionId> {
        self.queue
            .queue_now(request, |id, request| self.execute(id, request))
    }

    fn poll_completion(&self) -> Option<Completion> {
        self.queue.pop()
    }

    fn pending(&self) -> usize {
        self.queue.pending()
    }
}

impl Unit for DmaEngine {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-io-dma"
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> RhetResult<()> {
        if self.bus.read_or_recover().is_none() {
            if let Some(bus) = ctx.mem_bus.clone() {
                self.set_bus(bus);
            }
        }
        self.world = ctx.world;
        if let Some(name) = self.dma_port_name.clone() {
            let lookup = ctx.dma_ports.as_ref().cloned().ok_or_else(|| {
                RhetError::InvalidConfig(format!(
                    "DMA port '{name}' configured but no boundary port registry is attached"
                ))
            })?;
            self.dma_port = Some(DmaPortGuestMem::new(lookup, name, ctx.world));
        }
        Ok(())
    }

    fn reset(&mut self) -> RhetResult<()> {
        let mut s = self.state.write_or_recover();
        s.src_addr = 0;
        s.dst_addr = 0;
        s.length = 0;
        s.status = 0;
        s.irq_en = 0;
        Ok(())
    }
}

unit_capabilities! {
    DmaEngine {
        mem_target: |this| {
            Some(this)
        },
        transaction_engine: |this| {
            Some(this)
        },
    }
}

impl MemTarget for DmaEngine {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        self.base
    }
    fn size(&self) -> u64 {
        REG_SIZE
    }

    fn read(&self, offset: u64, _size: MemAccessSize) -> RhetResult<u64> {
        let s = self.state.read_or_recover();
        Ok(match offset {
            0x00 => s.src_addr,
            0x08 => s.dst_addr,
            0x10 => s.length as u64,
            0x18 => s.status as u64,
            0x1C => s.irq_en as u64,
            _ => 0,
        })
    }

    fn write(&self, offset: u64, _size: MemAccessSize, val: u64) -> RhetResult<()> {
        match offset {
            0x00 => {
                self.state.write_or_recover().src_addr = val;
            }
            0x08 => {
                self.state.write_or_recover().dst_addr = val;
            }
            0x10 => {
                self.state.write_or_recover().length = val as u32;
            }
            0x14 => {
                if val & 1 != 0 {
                    self.do_transfer();
                }
            }
            0x1C => {
                self.state.write_or_recover().irq_en = val as u32;
            }
            _ => {}
        }
        Ok(())
    }
}

/// Component class metadata and factory for the DMA engine.
pub fn dma_class() -> Result<ComponentClass, ComponentError> {
    ComponentClass::builder("rhetsim-io-dma", ComponentCategory::Io)
        .version(env!("CARGO_PKG_VERSION"))
        .unit_caps::<DmaEngine>()
        .roles(&[ComponentRole::MmioDevice])
        .fidelities(&[FidelityLevel::Functional])
        .models(&[ModelDesc::new("functional", FidelityLevel::Functional)
            .guarantees(ModelGuarantees::FUNCTIONAL)])
        .unit_factory(|ctx| {
            let base = ctx
                .config
                .get("base")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            let initiator = match ctx
                .config
                .get("initiator")
                .or_else(|| ctx.config.get("initiator_id"))
            {
                None => 0,
                Some(value) => value
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or_else(|| {
                        RhetError::InvalidConfig("DMA initiator must be a u32".into())
                    })?,
            };
            let dma_port = match ctx.config.get("dma_port") {
                None => None,
                Some(value) => Some(
                    value
                        .as_str()
                        .ok_or_else(|| {
                            RhetError::InvalidConfig("DMA dma_port must be a string".into())
                        })?
                        .to_string(),
                ),
            };
            let mut dma = DmaEngine::unbound(ctx.id.as_str(), base);
            dma.initiator = initiator;
            dma.dma_port_name = dma_port;
            if let Some(bus) = ctx.mem_bus.clone() {
                dma.set_bus(bus);
            }
            Ok(Box::new(dma))
        })
        .build()
}

rhetsim_kit::register_component!(dma_class, DMA_CLASS_REGISTRATION);
