//! Cross-hart atomic tests for the opt-in MTTCG CPU mode.
//!
//! Two harts share a DRAM bus and run hand-encoded RV64 programs. The AMO and
//! LR/SC programs both increment one shared counter; the final value must be
//! the sum of both harts' iterations for the interpreter and JIT engines.

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::boot::MachineCoreControl;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_core::unit::UnitExt;
use rhetsim_cpu_riscv::{AtomicMonitor, RiscvCpu, RiscvCpuType};
use rhetsim_mem_dram::Dram;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

const MEM_BASE: u64 = 0;
const MEM_SIZE: usize = 1 << 20;
const COUNTER_OFF: u64 = 0x100;
const MAX_STEPS: u64 = 4_000_000;

const T0: u32 = 5;
const T1: u32 = 6;
const T2: u32 = 7;
const T3: u32 = 28;
const T4: u32 = 29;

fn i_type(opcode: u32, rd: u32, funct3: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | opcode
}

fn b_type(opcode: u32, funct3: u32, rs1: u32, rs2: u32, offset: i32) -> u32 {
    let imm = offset as u32;
    let b12 = (imm >> 12) & 1;
    let b11 = (imm >> 11) & 1;
    let b10_5 = (imm >> 5) & 0x3F;
    let b4_1 = (imm >> 1) & 0xF;
    (b12 << 31)
        | (b10_5 << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (funct3 << 12)
        | (b4_1 << 8)
        | (b11 << 7)
        | opcode
}

fn amo(funct5: u32, rd: u32, funct3: u32, rs1: u32, rs2: u32) -> u32 {
    (funct5 << 27) | (rs2 << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | 0x2F
}

fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    i_type(0x13, rd, 0, rs1, imm)
}

fn bne(rs1: u32, rs2: u32, offset: i32) -> u32 {
    b_type(0x63, 1, rs1, rs2, offset)
}

fn counter_setup() -> u32 {
    // Low memory avoids RISC-V's LUI sign-extension on RV64.
    addi(T2, 0, COUNTER_OFF as i32)
}

/// `amoadd.w t3, t1, (t2)` in a loop, then ecall.
fn amo_program(iterations: u32) -> Vec<u32> {
    vec![
        addi(T0, 0, iterations as i32),
        addi(T1, 0, 1),
        counter_setup(),
        amo(0x00, T3, 2, T2, T1),
        addi(T0, T0, -1),
        bne(T0, 0, -8),
        0x0000_0073, // ecall
    ]
}

/// LR/SC increment loop: lr.w, addi, sc.w, retry on SC failure.
fn lrsc_program(iterations: u32) -> Vec<u32> {
    vec![
        addi(T0, 0, iterations as i32),
        counter_setup(),
        amo(0x02, T3, 2, T2, 0),  // lr.w t3, (t2)
        addi(T3, T3, 1),          // t3 = old + 1
        amo(0x03, T4, 2, T2, T3), // sc.w t4, t3, (t2)
        bne(T4, 0, -12),          // retry at lr.w
        addi(T0, T0, -1),
        bne(T0, 0, -20), // loop back to lr.w
        0x0000_0073,     // ecall
    ]
}

fn program_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn run_atomics(words: &[u32], jit: bool, raw: bool, harts: u64) -> u64 {
    let dram = Arc::new(Dram::with_base("dram", MEM_SIZE, MEM_BASE));
    dram.write_bulk(0, &program_bytes(words)).unwrap();
    let direct = if raw {
        Some(
            dram.enable_mttcg_raw()
                .expect("raw mode needs an aligned DRAM buffer"),
        )
    } else {
        None
    };

    let mut bus = MemBus::new("test-bus");
    bus.map(
        dram.clone() as Arc<dyn MemTarget>,
        MEM_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    let bus = Arc::new(bus);

    let clock = Arc::new(AtomicU64::new(0));
    let fence_epoch = Arc::new(AtomicU64::new(0));
    let monitor = Arc::new(AtomicMonitor::new());

    let mut handles = Vec::new();
    for hart in 0..harts {
        let bus = Arc::clone(&bus);
        let clock = Arc::clone(&clock);
        let fence_epoch = Arc::clone(&fence_epoch);
        let monitor = Arc::clone(&monitor);
        handles.push(std::thread::spawn(move || {
            let mut cpu = RiscvCpu::with_bus_type(
                &format!("hart{hart}"),
                bus,
                MEM_BASE,
                RiscvCpuType::default(),
            );
            if let Some(dm) = direct {
                cpu.set_direct_memory(dm.ptr(), dm.base(), dm.size());
            }
            cpu.csr_mut().mhartid = hart;
            cpu.set_reg(10, hart);
            cpu.set_pc(MEM_BASE);
            cpu.set_jit_enabled(jit);
            cpu.set_jit_hot_threshold(1);
            cpu.enable_mttcg(clock, fence_epoch, monitor);

            let mut steps = 0;
            while !cpu.is_halted() && steps < MAX_STEPS {
                steps += cpu.exec(1024).unwrap();
            }
            assert!(
                cpu.is_halted(),
                "hart {hart} did not halt within {MAX_STEPS} steps (pc=0x{:X}, insns={})",
                cpu.pc(),
                cpu.insn_count()
            );
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    dram.read(COUNTER_OFF, MemAccessSize::U64).unwrap()
}

/// Minimal MttcgPlatform for driving harts through the production runtime
/// path (`run_mttcg_boot`), which distributes one shared atomic monitor
/// itself instead of the tests hand-sharing one.
struct AdapterPlatform {
    clock: Arc<AtomicU64>,
    wake_hooks: Arc<AtomicU64>,
}

impl rhetsim_core::backend::mttcg::MttcgPlatform for AdapterPlatform {
    fn num_harts(&self) -> usize {
        2
    }
    fn shared_clock(&self) -> Arc<AtomicU64> {
        self.clock.clone()
    }
    fn mtime(&self) -> u64 {
        self.clock.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn tick(&self, steps: u64) {
        self.clock
            .fetch_add(steps, std::sync::atomic::Ordering::Relaxed);
    }
    fn set_wake_hook(&self, _hook: Option<rhetsim_core::wake::WakeHook>) {
        self.wake_hooks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    fn set_smp_claim(&self, _enabled: bool) {}
    fn take_uart_output(&self) -> Vec<u8> {
        Vec::new()
    }
}

/// AMO/LR/SC serialization through the production adapter: the runtime
/// distributes the monitor itself via `atomic_monitor_handle` /
/// `set_atomic_monitor`; the test never shares a monitor by hand.
fn run_atomics_via_adapter(words: &[u32], jit: bool) -> u64 {
    use rhetsim_core::backend::mttcg::MttcgHart;
    use rhetsim_cpu_riscv::RiscvCpu;

    let dram = Arc::new(Dram::with_base("dram", MEM_SIZE, MEM_BASE));
    dram.write_bulk(0, &program_bytes(words)).unwrap();
    let mut bus = MemBus::new("test-bus");
    bus.map(
        dram.clone() as Arc<dyn MemTarget>,
        MEM_BASE,
        MemAttrs::rw(),
        None,
    )
    .unwrap();
    let bus = Arc::new(bus);

    let platform: Arc<dyn rhetsim_core::backend::mttcg::MttcgPlatform> =
        Arc::new(AdapterPlatform {
            clock: Arc::new(AtomicU64::new(0)),
            wake_hooks: Arc::new(AtomicU64::new(0)),
        });
    let mut harts: Vec<Box<dyn MttcgHart>> = Vec::new();
    for hart in 0..2u64 {
        let mut cpu = RiscvCpu::with_bus_type(
            &format!("hart{hart}"),
            Arc::clone(&bus),
            MEM_BASE,
            RiscvCpuType::default(),
        );
        cpu.csr_mut().mhartid = hart;
        cpu.set_reg(10, hart);
        cpu.set_pc(MEM_BASE);
        cpu.set_jit_enabled(jit);
        harts.push(
            Box::new(cpu)
                .into_capability::<rhetsim_core::unit::MttcgHartCapability>((
                    hart as usize,
                    Arc::clone(&platform),
                ))
                .expect("riscv cpu supports mttcg"),
        );
    }

    let (restored, result) = rhetsim_runtime::mttcg::run_mttcg_boot(
        harts,
        Arc::clone(&platform),
        rhetsim_runtime::mttcg::MttcgBootSpec {
            stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            max_steps: MAX_STEPS,
            interactive: false,
            config: &rhetsim_runtime::mttcg::MttcgConfig {
                enabled: true,
                mode: Some(rhetsim_runtime::mttcg::MttcgMode::Safe),
                clock: rhetsim_runtime::mttcg::MttcgClock::Div,
                slice: 1,
            },
            mode: rhetsim_runtime::mttcg::MttcgMode::Safe,
            tuning: &rhetsim_runtime::mttcg::MttcgTuning {
                timebase_hz: 10_000_000,
                idle_slice_ticks: 100_000,
                idle_batch_jump: 10_000_000,
                idle_horizon_ticks: 36_000_000_000,
                idle_batch_rounds: 10_000,
                init_marker: b"INIT".to_vec(),
                early_stop_on_init: false,
            },
            console_out: &mut None,
            all_output: &mut Vec::new(),
            poll_io: None,
            device_poll: None,
            device_next_event: None,
            timeline: None,
            fence_epoch: Arc::new(AtomicU64::new(0)),
        },
    );
    result.expect("mttcg run");
    for hart in restored {
        assert!(hart.is_halted(), "hart did not halt (pc=0x{:X})", hart.pc());
    }
    dram.read(COUNTER_OFF, MemAccessSize::U64).unwrap()
}

#[test]
fn production_adapter_shares_the_monitor_for_amo() {
    for _ in 0..5 {
        assert_eq!(run_atomics_via_adapter(&amo_program(2000), true), 4000);
        assert_eq!(run_atomics_via_adapter(&amo_program(2000), false), 4000);
    }
}

#[test]
fn production_adapter_shares_the_monitor_for_lr_sc() {
    for _ in 0..5 {
        assert_eq!(run_atomics_via_adapter(&lrsc_program(1000), true), 2000);
        assert_eq!(run_atomics_via_adapter(&lrsc_program(1000), false), 2000);
    }
}

#[test]
fn mttcg_amo_add_is_atomic() {
    for _ in 0..10 {
        assert_eq!(run_atomics(&amo_program(2000), true, false, 2), 4000);
        assert_eq!(run_atomics(&amo_program(2000), false, false, 2), 4000);
    }
}

#[test]
fn mttcg_lr_sc_is_atomic() {
    for _ in 0..10 {
        assert_eq!(run_atomics(&lrsc_program(1000), true, false, 2), 2000);
        assert_eq!(run_atomics(&lrsc_program(1000), false, false, 2), 2000);
    }
}

#[test]
fn mttcg_fast_amo_add_is_atomic() {
    for _ in 0..10 {
        assert_eq!(run_atomics(&amo_program(2000), true, true, 2), 4000);
        assert_eq!(run_atomics(&amo_program(2000), false, true, 2), 4000);
    }
}

#[test]
fn mttcg_fast_lr_sc_is_atomic() {
    for _ in 0..10 {
        assert_eq!(run_atomics(&lrsc_program(1000), true, true, 2), 2000);
        assert_eq!(run_atomics(&lrsc_program(1000), false, true, 2), 2000);
    }
}

#[test]
fn mttcg_four_hart_amo_add_is_atomic() {
    for _ in 0..3 {
        assert_eq!(run_atomics(&amo_program(500), true, false, 4), 2000);
        assert_eq!(run_atomics(&amo_program(500), false, false, 4), 2000);
        assert_eq!(run_atomics(&amo_program(500), true, true, 4), 2000);
        assert_eq!(run_atomics(&amo_program(500), false, true, 4), 2000);
    }
}

#[test]
fn mttcg_four_hart_lr_sc_is_atomic() {
    for _ in 0..3 {
        assert_eq!(run_atomics(&lrsc_program(500), true, false, 4), 2000);
        assert_eq!(run_atomics(&lrsc_program(500), false, false, 4), 2000);
        assert_eq!(run_atomics(&lrsc_program(500), true, true, 4), 2000);
        assert_eq!(run_atomics(&lrsc_program(500), false, true, 4), 2000);
    }
}

fn sw(rs2: u32, rs1: u32) -> u32 {
    (rs2 << 20) | (rs1 << 15) | (2 << 12) | 0x23
}

/// A plain store (or two stores that restore the original value) between LR
/// and SC must invalidate the reservation and bump the monitor epoch. The SC
/// must fail even though the value is back to what LR loaded (value ABA).
#[test]
fn mttcg_sc_fails_after_value_aba_stores() {
    for jit in [false, true] {
        let dram = Arc::new(Dram::with_base("dram", 64 * 1024, MEM_BASE));
        dram.write_bulk(
            0x1000,
            &program_bytes(&[amo(0x02, 3, 2, 2, 0), amo(0x03, 5, 2, 2, 4)]),
        )
        .unwrap();
        dram.write_bulk(0x2000, &program_bytes(&[sw(1, 6)]))
            .unwrap();
        dram.write(0x800, MemAccessSize::U64, 42).unwrap();

        let mut bus = MemBus::new("aba-bus");
        bus.map(
            dram.clone() as Arc<dyn MemTarget>,
            MEM_BASE,
            MemAttrs::rw(),
            None,
        )
        .unwrap();
        let bus = Arc::new(bus);
        let clock = Arc::new(AtomicU64::new(0));
        let fence_epoch = Arc::new(AtomicU64::new(0));
        let monitor = Arc::new(AtomicMonitor::new());

        let mut hart0 =
            RiscvCpu::with_bus_type("hart0", Arc::clone(&bus), MEM_BASE, RiscvCpuType::default());
        hart0.csr_mut().mhartid = 0;
        hart0.set_reg(2, 0x800);
        hart0.set_pc(0x1000);
        hart0.set_jit_enabled(jit);
        hart0.set_jit_hot_threshold(1);
        hart0.enable_mttcg(
            Arc::clone(&clock),
            Arc::clone(&fence_epoch),
            Arc::clone(&monitor),
        );

        let mut hart1 =
            RiscvCpu::with_bus_type("hart1", Arc::clone(&bus), MEM_BASE, RiscvCpuType::default());
        hart1.csr_mut().mhartid = 1;
        hart1.set_reg(6, 0x800);
        hart1.set_reg(1, 43);
        hart1.set_pc(0x2000);
        hart1.set_jit_enabled(jit);
        hart1.set_jit_hot_threshold(1);
        hart1.enable_mttcg(clock, fence_epoch, monitor);

        hart0.exec(1).unwrap(); // LR.W x3, (x2)
        assert_eq!(hart0.reg(3), 42);
        assert!(hart0.reservation.is_some());

        hart1.exec(1).unwrap(); // SW x1=43, 0(x6)
        assert_eq!(dram.read(0x800, MemAccessSize::U64).unwrap(), 43);
        hart1.set_reg(1, 42);
        hart1.set_pc(0x2000);
        hart1.exec(1).unwrap(); // SW x1=42, 0(x6) restores value
        assert_eq!(dram.read(0x800, MemAccessSize::U64).unwrap(), 42);

        hart0.set_pc(0x1004);
        hart0.exec(1).unwrap(); // SC.W x5, x4, (x2)
        assert_eq!(hart0.reg(5), 1, "ABA stores must fail SC (jit={jit})");
        assert_eq!(
            dram.read(0x800, MemAccessSize::U64).unwrap(),
            42,
            "failing SC must not write (jit={jit})"
        );
    }
}
