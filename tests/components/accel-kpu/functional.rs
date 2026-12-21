//! KPU register handshake and interrupt tests.

use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::error::RhetResult;
use rhetsim_core::irq::{IrqLine, IrqSink};
use rhetsim_core::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_core::security::SecurityWorld;
use rhetsim_kit::metrics::sample as sample_metric;
use rhetsim_kit::unit::{MetricsSourceCapability, ProfileHookCapability, UnitExt};
use rhetsim_kpu_k230::isa;
use rhetsim_kpu_k230::{
    Kpu, KPU_METRICS, REG_CTRL, REG_END_PC, REG_START_PC, REG_STATUS, STATUS_INTR,
    STATUS_WORK_SHIFT, WORK_ERROR, WORK_IDLE,
};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};

struct Sink {
    raises: AtomicU32,
    lowers: AtomicU32,
}

impl IrqSink for Sink {
    fn raise(&self, _irq_num: u32) -> RhetResult<()> {
        self.raises.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn lower(&self, _irq_num: u32) -> RhetResult<()> {
        self.lowers.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn irq_count(&self) -> u32 {
        1
    }
}

fn attach(mut kpu: Kpu) -> (Kpu, Arc<Sink>) {
    let sink = Arc::new(Sink {
        raises: AtomicU32::new(0),
        lowers: AtomicU32::new(0),
    });
    kpu.attach_irq(IrqLine::new(Arc::clone(&sink) as Arc<dyn IrqSink>, 189));
    (kpu, sink)
}

fn write_u64(kpu: &Kpu, offset: u64, value: u64) {
    kpu.write(offset, MemAccessSize::U64, value).expect("write");
}

fn status(kpu: &Kpu) -> u64 {
    kpu.read(REG_STATUS, MemAccessSize::U64).expect("status")
}

fn end_program() -> Vec<u8> {
    isa::encode("END", &[("rs", 0)]).expect("encode END")
}

#[test]
fn enable_completes_and_raises_irq() {
    let (kpu, sink, _bus) = kpu_bus(&end_program(), None);
    kpu.write(REG_START_PC, MemAccessSize::U32, 0x100)
        .expect("start pc");
    kpu.write(REG_END_PC, MemAccessSize::U32, 0x1000)
        .expect("end pc");
    write_u64(&kpu, REG_CTRL, 0x0000_0009_0000_0009);
    assert_eq!((status(&kpu) >> STATUS_WORK_SHIFT) & 3, WORK_IDLE);
    assert_ne!(status(&kpu) & STATUS_INTR, 0);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
    assert_eq!(kpu.last_pc_range(), (0x100, 0x1000));
    assert_eq!(kpu.jobs(), 1);
    assert_eq!(kpu.kpu_steps(), 1, "END");
}

#[test]
fn driver_ack_lowers_irq_and_disable_rearms() {
    let (kpu, sink, _bus) = kpu_bus(&end_program(), None);
    enable(&kpu);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);

    // The vendor driver acknowledges with 0x400000004 at 0x128.
    write_u64(&kpu, REG_CTRL, 0x0000_0004_0000_0004);
    assert_eq!(status(&kpu) & STATUS_INTR, 0);
    assert!(sink.lowers.load(Ordering::SeqCst) >= 1);

    // gnne_init() disables, then the next enable must complete again.
    write_u64(&kpu, REG_CTRL, 0x0000_0001_0000_0000);
    write_u64(&kpu, REG_CTRL, 0x0000_0009_0000_0009);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 2);
    assert_eq!(kpu.jobs(), 2);
}

#[test]
fn double_enable_without_disable_is_not_a_new_job() {
    let (kpu, _sink, _bus) = kpu_bus(&end_program(), None);
    enable(&kpu);
    write_u64(&kpu, REG_CTRL, 0x0000_0009_0000_0009);
    assert_eq!(kpu.jobs(), 1);
}

/// Flat RAM used as the guest DDR / L2 window in the bus-backed tests.
struct Ram {
    data: RwLock<Vec<u8>>,
}

impl Ram {
    fn new(size: usize) -> Self {
        Self {
            data: RwLock::new(vec![0u8; size]),
        }
    }
}

impl MemTarget for Ram {
    fn target_id(&self) -> u32 {
        0
    }
    fn base(&self) -> u64 {
        0
    }
    fn size(&self) -> u64 {
        self.data.read().expect("ram").len() as u64
    }
    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let data = self.data.read().expect("ram");
        let start = offset as usize;
        let mut value = 0u64;
        for i in 0..size as usize {
            value |= u64::from(data[start + i]) << (i * 8);
        }
        Ok(value)
    }
    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        let mut data = self.data.write().expect("ram");
        let start = offset as usize;
        for i in 0..size as usize {
            data[start + i] = (value >> (i * 8)) as u8;
        }
        Ok(())
    }
}

/// Build a bus with a program image at 0 and an L2 window at 0x8000_0000.
fn kpu_bus(program: &[u8], l2_window: Option<&[u8]>) -> (Kpu, Arc<Sink>, Arc<MemBus>) {
    let mut bus = MemBus::new("kpu-test");
    bus.map(Arc::new(Ram::new(0x1_0000)), 0, MemAttrs::rw(), None)
        .expect("map ddr");
    bus.map(
        Arc::new(Ram::new(0x1000)),
        0x8000_0000,
        MemAttrs::rw(),
        None,
    )
    .expect("map l2 window");
    bus.write_bytes(0x100, program, 2, SecurityWorld::Root)
        .expect("program image");
    if let Some(table) = l2_window {
        bus.write_bytes(0x8000_0000, table, 2, SecurityWorld::Root)
            .expect("l2 window");
    }
    let bus = Arc::new(bus);
    let (kpu, sink) = attach(Kpu::with_bus("kpu0", 0x8040_0000, Arc::clone(&bus)));
    (kpu, sink, bus)
}

fn enable(kpu: &Kpu) {
    kpu.write(REG_START_PC, MemAccessSize::U32, 0x100)
        .expect("start pc");
    kpu.write(REG_END_PC, MemAccessSize::U32, 0x1000)
        .expect("end pc");
    write_u64(kpu, REG_CTRL, 0x0000_0009_0000_0009);
}

#[test]
fn enabled_program_executes_and_completes() {
    let mut program = isa::encode("ADDI", &[("rd", 1), ("rs", 0), ("imm", 42)]).unwrap();
    program.extend(isa::encode("END", &[("rs", 0)]).unwrap());
    let (kpu, sink, _bus) = kpu_bus(&program, None);
    enable(&kpu);
    assert_eq!((status(&kpu) >> STATUS_WORK_SHIFT) & 3, WORK_IDLE);
    assert_ne!(status(&kpu) & STATUS_INTR, 0);
    assert_eq!(kpu.jobs(), 1);
    assert_eq!(kpu.kpu_steps(), 2, "ADDI + END");
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
}

#[test]
fn faulted_program_adds_no_steps() {
    let program = [0x7f, 0x00, 0x00, 0x00];
    let (kpu, _sink, _bus) = kpu_bus(&program, None);
    enable(&kpu);
    assert_eq!(kpu.jobs(), 0);
    assert_eq!(kpu.failed_jobs(), 1);
    assert_eq!(kpu.kpu_steps(), 0);
    assert!(kpu.job_traces().is_empty());
}

#[test]
fn end_below_start_fails_the_job() {
    let (kpu, sink, _bus) = kpu_bus(&end_program(), None);
    kpu.write(REG_START_PC, MemAccessSize::U32, 0x200)
        .expect("start pc");
    kpu.write(REG_END_PC, MemAccessSize::U32, 0x100)
        .expect("end pc");
    write_u64(&kpu, REG_CTRL, 0x0000_0009_0000_0009);
    assert_eq!((status(&kpu) >> STATUS_WORK_SHIFT) & 3, WORK_ERROR);
    assert_ne!(status(&kpu) & STATUS_INTR, 0);
    assert_eq!(kpu.jobs(), 0);
    assert_eq!(kpu.failed_jobs(), 1);
    assert_eq!(kpu.kpu_steps(), 0);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
    assert!(kpu.job_traces().is_empty());
}

#[test]
fn completed_jobs_record_traces_for_the_production_oracle_report() {
    let mut program = isa::encode("ADDI", &[("rd", 1), ("rs", 0), ("imm", 42)]).unwrap();
    program.extend(isa::encode("END", &[("rs", 0)]).unwrap());
    let (kpu, _sink, _bus) = kpu_bus(&program, None);
    enable(&kpu);
    let traces = kpu.job_traces();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].start_pc, 0x100);
    assert_eq!(traces[0].end_pc, 0x1000);
    assert_eq!(traces[0].functional_steps, 2);
    assert_eq!(traces[0].program.len(), 0x1004 - 0x100);
    assert_eq!(traces[0].tensor_table.len(), 512);
    let analysis = rhetsim_kpu_k230_model_api::analyze::analyze(&traces).expect("oracle");
    assert_eq!(analysis.jobs, 1);
    assert_eq!(analysis.functional_steps, 2);
    assert_eq!(analysis.replay_steps, 2);
    assert_eq!(analysis.work.instructions, 2);

    let dir = std::env::temp_dir().join(format!(
        "rhetsim-functional-kpu-report-{}-{}",
        std::process::id(),
        kpu.jobs()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let hook = kpu
        .capability::<ProfileHookCapability>()
        .expect("profile hook");
    assert!(hook.supports_report());
    hook.write_report(&rhetsim_kit::profile::ProfileReportRequest {
        dir: &dir,
        label: "functional-oracle",
        config_json: "{}",
    })
    .expect("write functional report");
    let payload: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("k230-perf.json")).expect("report json"),
    )
    .expect("parse report");
    assert_eq!(payload["verification"]["source"], "functional");
    assert_eq!(payload["verification"]["jobs"], 1);
    assert_eq!(payload["verification"]["functional_steps"], 2);
    assert_eq!(payload["verification"]["replay_steps"], 2);
    assert_eq!(payload["verification"]["match"], true);
    assert_eq!(payload["verification"]["failed_jobs"], 0);
    assert_eq!(payload["kpu"]["metrics"]["instructions"], 2);
    assert!(dir.join("k230-perf.md").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unknown_instruction_sets_the_error_status() {
    let program = [0x7f, 0x00, 0x00, 0x00];
    let (kpu, _sink, _bus) = kpu_bus(&program, None);
    enable(&kpu);
    let status = status(&kpu);
    assert_eq!((status >> STATUS_WORK_SHIFT) & 3, WORK_ERROR);
    assert_ne!(status & STATUS_INTR, 0);
}

#[test]
fn l2_window_feeds_the_tensor_address_table() {
    // LW x1, x0, 0; ADDI x2, x0, 0x123; BNE x1, x2, +6; END; <invalid>
    // The program loads the first tensor address through the L2 window; a
    // failed mirror makes the branch land on the invalid word and fails.
    let mut program =
        isa::encode("LW", &[("rd", 1), ("rs", 0), ("funct3", 0), ("offset", 0)]).unwrap();
    program.extend(isa::encode("ADDI", &[("rd", 2), ("rs", 0), ("imm", 0x123)]).unwrap());
    program.extend(isa::encode("BNE", &[("rs1", 1), ("rs2", 2), ("offset", 6)]).unwrap());
    program.extend(isa::encode("END", &[("rs", 0)]).unwrap());
    program.extend([0x7f, 0x00, 0x00, 0x00]);
    let mut table = vec![0u8; 512];
    table[0..4].copy_from_slice(&0x123u32.to_le_bytes());
    let (kpu, _sink, _bus) = kpu_bus(&program, Some(&table));
    enable(&kpu);
    let status = status(&kpu);
    assert_eq!((status >> STATUS_WORK_SHIFT) & 3, WORK_IDLE);
    assert_ne!(status & STATUS_INTR, 0);
}

#[test]
fn functional_metrics_match_the_contract_and_track_failures() {
    let mut program = isa::encode("ADDI", &[("rd", 1), ("rs", 0), ("imm", 42)]).unwrap();
    program.extend(isa::encode("END", &[("rs", 0)]).unwrap());
    let (kpu, _sink, _bus) = kpu_bus(&program, None);
    let source = kpu
        .capability::<MetricsSourceCapability>()
        .expect("metrics source");
    let descs = source.metric_descs();
    assert_eq!(descs.len(), KPU_METRICS.len());
    for (desc, expected) in descs.iter().zip(KPU_METRICS) {
        assert_eq!(desc.name, expected.name);
        assert_eq!(desc.unit, expected.unit);
        assert_eq!(desc.kind, expected.kind);
        assert_eq!(desc.invariant, expected.invariant);
    }

    enable(&kpu);
    let samples = source.sample_metrics();
    assert_eq!(samples.len(), KPU_METRICS.len());
    assert_eq!(sample_metric(&samples, "jobs"), Some(1));
    assert_eq!(sample_metric(&samples, "failed_jobs"), Some(0));
    assert_eq!(sample_metric(&samples, "kpu_steps"), Some(2));
    assert_eq!(sample_metric(&samples, "instructions"), Some(2));
    assert_eq!(sample_metric(&samples, "last_duration_ns"), Some(0));

    let faulted = [0x7f, 0x00, 0x00, 0x00];
    let (kpu, _sink, _bus) = kpu_bus(&faulted, None);
    enable(&kpu);
    assert_eq!(kpu.jobs(), 0);
    assert_eq!(kpu.failed_jobs(), 1);
    assert_eq!(kpu.kpu_steps(), 0);
    let profile = kpu
        .capability::<ProfileHookCapability>()
        .expect("profile hook");
    assert!(
        profile.summary().contains("failed_jobs=1"),
        "{}",
        profile.summary()
    );
    let samples = kpu
        .capability::<MetricsSourceCapability>()
        .expect("metrics")
        .sample_metrics();
    assert_eq!(sample_metric(&samples, "failed_jobs"), Some(1));
}
