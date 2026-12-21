use rhetsim_kit::backend::timing::TimingKind;
use rhetsim_kit::backend::timing::TimingModel;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::mem::{MemAttrs, MemTarget};
use rhetsim_kit::metrics::sample as sample_metric;
use rhetsim_kit::metrics::MetricsSource;
use rhetsim_kit::rhetsim_core::irq::IrqLine;
use rhetsim_kit::rhetsim_core::irq::IrqSink;
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::Clock;
use rhetsim_kpu_k230_model_api::isa;
use rhetsim_kpu_k230_model_api::L2_WINDOW_BASE;
use rhetsim_kpu_k230_model_api::REG_CTRL;
use rhetsim_kpu_k230_model_api::REG_END_PC;
use rhetsim_kpu_k230_model_api::REG_START_PC;
use rhetsim_kpu_k230_model_api::REG_STATUS;
use rhetsim_kpu_k230_model_api::REG_TIME_OUT;
use rhetsim_kpu_k230_model_api::STATUS_INTR;
use rhetsim_kpu_k230_model_api::STATUS_WORK_SHIFT;
use rhetsim_kpu_k230_model_api::WORK_ERROR;
use rhetsim_kpu_k230_model_api::WORK_IDLE;
use rhetsim_kpu_k230_model_api::WORK_RUNNING;
use rhetsim_kpu_k230_perf::analyze::replay_job;
use rhetsim_kpu_k230_perf::device::*;
use rhetsim_kpu_k230_perf::timing::KpuTiming;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::RwLock;

struct Ram {
    data: RwLock<Vec<u8>>,
}

impl Ram {
    fn new(size: usize) -> Self {
        Self {
            data: RwLock::new(vec![0u8; size]),
        }
    }
    fn bytes(&self, offset: usize, len: usize) -> Vec<u8> {
        self.data.read().unwrap()[offset..offset + len].to_vec()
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
        self.data.read().unwrap().len() as u64
    }
    fn read(&self, offset: u64, size: MemAccessSize) -> RhetResult<u64> {
        let data = self.data.read().unwrap();
        let start = offset as usize;
        let mut value = 0u64;
        for i in 0..size as usize {
            value |= u64::from(data[start + i]) << (i * 8);
        }
        Ok(value)
    }
    fn write(&self, offset: u64, size: MemAccessSize, value: u64) -> RhetResult<()> {
        let mut data = self.data.write().unwrap();
        let start = offset as usize;
        for i in 0..size as usize {
            data[start + i] = (value >> (i * 8)) as u8;
        }
        Ok(())
    }
}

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

fn table() -> Vec<u8> {
    vec![0u8; 512]
}

fn simple_program() -> Vec<u8> {
    let mut program = isa::encode("ADDI", &[("rd", 1), ("rs", 0), ("imm", 42)]).unwrap();
    program.extend(isa::encode("END", &[("rs", 0)]).unwrap());
    program
}

type TestPlatform = (Arc<KpuPerf>, Arc<Sink>, Arc<MemBus>, Arc<Ram>, Arc<Ram>);

fn build(program: &[u8], clock: Arc<AtomicU64>) -> TestPlatform {
    let mut bus = MemBus::new("kpu-perf-test");
    let ddr = Arc::new(Ram::new(0x1_0000));
    let l2 = Arc::new(Ram::new(0x1000));
    bus.map(ddr.clone(), 0, MemAttrs::rw(), None).unwrap();
    bus.map(l2.clone(), L2_WINDOW_BASE, MemAttrs::rw(), None)
        .unwrap();
    bus.write_bytes(0x100, program, 2, SecurityWorld::Root)
        .unwrap();
    bus.write_bytes(L2_WINDOW_BASE, &table(), 2, SecurityWorld::Root)
        .unwrap();
    let bus = Arc::new(bus);
    let sink = Arc::new(Sink {
        raises: AtomicU32::new(0),
        lowers: AtomicU32::new(0),
    });
    let mut kpu = KpuPerf::with_bus(
        "kpu0",
        0x8040_0000,
        KpuTiming::default(),
        clock,
        100,
        bus.clone(),
    );
    kpu.attach_irq(IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 189));
    (Arc::new(kpu), sink, bus, ddr, l2)
}

fn build_with_clock(program: &[u8], clock: Clock) -> TestPlatform {
    let mut bus = MemBus::new("kpu-perf-clock-test");
    let ddr = Arc::new(Ram::new(0x1_0000));
    let l2 = Arc::new(Ram::new(0x1000));
    bus.map(ddr.clone(), 0, MemAttrs::rw(), None).unwrap();
    bus.map(l2.clone(), L2_WINDOW_BASE, MemAttrs::rw(), None)
        .unwrap();
    bus.write_bytes(0x100, program, 2, SecurityWorld::Root)
        .unwrap();
    bus.write_bytes(L2_WINDOW_BASE, &table(), 2, SecurityWorld::Root)
        .unwrap();
    let bus = Arc::new(bus);
    let sink = Arc::new(Sink {
        raises: AtomicU32::new(0),
        lowers: AtomicU32::new(0),
    });
    let mut kpu = KpuPerf::with_clock(
        "kpu0",
        0x8040_0000,
        KpuTiming::default(),
        clock,
        100,
        TimingKind::Loose,
    );
    kpu.set_bus(bus.clone());
    kpu.attach_irq(IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 189));
    (Arc::new(kpu), sink, bus, ddr, l2)
}

#[test]
fn timing_model_advance_completes_jobs_and_reports_events() {
    let clock = Clock::manual();
    let (kpu, sink, _bus, _ddr, _l2) = build_with_clock(&simple_program(), clock.clone());
    enable(&kpu, 0x100, 0x1000);
    let deadline_ns = TimingModel::next_event_ns(kpu.as_ref()).expect("timing event");
    assert!(deadline_ns > 0);
    assert_eq!(TimingModel::timing_kind(kpu.as_ref()), TimingKind::Loose);
    let mut kpu = match Arc::try_unwrap(kpu) {
        Ok(unit) => unit,
        Err(_) => panic!("test holds the only KPU reference"),
    };
    kpu.advance(deadline_ns - 1).expect("advance early");
    assert_eq!(kpu.jobs(), 0);
    assert_eq!(TimingModel::take_events(&mut kpu), 0);
    kpu.advance(deadline_ns).expect("advance to deadline");
    assert_eq!(kpu.jobs(), 1);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
    assert_eq!(TimingModel::take_events(&mut kpu), 1);
    assert_eq!(TimingModel::take_events(&mut kpu), 0);
    assert_eq!(clock.now_ns(), deadline_ns);

    let samples = MetricsSource::sample_metrics(&kpu);
    assert_eq!(sample_metric(&samples, "jobs"), Some(1));
    assert_eq!(sample_metric(&samples, "kpu_steps"), Some(2));
    let reconstructed = PerfSnapshot::from_metric_samples(&samples).expect("snapshot");
    assert_eq!(reconstructed.jobs, 1);
    assert_eq!(reconstructed.replay_steps, kpu.replay_steps());
    assert_eq!(
        reconstructed.work.instructions,
        kpu.work().instructions,
        "work counters rebuild from metrics"
    );
    assert_eq!(
        reconstructed.last_duration_ns,
        kpu.snapshot().last_duration_ns
    );
}

fn enable(kpu: &KpuPerf, start: u32, end: u32) {
    kpu.write(REG_START_PC, MemAccessSize::U32, u64::from(start))
        .unwrap();
    kpu.write(REG_END_PC, MemAccessSize::U32, u64::from(end))
        .unwrap();
    kpu.write(REG_CTRL, MemAccessSize::U64, 0x0000_0009_0000_0009)
        .unwrap();
}

fn status(kpu: &KpuPerf) -> u64 {
    kpu.read(REG_STATUS, MemAccessSize::U64).unwrap()
}

#[test]
fn enable_is_running_until_the_modeled_deadline() {
    let clock = Arc::new(AtomicU64::new(0));
    let (kpu, sink, _bus, _ddr, _l2) = build(&simple_program(), clock);
    enable(&kpu, 0x100, 0x1000);
    assert_eq!((status(&kpu) >> STATUS_WORK_SHIFT) & 3, WORK_RUNNING);
    assert_eq!(status(&kpu) & STATUS_INTR, 0);
    assert_eq!(kpu.jobs(), 0);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 0);
    let deadline = kpu.next_event_tick().expect("deadline");
    assert!(deadline > 0);
    assert!(!kpu.poll(deadline - 1));
    assert_eq!(kpu.jobs(), 0);
    assert!(kpu.poll(deadline));
    assert_eq!((status(&kpu) >> STATUS_WORK_SHIFT) & 3, WORK_IDLE);
    assert_ne!(status(&kpu) & STATUS_INTR, 0);
    assert_eq!(kpu.jobs(), 1);
    assert_eq!(kpu.replay_steps(), 2, "ADDI + END");
    assert_eq!(kpu.work().jobs, 1);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
    // A second poll after completion is a no-op.
    assert!(!kpu.poll(deadline + 1000));
}

#[test]
fn modeled_deadline_matches_the_timing_model() {
    let clock = Arc::new(AtomicU64::new(0));
    let (kpu, _sink, _bus, _ddr, _l2) = build(&simple_program(), clock);
    enable(&kpu, 0x100, 0x1000);
    let deadline = kpu.next_event_tick().expect("deadline");
    // Recompute the expected duration from a one-element trace replay.
    let program = simple_program();
    let replay = replay_job(0, &program, &table(), 0x100, 0x1000, 100).unwrap();
    let mut one = replay.work;
    one.jobs = 1;
    let ns = KpuTiming::default().account(&one).duration_ns;
    let expected_ticks = ns.div_ceil(100).max(1);
    assert_eq!(deadline, expected_ticks);
}

#[test]
fn disable_cancels_a_running_job_without_accounting() {
    let clock = Arc::new(AtomicU64::new(0));
    let (kpu, sink, _bus, _ddr, _l2) = build(&simple_program(), clock);
    enable(&kpu, 0x100, 0x1000);
    let deadline = kpu.next_event_tick().expect("deadline");
    kpu.write(REG_CTRL, MemAccessSize::U64, 0x0000_0001_0000_0000)
        .unwrap();
    assert!(kpu.next_event_tick().is_none());
    assert!(!kpu.poll(deadline + 1000));
    assert_eq!(kpu.jobs(), 0);
    assert_eq!(kpu.replay_steps(), 0);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 0);
}

#[test]
fn double_enable_does_not_start_a_second_job() {
    let clock = Arc::new(AtomicU64::new(0));
    let (kpu, _sink, _bus, _ddr, _l2) = build(&simple_program(), clock);
    enable(&kpu, 0x100, 0x1000);
    let deadline = kpu.next_event_tick().expect("deadline");
    enable(&kpu, 0x100, 0x1000);
    assert_eq!(kpu.next_event_tick(), Some(deadline));
    assert!(kpu.poll(deadline));
    assert_eq!(kpu.jobs(), 1);
    assert!(!kpu.poll(deadline + 1000));
    assert_eq!(kpu.jobs(), 1);
}

#[test]
fn invalid_program_fails_immediately_with_an_irq() {
    let clock = Arc::new(AtomicU64::new(0));
    let (kpu, sink, _bus, _ddr, _l2) = build(&[0x7f, 0x00, 0x00, 0x00], clock);
    enable(&kpu, 0x100, 0x1000);
    assert_eq!((status(&kpu) >> STATUS_WORK_SHIFT) & 3, WORK_ERROR);
    assert_ne!(status(&kpu) & STATUS_INTR, 0);
    assert_eq!(kpu.jobs(), 0);
    assert_eq!(kpu.failed_jobs(), 1);
    assert_eq!(kpu.next_event_tick(), None);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
}

#[test]
fn step_budget_exhaustion_fails_the_job() {
    let clock = Arc::new(AtomicU64::new(0));
    let program = {
        let mut program = isa::encode("ADDI", &[("rd", 1), ("rs", 1), ("imm", 1)]).unwrap();
        program.extend(isa::encode("BEQ", &[("rs1", 0), ("rs2", 0), ("offset", 0xffc)]).unwrap());
        program
    };
    let (kpu, sink, _bus, _ddr, _l2) = build(&program, clock);
    kpu.write(REG_TIME_OUT, MemAccessSize::U32, 1).unwrap();
    enable(&kpu, 0x100, 0x1000);
    assert_eq!((status(&kpu) >> STATUS_WORK_SHIFT) & 3, WORK_ERROR);
    assert_eq!(kpu.failed_jobs(), 1);
    assert_eq!(kpu.jobs(), 0);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
}

#[test]
fn completes_without_writing_guest_memory() {
    let clock = Arc::new(AtomicU64::new(0));
    let (kpu, _sink, bus, ddr, l2) = build(&simple_program(), clock);
    let ddr_before = ddr.bytes(0x100, 64);
    let l2_before = l2.bytes(0, 512);
    enable(&kpu, 0x100, 0x1000);
    let deadline = kpu.next_event_tick().expect("deadline");
    assert!(kpu.poll(deadline));
    assert_eq!(ddr.bytes(0x100, 64), ddr_before);
    assert_eq!(l2.bytes(0, 512), l2_before);
    // The bus contents are still what the guest wrote.
    assert_eq!(
        bus.read_bytes(L2_WINDOW_BASE, 512, 2, SecurityWorld::Root)
            .unwrap(),
        l2_before
    );
}

#[test]
fn intr_clear_lowers_the_line() {
    let clock = Arc::new(AtomicU64::new(0));
    let (kpu, sink, _bus, _ddr, _l2) = build(&simple_program(), clock);
    enable(&kpu, 0x100, 0x1000);
    let deadline = kpu.next_event_tick().expect("deadline");
    assert!(kpu.poll(deadline));
    kpu.write(REG_CTRL, MemAccessSize::U64, 0x0000_0004_0000_0004)
        .unwrap();
    assert_eq!(status(&kpu) & STATUS_INTR, 0);
    assert!(sink.lowers.load(Ordering::SeqCst) >= 1);
}

#[test]
fn reset_clears_jobs_and_lowers_the_line() {
    use rhetsim_kit::unit::Unit;
    let clock = Arc::new(AtomicU64::new(0));
    let mut bus = MemBus::new("kpu-perf-reset");
    let ddr = Arc::new(Ram::new(0x1_0000));
    let l2 = Arc::new(Ram::new(0x1000));
    bus.map(ddr, 0, MemAttrs::rw(), None).unwrap();
    bus.map(l2, L2_WINDOW_BASE, MemAttrs::rw(), None).unwrap();
    bus.write_bytes(0x100, &simple_program(), 2, SecurityWorld::Root)
        .unwrap();
    bus.write_bytes(L2_WINDOW_BASE, &table(), 2, SecurityWorld::Root)
        .unwrap();
    let bus = Arc::new(bus);
    let sink = Arc::new(Sink {
        raises: AtomicU32::new(0),
        lowers: AtomicU32::new(0),
    });
    let mut kpu = KpuPerf::with_bus("kpu0", 0x8040_0000, KpuTiming::default(), clock, 100, bus);
    kpu.attach_irq(IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 189));
    enable(&kpu, 0x100, 0x1000);
    let deadline = kpu.next_event_tick().expect("deadline");
    assert!(kpu.poll(deadline));
    assert_eq!(kpu.jobs(), 1);
    kpu.reset().unwrap();
    assert_eq!(kpu.jobs(), 0);
    assert_eq!(kpu.replay_steps(), 0);
    assert_eq!(status(&kpu) & STATUS_INTR, 0);
    assert!(sink.lowers.load(Ordering::SeqCst) >= 1);
}
