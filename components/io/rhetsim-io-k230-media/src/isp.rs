//! K230 ISP register file.
//!
//! The user-space HAL maps the ISP window and programs it directly; the
//! kernel driver owns the status/clear pairs.  Reads return the last write,
//! except the status registers, which are synthesized.
//!
//! The ISP also acts as the frame source for the demo's dump channel: when
//! the MI output channel 1 (RGB888 planar) is programmed and enabled it
//! writes a deterministic frame into the three plane buffers, sets the MI
//! path-done latch and raises the MI interrupt, mirroring the hardware frame
//! completion the kernel driver turns into buffer events.

use crate::frame::{fnv1a_update, pattern};
use crate::regfile::{extract, merge};
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::diag::trace;
use rhetsim_kit::error::OmniResult;
use rhetsim_kit::host::{BootLimit, StreamControl};
use rhetsim_kit::mem::{MemAccessSize, MemTarget};
use rhetsim_kit::metrics::{MetricDesc, MetricKind, MetricSample, MetricUnit, MetricsSource};
use rhetsim_kit::rhetsim_core::irq::{IrqKind, IrqLine, IrqSourceDesc};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::sync::{MutexExt, RwLockExt};
use rhetsim_kit::unit::{RealizeCtx, Unit, UnitCaps, UnitId};
use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

pub const STATUS: u64 = 0x3D74;
pub const STATUS_CLEAR: u64 = 0x3D78;
pub const MI_STATUS: u64 = 0x5C4;
const MI_CLEAR: u64 = 0x5C8;
pub const CONTROL: u64 = 0x3D60;
/// MI path-done latches: the kernel MI ISR drains `0x16D0` and turns its bits
/// into per-channel buffer events; it clears them through `0x16D8`.
pub const PATH_STATUS: u64 = 0x16D0;
pub const PATH_CLEAR: u64 = 0x16D8;

/// MI output channel 1 (RGB888 planar): enable plus three plane
/// address/size pairs.
pub const CHN1_ENABLE: u64 = 0x143C;
pub const CHN1_PLANES: [(u64, u64); 3] = [(0x1440, 0x1444), (0x145C, 0x1460), (0x1468, 0x146C)];

/// Bit 12 is the MI/RDMA frame-done status the camera engine's RDMA handler
/// expects; bit 1 asks the ISP handler to apply its shadow configuration.
/// The low six bits name the ISP output paths whose frame-done latches the
/// kernel MI ISR drains into per-channel buffer events.
pub const SYNTHETIC_FRAME_PATHS: u32 = 0x3F;
pub const SYNTHETIC_FRAME_STATUS: u32 = 0x1002;
const SYNTHETIC_CONTROL: u32 = SYNTHETIC_FRAME_PATHS | 0x1000;

const PLANES: usize = 3;
const MAX_PLANE_BYTES: u64 = 16 * 1024 * 1024;
const DRAM_BASE: u64 = 0;
const DRAM_SIZE: u64 = 0x2000_0000;
const FNV_OFFSET: u32 = 0x811c_9dc5;
pub const FRAME_CHANNEL: usize = 2;

#[derive(Clone, Copy, Default)]
struct Plane {
    address: u64,
    size: u64,
}

struct IspState {
    registers: HashMap<u64, u32>,
    pending: u32,
    mi_status: u32,
    path_status: u32,
    chn1_enabled: bool,
    chn1_configured: bool,
    chn1_planes: [Plane; PLANES],
}

pub struct K230Isp {
    id: UnitId,
    base: u64,
    state: Mutex<IspState>,
    mi: Mutex<Option<IrqLine>>,
    fe: Mutex<Option<IrqLine>>,
    irq: Mutex<Option<IrqLine>>,
    mi_asserted: AtomicBool,
    bus: RwLock<Option<Arc<MemBus>>>,
    initiator: AtomicU32,
    world: RwLock<SecurityWorld>,
    frame_limit: AtomicU64,
    frames: AtomicU64,
    first_sum: AtomicU32,
}

impl K230Isp {
    pub fn new(id: &str, base: u64) -> Self {
        Self {
            id: UnitId::new(id),
            base,
            state: Mutex::new(IspState {
                registers: HashMap::new(),
                pending: 0,
                mi_status: 0,
                path_status: 0,
                chn1_enabled: false,
                chn1_configured: false,
                chn1_planes: [Plane::default(); PLANES],
            }),
            mi: Mutex::new(None),
            fe: Mutex::new(None),
            irq: Mutex::new(None),
            mi_asserted: AtomicBool::new(false),
            bus: RwLock::new(None),
            initiator: AtomicU32::new(5),
            world: RwLock::new(SecurityWorld::Normal),
            frame_limit: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            first_sum: AtomicU32::new(0),
        }
    }

    pub fn set_bus(&self, bus: Arc<MemBus>) {
        *self.bus.write_or_recover() = Some(bus);
    }

    pub fn set_initiator(&self, initiator: u32) {
        self.initiator.store(initiator, Ordering::Relaxed);
    }

    /// Stop injecting after `limit` frames (0 = unlimited).
    pub fn set_frame_limit(&self, limit: u64) {
        self.frame_limit.store(limit, Ordering::Relaxed);
    }

    /// Injected frame count.
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    /// Checksum of the first injected frame.
    pub fn first_checksum(&self) -> u32 {
        self.first_sum.load(Ordering::Relaxed)
    }

    fn read_register(state: &IspState, offset: u64) -> u32 {
        match offset {
            CONTROL => state.registers.get(&offset).copied().unwrap_or(0),
            STATUS => state.pending,
            MI_STATUS => state.mi_status,
            PATH_STATUS => state.path_status,
            // The user-space HAL tolerates zero read-back for configuration
            // registers (the pre-model behaviour) and polls self-clearing
            // command bits; return zero until a specific register needs a
            // modelled value.
            _ => 0,
        }
    }

    fn update_irq(&self, state: &IspState) {
        let control = state.registers.get(&CONTROL).copied().unwrap_or(0);
        let should = control & 1 != 0 && state.pending != 0;
        if should == self.mi_asserted.load(Ordering::Relaxed) {
            return;
        }
        if let Some(line) = self.mi.lock_or_recover().as_ref() {
            let _ = if should { line.raise() } else { line.lower() };
            self.mi_asserted.store(should, Ordering::Relaxed);
        }
    }

    /// Arm one synthetic MI frame event.
    ///
    /// The line is driven by the `0x3D74` pending word exactly like the
    /// model's original single event: the kernel ISR clears that word early,
    /// which drops the line before it drains the path-done latch.  Keeping
    /// the line high until the latch is drained would re-enter the ISR while
    /// it is still running.
    fn raise_frame_irq(&self, state: &mut IspState) {
        state.registers.insert(CONTROL, SYNTHETIC_CONTROL);
        state.pending |= SYNTHETIC_FRAME_STATUS;
        state.path_status |= SYNTHETIC_FRAME_PATHS;
        self.update_irq(state);
    }

    /// Write one deterministic frame into the programmed RGB888 planes and
    /// report it as a path-done frame event.
    ///
    /// Injection stops once `frame_limit` frames have been produced: after
    /// that the demo keeps consuming the VB buffers the kernel already
    /// queued, and continuing to blast frames (and megabytes of pixel data)
    /// would slow the simulation down for no gain.
    fn try_inject_chn1(&self, state: &mut IspState) {
        let frames = self.frames.load(Ordering::Relaxed);
        let limit = self.frame_limit.load(Ordering::Relaxed);
        if limit != 0 && frames >= limit {
            return;
        }
        let Some(bus) = self.bus.read_or_recover().clone() else {
            return;
        };
        let mut sum = FNV_OFFSET;
        let mut wrote = false;
        for (plane_index, plane) in state.chn1_planes.iter().enumerate() {
            if plane.address == 0 || plane.size == 0 {
                continue;
            }
            let size = plane.size.min(MAX_PLANE_BYTES);
            if plane.address.saturating_add(size) > DRAM_BASE + DRAM_SIZE {
                tracing::warn!(
                    target: "rhetsim_io_k230_media",
                    plane = plane_index,
                    address = plane.address,
                    "isp: plane outside DRAM"
                );
                continue;
            }
            let data = pattern(FRAME_CHANNEL, frames, plane_index, size as usize);
            if bus
                .write_bytes(
                    plane.address,
                    &data,
                    self.initiator.load(Ordering::Relaxed),
                    *self.world.read_or_recover(),
                )
                .is_err()
            {
                continue;
            }
            sum = fnv1a_update(sum, &data);
            wrote = true;
        }
        if !wrote {
            return;
        }
        self.raise_frame_irq(state);
        let count = self.frames.fetch_add(1, Ordering::Relaxed) + 1;
        if count == 1 {
            self.first_sum.store(sum, Ordering::Relaxed);
        }
        tracing::info!(
            target: "rhetsim_io_k230_media",
            frame = count,
            checksum = sum,
            "isp: frame injected"
        );
    }

    /// The sensor started (`enabled`) or stopped streaming.
    ///
    /// Streaming is the frame clock for the ISP: report one synthetic frame
    /// event so the camera engine's capture callback can complete the
    /// asynchronous start-streaming command.
    pub fn sensor_stream(&self, enabled: bool) {
        if !enabled {
            return;
        }
        let mut state = self.state.lock_or_recover();
        self.raise_frame_irq(&mut state);
        if state.chn1_enabled && state.chn1_configured {
            state.chn1_configured = false;
            self.try_inject_chn1(&mut state);
        }
        tracing::info!(
            target: "rhetsim_io_k230_media",
            pending = state.pending,
            "isp: synthetic frame event"
        );
    }

    /// Attach one interrupt port (`mi`, `fe` or `irq`).
    pub fn attach_irq_port(&self, port: &str, line: IrqLine) {
        let slot = match port {
            "mi" => &self.mi,
            "fe" => &self.fe,
            _ => &self.irq,
        };
        *slot.lock_or_recover() = Some(line);
    }

    fn realize_self(&self, ctx: &mut RealizeCtx) -> OmniResult<()> {
        if self.bus.read_or_recover().is_none() {
            *self.bus.write_or_recover() = ctx.mem_bus.clone();
        }
        *self.world.write_or_recover() = ctx.world;
        for (name, slot) in [("mi", &self.mi), ("fe", &self.fe), ("irq", &self.irq)] {
            if let Ok(line) = ctx.irq_router.get_line(self.id(), name) {
                *slot.lock_or_recover() = Some(line);
            }
        }
        Ok(())
    }

    fn reset_state(&self) -> OmniResult<()> {
        let mut state = self.state.lock_or_recover();
        state.registers.clear();
        state.pending = 0;
        state.mi_status = 0;
        state.path_status = 0;
        state.chn1_enabled = false;
        state.chn1_configured = false;
        state.chn1_planes = [Plane::default(); PLANES];
        self.frames.store(0, Ordering::Relaxed);
        self.first_sum.store(0, Ordering::Relaxed);
        let was_asserted = self.mi_asserted.swap(false, Ordering::Relaxed);
        if was_asserted {
            if let Some(line) = self.mi.lock_or_recover().as_ref() {
                let _ = line.lower();
            }
        }
        Ok(())
    }
}

static MEDIA_METRICS: &[MetricDesc] = &[
    MetricDesc {
        name: "frames",
        unit: MetricUnit::Count,
        kind: MetricKind::Counter,
        invariant: true,
        description: "synthetic frames produced",
    },
    MetricDesc {
        name: "first_checksum",
        unit: MetricUnit::Count,
        kind: MetricKind::Gauge,
        invariant: true,
        description: "checksum of the first produced frame",
    },
];

impl MetricsSource for K230Isp {
    fn metric_descs(&self) -> &[MetricDesc] {
        MEDIA_METRICS
    }

    fn sample_metrics(&self) -> Vec<MetricSample> {
        vec![
            MetricSample {
                name: "frames",
                value: self.frames(),
            },
            MetricSample {
                name: "first_checksum",
                value: u64::from(self.first_checksum()),
            },
        ]
    }
}

impl BootLimit for K230Isp {
    fn set_limit(&self, limit: u64) {
        self.set_frame_limit(limit);
    }
}

impl Unit for K230Isp {
    fn id(&self) -> &UnitId {
        &self.id
    }

    fn kind(&self) -> &'static str {
        "rhetsim-io-k230-isp"
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self)
    }

    fn irq_source_descs(&self) -> &[IrqSourceDesc] {
        static DESCS: OnceLock<Vec<IrqSourceDesc>> = OnceLock::new();
        DESCS.get_or_init(|| {
            ["mi", "fe", "irq"]
                .iter()
                .map(|name| IrqSourceDesc {
                    name: (*name).to_string(),
                    kind: IrqKind::LevelSensitive,
                })
                .collect()
        })
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> OmniResult<()> {
        self.realize_self(ctx)
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.reset_state()
    }

    fn metrics_source(&self) -> Option<&dyn MetricsSource> {
        Some(self)
    }
}

impl MemTarget for K230Isp {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        0x8000
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let state = self.state.lock_or_recover();
        let value = extract(Self::read_register(&state, offset & !0x3), offset, size);
        tracing::trace!(target: trace::MMIO, unit = "isp", offset, value, "isp read");
        Ok(value)
    }

    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> OmniResult<()> {
        tracing::trace!(target: trace::MMIO, unit = "isp", offset, value, "isp write");
        let mut state = self.state.lock_or_recover();
        let (register, merged) = merge(&state.registers, offset, size, value);
        match register {
            STATUS_CLEAR => {
                state.pending &= !merged;
                self.update_irq(&state);
            }
            MI_CLEAR => state.mi_status &= !merged,
            PATH_CLEAR => state.path_status &= !merged,
            _ => {
                state.registers.insert(register, merged);
                if register == CONTROL {
                    self.update_irq(&state);
                } else if register == CHN1_ENABLE {
                    state.chn1_enabled = merged & 1 != 0;
                } else {
                    for (index, (address_register, size_register)) in CHN1_PLANES.iter().enumerate()
                    {
                        if register == *address_register {
                            state.chn1_planes[index].address = u64::from(merged);
                        } else if register == *size_register {
                            state.chn1_planes[index].size = u64::from(merged);
                            if index == PLANES - 1 {
                                state.chn1_configured = true;
                                if state.chn1_enabled {
                                    state.chn1_configured = false;
                                    self.try_inject_chn1(&mut state);
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

struct IspStreamControl {
    isp: Arc<K230Isp>,
}

impl StreamControl for IspStreamControl {
    fn set_streaming(&self, enabled: bool) {
        self.isp.sensor_stream(enabled);
    }
}

/// Catalog-built ISP unit holding a shared `Arc<K230Isp>`.
pub struct K230IspUnit {
    inner: Arc<K230Isp>,
}

impl K230IspUnit {
    pub fn new(inner: Arc<K230Isp>) -> Self {
        Self { inner }
    }

    pub fn inner(&self) -> Arc<K230Isp> {
        Arc::clone(&self.inner)
    }
}

impl Unit for K230IspUnit {
    fn id(&self) -> &UnitId {
        self.inner.id()
    }

    fn kind(&self) -> &'static str {
        "rhetsim-io-k230-isp"
    }

    fn caps(&self) -> UnitCaps {
        UnitCaps::ADDRESSABLE | UnitCaps::IRQ_SOURCE
    }

    fn as_mem_target(&self) -> Option<&dyn MemTarget> {
        Some(self.inner.as_ref())
    }

    fn irq_source_descs(&self) -> &[IrqSourceDesc] {
        self.inner.irq_source_descs()
    }

    fn realize(&mut self, ctx: &mut RealizeCtx) -> OmniResult<()> {
        self.inner.realize_self(ctx)
    }

    fn reset(&mut self) -> OmniResult<()> {
        self.inner.reset_state()
    }

    fn shared_handle(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        Some(Arc::clone(&self.inner) as Arc<dyn Any + Send + Sync>)
    }

    fn stream_control(&self) -> Option<Arc<dyn StreamControl>> {
        Some(Arc::new(IspStreamControl {
            isp: Arc::clone(&self.inner),
        }))
    }

    fn boot_limit(&self) -> Option<Arc<dyn BootLimit>> {
        Some(Arc::clone(&self.inner) as Arc<dyn BootLimit>)
    }

    fn metrics_source(&self) -> Option<&dyn MetricsSource> {
        Some(self.inner.as_ref())
    }
}
