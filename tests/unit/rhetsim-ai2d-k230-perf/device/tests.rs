use rhetsim_ai2d_k230_model_api::INTR_EXCEPTION;
use rhetsim_ai2d_k230_model_api::INTR_OK;
use rhetsim_ai2d_k230_model_api::REG_CALC_ENABLE_WORD;
use rhetsim_ai2d_k230_model_api::REG_INTR_CLEAR;
use rhetsim_ai2d_k230_model_api::REG_INTR_NUM;
use rhetsim_ai2d_k230_perf::device::*;
use rhetsim_ai2d_k230_perf::prepare::prepare;
use rhetsim_ai2d_k230_perf::prepare::Ai2dWorkCounters;
use rhetsim_ai2d_k230_perf::timing::Ai2dTiming;
use rhetsim_kit::backend::timing::TimingKind;
use rhetsim_kit::backend::timing::TimingModel;
use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::RhetResult;
use rhetsim_kit::mem::MemAccessSize;
use rhetsim_kit::mem::MemAttrs;
use rhetsim_kit::mem::MemTarget;
use rhetsim_kit::metrics::sample as sample_metric;
use rhetsim_kit::metrics::MetricsSource;
use rhetsim_kit::rhetsim_core::irq::IrqLine;
use rhetsim_kit::rhetsim_core::irq::IrqSink;
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kit::Clock;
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

/// 4x4 two-channel source, scale 2, one 2x2 tile at the origin.
fn valid_words() -> [u32; 36] {
    let mut w = [0u32; 36];
    w[0] = 0x1000;
    w[1] = 0x1010;
    w[2] = 0x1020;
    w[3] = 0x1030;
    w[4] = 0x2000;
    w[5] = 0x2004;
    w[6] = 0x2008;
    w[7] = 0x200c;
    w[8] = 4 | (4 << 16);
    w[10] = 2 | (2 << 16);
    w[12] = 2048.0f32.to_bits();
    w[15] = 2048.0f32.to_bits();
    w[18] = 2 | (2 << 3) | (1 << 8) | (3 << 24) | (3 << 28);
    w[31] = 2 | (2 << 16);
    w[34] = 0;
    w[35] = 0x8000_0000;
    w
}

type TestPlatform = (Arc<Ai2dPerf>, Arc<Sink>, Arc<AtomicU64>);

fn build(bus: Option<Arc<MemBus>>) -> TestPlatform {
    let clock = Arc::new(AtomicU64::new(0));
    let sink = Arc::new(Sink {
        raises: AtomicU32::new(0),
        lowers: AtomicU32::new(0),
    });
    let mut perf = match bus {
        Some(bus) => Ai2dPerf::with_bus(
            "ai2d0",
            0x8040_0C00,
            Ai2dTiming::default(),
            clock.clone(),
            100,
            bus,
        ),
        None => Ai2dPerf::new(
            "ai2d0",
            0x8040_0C00,
            Ai2dTiming::default(),
            clock.clone(),
            100,
        ),
    };
    perf.attach_irq(IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 191));
    (Arc::new(perf), sink, clock)
}

fn build_with_clock(clock: Clock) -> (Ai2dPerf, Arc<Sink>) {
    let sink = Arc::new(Sink {
        raises: AtomicU32::new(0),
        lowers: AtomicU32::new(0),
    });
    let mut perf = Ai2dPerf::with_clock(
        "ai2d0",
        0x8040_0C00,
        Ai2dTiming::default(),
        clock,
        100,
        TimingKind::Loose,
    );
    perf.attach_irq(IrqLine::new(sink.clone() as Arc<dyn IrqSink>, 191));
    (perf, sink)
}

#[test]
fn timing_model_advance_completes_batches_and_reports_events() {
    let clock = Clock::manual();
    let (mut perf, sink) = build_with_clock(clock.clone());
    write_words(&perf, &valid_words());
    let deadline_ns = TimingModel::next_event_ns(&perf).expect("timing event");
    assert!(deadline_ns > 0);
    assert_eq!(TimingModel::timing_kind(&perf), TimingKind::Loose);
    perf.advance(deadline_ns - 1).expect("advance early");
    assert_eq!(perf.jobs(), 0);
    assert_eq!(TimingModel::take_events(&mut perf), 0);
    perf.advance(deadline_ns).expect("advance to deadline");
    assert_eq!(perf.jobs(), 1);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
    assert_eq!(TimingModel::take_events(&mut perf), 1);
    assert_eq!(TimingModel::take_events(&mut perf), 0);
    assert_eq!(clock.now_ns(), deadline_ns);

    let samples = MetricsSource::sample_metrics(&perf);
    assert_eq!(sample_metric(&samples, "jobs"), Some(1));
    assert_eq!(sample_metric(&samples, "output_pixels"), Some(8));
    let reconstructed = PerfSnapshot::from_metric_samples(&samples).expect("snapshot");
    assert_eq!(reconstructed.jobs, 1);
    assert_eq!(
        reconstructed.work.output_pixels,
        perf.work().output_pixels,
        "work counters rebuild from metrics"
    );
    assert_eq!(
        reconstructed.last_duration_ns,
        perf.snapshot().last_duration_ns
    );
}

fn write_words(perf: &Ai2dPerf, words: &[u32; 36]) {
    for (index, word) in words.iter().enumerate() {
        perf.write(index as u64 * 4, MemAccessSize::U32, u64::from(*word))
            .expect("config word");
    }
}

fn trigger_empty(perf: &Ai2dPerf) {
    perf.write(REG_CALC_ENABLE_WORD, MemAccessSize::U32, 0x8000_0000)
        .expect("trigger");
}

fn intr_num(perf: &Ai2dPerf) -> u16 {
    perf.read(REG_INTR_NUM, MemAccessSize::U16).expect("intr") as u16
}

#[test]
fn trigger_arms_a_deadline_and_completes_with_work() {
    let (perf, sink, _clock) = build(None);
    write_words(&perf, &valid_words());
    assert_eq!(perf.jobs(), 0);
    assert_eq!(perf.failed_jobs(), 0);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 0);
    assert_eq!(intr_num(&perf), INTR_OK);
    let deadline = perf.next_event_tick().expect("deadline");
    assert!(deadline > 0);
    assert!(!perf.poll(deadline - 1));
    assert_eq!(perf.jobs(), 0);
    assert!(perf.poll(deadline));
    assert_eq!(perf.jobs(), 1);
    assert_eq!(perf.failed_jobs(), 0);
    let work = perf.work();
    assert_eq!(work.jobs, 1);
    assert_eq!(work.output_pixels, 8);
    assert_eq!(work.taps, 32);
    assert_eq!(work.src_bytes, 32);
    assert_eq!(work.dst_bytes, 8);
    assert_eq!(intr_num(&perf), INTR_OK);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
    assert!(!perf.poll(deadline + 1000));
    assert_eq!(perf.jobs(), 1);
}

#[test]
fn deadline_matches_the_timing_model() {
    let (perf, _sink, _clock) = build(None);
    let words = valid_words();
    write_words(&perf, &words);
    let deadline = perf.next_event_tick().expect("deadline");
    let work = prepare(&words).expect("job").work;
    let ns = Ai2dTiming::default().account(&work).duration_ns;
    assert_eq!(deadline, ns.div_ceil(100).max(1));
}

#[test]
fn exception_trigger_raises_an_irq_and_counts_a_failed_job() {
    let (perf, sink, _clock) = build(None);
    trigger_empty(&perf);
    assert_eq!(perf.jobs(), 0);
    assert_eq!(perf.failed_jobs(), 1);
    assert_eq!(perf.next_event_tick(), None);
    assert_eq!(intr_num(&perf), INTR_EXCEPTION);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
}

#[test]
fn rejected_trigger_preserves_in_flight_and_queued_tiles() {
    let (perf, sink, _clock) = build(None);
    write_words(&perf, &valid_words());
    let first_deadline = perf.next_event_tick().expect("first deadline");
    write_words(&perf, &valid_words());
    assert_eq!(perf.next_event_tick(), Some(first_deadline));

    // Corrupt the channel count so the next trigger is rejected while one
    // tile is active and a second is queued.
    perf.write(18 * 4, MemAccessSize::U32, 0)
        .expect("corrupt channel");
    trigger_empty(&perf);
    assert_eq!(perf.jobs(), 0);
    assert_eq!(perf.failed_jobs(), 1);
    assert_eq!(intr_num(&perf), INTR_EXCEPTION);
    assert_eq!(perf.next_event_tick(), Some(first_deadline));

    assert!(perf.poll(first_deadline));
    assert_eq!(perf.jobs(), 1);
    assert_eq!(perf.work().output_pixels, 8);
    let second_deadline = perf.next_event_tick().expect("second deadline");
    assert!(second_deadline > first_deadline);
    assert!(perf.poll(second_deadline));
    assert_eq!(perf.jobs(), 2);
    assert_eq!(perf.failed_jobs(), 1);
    assert_eq!(perf.work().output_pixels, 16);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 3);
}

#[test]
fn cmd_id_suppresses_the_completion_irq() {
    let (perf, sink, _clock) = build(None);
    let mut words = valid_words();
    words[25] |= 1 << 26;
    write_words(&perf, &words);
    let deadline = perf.next_event_tick().expect("deadline");
    assert!(!perf.poll(deadline));
    assert_eq!(perf.jobs(), 1);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 0);
    assert_eq!(intr_num(&perf), INTR_OK);
}

#[test]
fn ack_clears_the_irq() {
    let (perf, sink, _clock) = build(None);
    write_words(&perf, &valid_words());
    let deadline = perf.next_event_tick().expect("deadline");
    assert!(perf.poll(deadline));
    perf.write(REG_INTR_CLEAR, MemAccessSize::U32, 1)
        .expect("ack");
    assert!(sink.lowers.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        perf.read(REG_INTR_CLEAR, MemAccessSize::U32).expect("ack"),
        0
    );
}

#[test]
fn reset_clears_jobs_work_and_lowers_the_line() {
    use rhetsim_kit::unit::Unit;
    let (perf, sink, _clock) = build(None);
    write_words(&perf, &valid_words());
    let deadline = perf.next_event_tick().expect("deadline");
    assert!(perf.poll(deadline));
    assert_eq!(perf.jobs(), 1);
    let mut perf = Arc::try_unwrap(perf).ok().expect("sole owner");
    perf.reset().unwrap();
    assert_eq!(perf.jobs(), 0);
    assert_eq!(perf.work(), Ai2dWorkCounters::default());
    assert_eq!(intr_num(&perf), INTR_OK);
    assert!(sink.lowers.load(Ordering::SeqCst) >= 1);
}

#[test]
fn batch_triggers_queue_and_complete_serially() {
    let (perf, sink, _clock) = build(None);
    write_words(&perf, &valid_words());
    let first_deadline = perf.next_event_tick().expect("first deadline");
    // The vendor builder submits the whole batch before its single poll.
    write_words(&perf, &valid_words());
    assert_eq!(perf.next_event_tick(), Some(first_deadline));
    assert!(perf.poll(first_deadline));
    assert_eq!(perf.jobs(), 1);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
    let second_deadline = perf.next_event_tick().expect("second deadline");
    assert!(second_deadline > first_deadline);
    assert!(perf.poll(second_deadline));
    assert_eq!(perf.jobs(), 2);
    assert_eq!(perf.failed_jobs(), 0);
    assert_eq!(perf.work().output_pixels, 16);
    assert_eq!(perf.work().jobs, 2);
}

#[test]
fn masked_intermediate_tiles_defer_the_completion_irq() {
    let (perf, sink, _clock) = build(None);
    let mut masked = valid_words();
    masked[31] |= 1 << 30;
    write_words(&perf, &masked);
    let first_deadline = perf.next_event_tick().expect("first deadline");
    write_words(&perf, &valid_words());
    assert!(!perf.poll(first_deadline));
    assert_eq!(perf.jobs(), 1);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 0);
    let second_deadline = perf.next_event_tick().expect("second deadline");
    assert!(perf.poll(second_deadline));
    assert_eq!(perf.jobs(), 2);
    assert_eq!(sink.raises.load(Ordering::SeqCst), 1);
}

#[test]
fn completes_without_writing_guest_memory() {
    let mut bus = MemBus::new("ai2d-perf-test");
    let ram = Arc::new(Ram::new(0x1_0000));
    bus.map(ram.clone(), 0, MemAttrs::rw(), None).unwrap();
    let bus = Arc::new(bus);
    bus.write_bytes(0x1000, &[0xA5u8; 64], 3, SecurityWorld::Root)
        .unwrap();
    let before = ram.bytes(0x1000, 64);
    let (perf, _sink, _clock) = build(Some(bus.clone()));
    write_words(&perf, &valid_words());
    let deadline = perf.next_event_tick().expect("deadline");
    assert!(perf.poll(deadline));
    assert_eq!(ram.bytes(0x1000, 64), before);
    assert_eq!(
        bus.read_bytes(0x1000, 64, 3, SecurityWorld::Root).unwrap(),
        before
    );
}

#[test]
fn pending_queue_depth_is_bounded() {
    let (perf, _sink, _clock) = build(None);
    for _ in 0..(MAX_PENDING_JOBS + 2) {
        write_words(&perf, &valid_words());
    }
    assert_eq!(perf.failed_jobs(), 1);
    assert_eq!(intr_num(&perf), INTR_EXCEPTION);
    assert!(perf.snapshot().pending);
}

#[test]
fn unmapped_or_read_only_dma_fails_like_the_functional_model() {
    // Destination at 0x2000 lies outside the 0x1800 window.
    let mut small = MemBus::new("ai2d-perf-small");
    small
        .map(Arc::new(Ram::new(0x1800)), 0, MemAttrs::rw(), None)
        .unwrap();
    let (perf, _sink, _clock) = build(Some(Arc::new(small)));
    write_words(&perf, &valid_words());
    assert_eq!(perf.failed_jobs(), 1);
    assert_eq!(intr_num(&perf), INTR_EXCEPTION);
    assert!(perf.next_event_tick().is_none());
    assert!(!perf.snapshot().pending);

    // Read-only mapping: source reads validate, destination writes fail.
    let mut ro = MemBus::new("ai2d-perf-ro");
    ro.map(Arc::new(Ram::new(0x4000)), 0, MemAttrs::ro(), None)
        .unwrap();
    let (perf, _sink, _clock) = build(Some(Arc::new(ro)));
    write_words(&perf, &valid_words());
    assert_eq!(perf.failed_jobs(), 1);
    assert_eq!(intr_num(&perf), INTR_EXCEPTION);
    assert!(perf.next_event_tick().is_none());
}
