//! JIT V2.2 chained translation-block dispatch tests.

#[path = "../../support/mod.rs"]
mod support;

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::boot::MachineCoreControl;
use rhetsim_core::bus::mem_bus::MemBus;
use rhetsim_core::mem::{MemAttrs, MemTarget};
use rhetsim_cpu_riscv::{RiscvCpu, RiscvCpuType};
use rhetsim_mem_dram::Dram;
use std::sync::Arc;

fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (rd << 7) | 0x13
}

fn lui(rd: u32, imm: u32) -> u32 {
    (imm << 12) | (rd << 7) | 0x37
}

fn bne(rs1: u32, rs2: u32, imm: i32) -> u32 {
    let u = imm as u32;
    (((u >> 12) & 1) << 31)
        | (((u >> 5) & 0x3F) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (1 << 12)
        | (((u >> 1) & 0xF) << 8)
        | (((u >> 11) & 1) << 7)
        | 0x63
}

fn jalr(rd: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (0 << 12) | (rd << 7) | 0x67
}

fn code_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn build_cpu(name: &str, dram: &Arc<Dram>) -> RiscvCpu {
    let mut bus = MemBus::new("tb-chain-bus");
    bus.map(
        Arc::clone(dram) as Arc<dyn MemTarget>,
        0,
        MemAttrs::rw(),
        None,
    )
    .expect("map dram");
    let mut cpu = RiscvCpu::with_bus_type(name, Arc::new(bus), 0, RiscvCpuType::default());
    cpu.set_jit_enabled(true);
    cpu.set_jit_hot_threshold(1);
    cpu.csr_mut().pmpaddr[0] = (1 << 54) - 1;
    cpu.csr_mut().pmpcfg[0] = 0x1F;
    let (ptr, base, size) = dram.host_info();
    MachineCoreControl::set_direct_memory(&mut cpu, ptr, base, size);
    cpu
}

fn materialize_x3(iterations: u32) -> (u32, i32) {
    let hi = (iterations.wrapping_add(0x800)) >> 12;
    let lo = iterations as i32 - (hi as i32) * 4096;
    (hi, lo)
}

fn loop_program(iterations: u32) -> Vec<u32> {
    let (hi, lo) = materialize_x3(iterations);
    let mut words = vec![
        addi(1, 0, 0), // x1 = acc
        addi(2, 0, 0), // x2 = i
        lui(3, hi),
    ];
    if lo != 0 {
        words.push(addi(3, 3, lo));
    }
    let loop_start = words.len();
    words.push(addi(1, 1, 1)); // loop: x1 += 1
    words.push(addi(2, 2, 1)); // x2 += 1
    words.push(bne(2, 3, -8)); // back to loop_start
    words.push(0x0000_0073); // ecall -> halt at mtvec 0
    let _ = loop_start;
    words
}

fn indirect_loop_program(iterations: u32) -> Vec<u32> {
    let func_pc = 0x100u32;
    let (hi, lo) = materialize_x3(iterations);
    let mut words = vec![
        addi(5, 0, func_pc as i32), // x5 = function address
        addi(6, 0, 0),              // x6 = callee accumulator
        addi(2, 0, 0),              // x2 = i
        lui(3, hi),
    ];
    if lo != 0 {
        words.push(addi(3, 3, lo));
    }
    words.push(jalr(1, 5, 0)); // call x5 -> func
    words.push(addi(2, 2, 1));
    words.push(bne(2, 3, -8)); // back to jalr
    words.push(0x0000_0073); // ecall -> halt
    while words.len() * 4 < func_pc as usize {
        words.push(0);
    }
    words.push(addi(6, 6, 1)); // func: x6 += 1
    words.push(jalr(0, 1, 0)); // ret to caller
    words
}

#[test]
fn chained_indirect_call_return_loop() {
    let iterations = 1_000_000u32;
    let dram = Arc::new(Dram::with_base("tb-chain-ic", 0x4000, 0));
    dram.write_bytes(0, &code_bytes(&indirect_loop_program(iterations)))
        .unwrap();
    let mut cpu = build_cpu("tb-chain-ic", &dram);
    cpu.set_pc(0);
    let start = std::time::Instant::now();
    let executed = cpu.exec(20_000_000).expect("run");
    let elapsed = start.elapsed();
    assert!(cpu.is_halted(), "program should halt");
    assert_eq!(cpu.reg(6), u64::from(iterations));
    let chain = cpu.jit_chain_stats().expect("jit engine");
    if chain.0 > 0 {
        assert!(
            chain.1 > chain.0 * 100,
            "indirect call/return loop should stay chained: {chain:?}"
        );
        assert!(
            chain.2 < chain.0 / 10,
            "steady-state indirect loop should have few chain slot misses: {chain:?}"
        );
    }
    eprintln!(
        "CHAIN_IC_BENCH executed={executed} elapsed_us={} chain={chain:?}",
        elapsed.as_micros()
    );
}

#[test]
fn chained_loop_correct_and_timing() {
    let iterations = 1_000_000u32;
    let dram = Arc::new(Dram::with_base("tb-chain-ram", 0x4000, 0));
    dram.write_bytes(0, &code_bytes(&loop_program(iterations)))
        .unwrap();
    let mut cpu = build_cpu("tb-chain", &dram);
    cpu.set_pc(0);
    let start = std::time::Instant::now();
    let executed = cpu.exec(10_000_000).expect("run");
    let elapsed = start.elapsed();
    assert!(cpu.is_halted(), "program should halt");
    assert_eq!(cpu.reg(1), u64::from(iterations));
    let chain = cpu.jit_chain_stats().expect("jit engine");
    if chain.0 > 0 {
        assert!(
            chain.1 > chain.0 * 100,
            "hot direct loop should chain many blocks per run: {chain:?}"
        );
        assert!(
            chain.2 < chain.0 / 10,
            "steady-state loop should have few chain slot misses: {chain:?}"
        );
    }
    eprintln!(
        "CHAIN_BENCH executed={executed} elapsed_us={} chain={chain:?}",
        elapsed.as_micros()
    );
}

#[test]
fn chained_budget_boundaries_preserve_exact_retirement() {
    let iterations = 20_000u32;
    let reference = {
        let dram = Arc::new(Dram::with_base("tb-chain-ref", 0x4000, 0));
        dram.write_bytes(0, &code_bytes(&loop_program(iterations)))
            .unwrap();
        let mut cpu = build_cpu("tb-chain-ref", &dram);
        cpu.set_pc(0);
        let steps = cpu.exec(1_000_000).expect("reference run");
        assert!(cpu.is_halted());
        (steps, cpu.reg(1))
    };
    for budget in [
        1u64, 2, 3, 7, 64, 127, 128, 129, 511, 1023, 1024, 1025, 4096,
    ] {
        let dram = Arc::new(Dram::with_base("tb-chain-budget", 0x4000, 0));
        dram.write_bytes(0, &code_bytes(&loop_program(iterations)))
            .unwrap();
        let mut cpu = build_cpu("tb-chain-budget", &dram);
        cpu.set_pc(0);
        let mut total = 0u64;
        let mut calls = 0u32;
        while !cpu.is_halted() {
            let steps = cpu.exec(budget).expect("budgeted run");
            assert!(steps >= 1, "budget {budget}: zero progress");
            assert!(
                steps <= budget,
                "budget {budget}: exec returned {steps} > budget"
            );
            total += steps;
            calls += 1;
            assert!(calls < 2_000_000, "budget {budget}: no halt");
        }
        assert_eq!(cpu.reg(1), u64::from(iterations), "budget {budget}");
        assert_eq!(total, reference.0, "budget {budget}: retired total differs");
        assert_eq!(cpu.reg(1), reference.1, "budget {budget}: acc differs");
    }
}

#[test]
fn smc_with_fence_i_invalidates_chained_blocks() {
    // Main program overwrites the target instruction at 0x100 with
    // `addi x4, x0, 42`, executes FENCE.I, then jumps there.
    let mut words = vec![
        addi(5, 0, 0x100), // x5 = target address
        lui(7, 0x02a00),
        addi(7, 7, 0x213), // x7 = 0x02a00213 = addi x4, x0, 42
        0x0072b023,        // sd x7, 0(x5)
        0x0000100f,        // fence.i
        jalr(0, 5, 0),     // jump to patched target (never returns)
    ];
    let main_len = words.len();
    let _ = main_len;
    // Target at 0x100 initially `addi x4, x0, 1; ecall`.
    while words.len() * 4 < 0x100 {
        words.push(0);
    }
    words.push(addi(4, 0, 1));
    words.push(0x0000_0073);

    let dram = Arc::new(Dram::with_base("tb-chain-smc", 0x4000, 0));
    dram.write_bytes(0, &code_bytes(&words)).unwrap();
    let mut cpu = build_cpu("tb-chain-smc", &dram);
    cpu.set_pc(0);
    cpu.exec(10_000).expect("run");
    assert!(cpu.is_halted(), "ecall at target should halt");
    assert_eq!(
        cpu.reg(4),
        42,
        "FENCE.I must expose the patched instruction"
    );
}
