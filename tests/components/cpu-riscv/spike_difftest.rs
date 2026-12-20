//! Instruction-level difftest against Spike.
//!
//! Set `RHETSIM_SPIKE` to a Spike binary and `RHETSIM_ISA_TESTS` to the
//! directory containing the prebuilt `rv64*-p-*` ELF files (the same layout
//! `./run.sh test isa` produces). The test is a no-op when either variable is
//! absent, matching the other integration tests.
//!
//! Spike runs each test with its execution log and `--log-commits`; the log
//! records every retired instruction's architectural writes, memory accesses,
//! and every trap's cause, EPC and `tval`. The test replays the same ELF in the
//! interpreter one instruction at a time and compares state at every step,
//! stopping at the first instruction of the `write_tohost` pass/fail loop. Each
//! applicable test also runs under the JIT and must match the interpreter's
//! final architectural state and test memory.
//!
//! The Spike ISA is the `virt` CPU profile's `dts_isa` string: no flags are
//! enabled just to accommodate an implementation choice. Tests that require an
//! extension not declared by the profile are excluded explicitly below.

#[path = "../../support/mod.rs"]
mod support;

use rhetsim_core::backend::execution::ExecutionBackend;
use rhetsim_core::boot::MachineCoreControl;
use rhetsim_cpu_riscv::csr::{MCAUSE_INTERRUPT, PRV_M, PRV_S};
use rhetsim_cpu_riscv::mmu::{translate_sv39, AccessType};
use rhetsim_cpu_riscv::{RiscvCpu, RiscvCpuType};
use std::path::{Path, PathBuf};
use std::process::Command;
use support::cpu::cpu_with_ram_type;
use support::riscv_tests::{is_riscv_ptest, parse_image, Image, MEM_BASE, MEM_SIZE};

const MAX_COMMITS: usize = 400_000;
const SPIKE_TIMEOUT_SECS: u64 = 60;
const MAX_JIT_STEPS: u64 = 4_000_000;
const JIT_SLICE: u64 = 20_000;

/// Tests that are outside the declared `virt` profile and need an extension or
/// EEI choice that Spike models differently. Each exclusion is keyed to the
/// extension it needs rather than being a blanket "known failure".
struct ProfileExclusion {
    test: &'static str,
    extension: &'static str,
    reason: &'static str,
}

const PROFILE_EXCLUSIONS: &[ProfileExclusion] = &[
    ProfileExclusion {
        test: "rv64mi-p-breakpoint",
        extension: "Sdtrig",
        reason: "requires debug triggers (tcontrol/tselect/tdata), not implemented or declared by the virt profile",
    },
    ProfileExclusion {
        test: "rv64mi-p-ma_addr",
        extension: "Zicclsm",
        reason: "misaligned load/store trapping is an EEI choice: Spike traps without Zicclsm while RhetSim executes them, and the virt profile does not declare Zicclsm",
    },
    ProfileExclusion {
        test: "rv64ui-p-ma_data",
        extension: "Zicclsm",
        reason: "requires hardware misaligned load/store support (Zicclsm), not declared by the virt profile",
    },
];

#[derive(Debug)]
struct Commit {
    pc: u64,
    priv_mode: u8,
    insn: u32,
    x_writes: Vec<(usize, u64)>,
    f_writes: Vec<(usize, u64)>,
    csr_writes: Vec<(u16, u64)>,
    mem: Vec<MemAccess>,
}

#[derive(Debug)]
struct MemAccess {
    addr: u64,
    /// `None` for a load log; `Some((value, bytes))` for a store log.
    store: Option<(u64, u8)>,
}

#[derive(Debug, Clone)]
struct TrapEvent {
    interrupt: bool,
    cause: u64,
    epc: u64,
    tval: Option<u64>,
}

#[derive(Debug)]
enum Event {
    Commit(Commit),
    Trap(TrapEvent),
}

fn hex(token: &str) -> Result<u64, String> {
    let digits = token
        .strip_prefix("0x")
        .ok_or_else(|| format!("expected hex value, got {token:?}"))?;
    u64::from_str_radix(digits, 16).map_err(|e| format!("bad hex {token:?}: {e}"))
}

fn parse_store_value(token: &str) -> Result<(u64, u8), String> {
    let digits = token
        .strip_prefix("0x")
        .ok_or_else(|| format!("expected hex store value, got {token:?}"))?;
    let bytes = match digits.len() {
        2 => 1,
        4 => 2,
        8 => 4,
        16 => 8,
        _ => {
            return Err(format!(
                "store value {token:?} has unexpected width ({} hex digits)",
                digits.len()
            ))
        }
    };
    let value =
        u64::from_str_radix(digits, 16).map_err(|e| format!("bad store value {token:?}: {e}"))?;
    Ok((value, bytes))
}

fn parse_commit(line: &str) -> Result<Option<Commit>, String> {
    let Some(rest) = line.strip_prefix("core") else {
        return Ok(None);
    };
    let mut parts = rest.split_whitespace();
    // "0:" "3" "0xpc" "(0xinsn)" then the written state.
    let _hart = parts.next().ok_or("missing hart")?;
    let priv_token = parts.next().ok_or("missing privilege")?;
    if priv_token.starts_with("0x") {
        // Verbose disassembly line; not a commit record.
        return Ok(None);
    }
    let priv_mode: u8 = priv_token
        .parse()
        .map_err(|e| format!("bad privilege {priv_token:?}: {e}"))?;
    let pc = hex(parts.next().ok_or("missing pc")?)?;
    let insn_token = parts.next().ok_or("missing instruction")?;
    let insn_digits = insn_token
        .strip_prefix("(0x")
        .and_then(|t| t.strip_suffix(')'))
        .ok_or_else(|| format!("bad instruction token {insn_token:?}"))?;
    let insn = u32::from_str_radix(insn_digits, 16)
        .map_err(|e| format!("bad instruction {insn_token:?}: {e}"))?;

    let mut commit = Commit {
        pc,
        priv_mode,
        insn,
        x_writes: Vec::new(),
        f_writes: Vec::new(),
        csr_writes: Vec::new(),
        mem: Vec::new(),
    };

    while let Some(token) = parts.next() {
        if token == "mem" {
            let addr_token = parts.next().ok_or("mem without address")?;
            let addr = hex(addr_token)?;
            let store = if parts.clone().next().is_some_and(|t| t.starts_with("0x")) {
                let value_token = parts.next().ok_or("store mem without value")?;
                Some(parse_store_value(value_token)?)
            } else {
                None
            };
            commit.mem.push(MemAccess { addr, store });
            continue;
        }
        if let Some(idx) = token.strip_prefix('x') {
            if let Ok(idx) = idx.parse::<usize>() {
                let value = hex(parts.next().ok_or("x write without value")?)?;
                commit.x_writes.push((idx, value));
                continue;
            }
        }
        if let Some(idx) = token.strip_prefix('f') {
            if let Ok(idx) = idx.parse::<usize>() {
                let value = hex(parts.next().ok_or("f write without value")?)?;
                commit.f_writes.push((idx, value));
                continue;
            }
        }
        if let Some(csr) = token.strip_prefix('c') {
            if let Some((num, _name)) = csr.split_once('_') {
                let addr: u16 = num.parse().map_err(|e| format!("bad csr {token:?}: {e}"))?;
                let value = hex(parts.next().ok_or("csr write without value")?)?;
                commit.csr_writes.push((addr, value));
                continue;
            }
        }
        return Err(format!("unrecognised commit token {token:?} in {line:?}"));
    }
    Ok(Some(commit))
}

fn trap_cause(name: &str) -> Result<u64, String> {
    match name.trim_end_matches(',') {
        "trap_instruction_address_misaligned" => Ok(0),
        "trap_instruction_access_fault" => Ok(1),
        "trap_illegal_instruction" => Ok(2),
        "trap_breakpoint" => Ok(3),
        "trap_load_address_misaligned" => Ok(4),
        "trap_load_access_fault" => Ok(5),
        "trap_store_address_misaligned" => Ok(6),
        "trap_store_access_fault" => Ok(7),
        "trap_user_ecall" => Ok(8),
        "trap_supervisor_ecall" => Ok(9),
        "trap_virtual_supervisor_ecall" => Ok(10),
        "trap_machine_ecall" => Ok(11),
        "trap_instruction_page_fault" => Ok(12),
        "trap_load_page_fault" => Ok(13),
        "trap_store_page_fault" => Ok(15),
        "trap_double_trap" => Ok(16),
        "trap_software_check" => Ok(18),
        "trap_instruction_guest_page_fault" => Ok(20),
        "trap_load_guest_page_fault" => Ok(21),
        "trap_virtual_instruction" => Ok(22),
        "trap_store_guest_page_fault" => Ok(23),
        other => Err(format!("unknown Spike trap {other:?}")),
    }
}

fn parse_events(log: &str) -> Result<Vec<Event>, String> {
    let mut events = Vec::new();
    let mut pending_tval: Option<usize> = None;
    for line in log.lines() {
        let Some(rest) = line.strip_prefix("core") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let Some(_hart) = parts.next() else {
            continue;
        };
        let Some(kind) = parts.next() else {
            continue;
        };
        if kind != "tval" {
            pending_tval = None;
        }
        match kind {
            "exception" => {
                let name = parts.next().ok_or("exception without kind")?;
                let (interrupt, cause) = if name == "interrupt" {
                    let number = parts.next().ok_or("interrupt without number")?;
                    let digits = number
                        .trim_end_matches(',')
                        .strip_prefix('#')
                        .ok_or_else(|| format!("bad interrupt number {number:?}"))?;
                    let cause: u64 = digits
                        .parse()
                        .map_err(|e| format!("bad interrupt number {number:?}: {e}"))?;
                    (true, cause)
                } else {
                    (false, trap_cause(name)?)
                };
                let epc_keyword = parts.next().ok_or("exception without epc keyword")?;
                if epc_keyword != "epc" {
                    return Err(format!("expected 'epc' in {line:?}"));
                }
                let epc = hex(parts.next().ok_or("exception without epc")?)?;
                events.push(Event::Trap(TrapEvent {
                    interrupt,
                    cause,
                    epc,
                    tval: None,
                }));
                pending_tval = Some(events.len() - 1);
            }
            "tval" => {
                let value = hex(parts.next().ok_or("tval without value")?)?;
                let index = pending_tval
                    .take()
                    .ok_or_else(|| format!("tval without a trap in {line:?}"))?;
                if let Some(Event::Trap(trap)) = events.get_mut(index) {
                    trap.tval = Some(value);
                }
            }
            ">>>>" | "Executed" => {}
            token if token.starts_with("0x") => {
                // Verbose disassembly line.
            }
            _ => {
                if let Some(commit) = parse_commit(line)? {
                    events.push(Event::Commit(commit));
                }
            }
        }
    }
    Ok(events)
}

fn spike_trace(
    spike: &Path,
    isa: &str,
    elf: &Path,
    timeout_secs: u64,
) -> Result<Vec<Event>, String> {
    let output = Command::new("timeout")
        .arg(timeout_secs.to_string())
        .arg(spike)
        .arg(format!("--isa={isa}"))
        .arg("-l")
        .arg("--log-commits")
        .arg(elf)
        .output()
        .map_err(|e| format!("spawn {}: {e}", spike.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(5).collect();
        return Err(format!(
            "spike exited with {}: {}",
            output.status,
            tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
        ));
    }

    let log = String::from_utf8_lossy(&output.stderr);
    let events = parse_events(&log)?;
    if !events.iter().any(|event| matches!(event, Event::Commit(_))) {
        return Err("spike produced no commit records".to_string());
    }
    Ok(events)
}

fn fp_bits_equal(a: u64, b: u64) -> bool {
    if a == b {
        return true;
    }
    // NaN results may carry implementation-chosen payloads; compare the NaN
    // class (and NaN-boxing) instead of the payload.
    let both_f64 = f64::from_bits(a).is_nan() && f64::from_bits(b).is_nan();
    let both_f32 = f32::from_bits(a as u32).is_nan()
        && f32::from_bits(b as u32).is_nan()
        && (a >> 32) == (b >> 32);
    both_f64 || both_f32
}

fn csr_value(cpu: &RiscvCpu, addr: u16) -> Option<u64> {
    cpu.csr().read(addr, cpu.time())
}

#[derive(Debug, Clone, Copy)]
struct TrapCsrs {
    priv_mode: u8,
    mcause: u64,
    mepc: u64,
    mtval: u64,
    scause: u64,
    sepc: u64,
    stval: u64,
}

fn trap_csrs(cpu: &RiscvCpu) -> TrapCsrs {
    let csr = cpu.csr();
    TrapCsrs {
        priv_mode: cpu.priv_mode(),
        mcause: csr.mcause,
        mepc: csr.mepc,
        mtval: csr.mtval,
        scause: csr.scause,
        sepc: csr.sepc,
        stval: csr.stval,
    }
}

/// Address the CPU will trap to for the highest-priority pending interrupt.
fn pending_interrupt_target(cpu: &RiscvCpu) -> Option<u64> {
    let cause = cpu.csr().pending_interrupt(cpu.priv_mode())?;
    let delegated = cpu.priv_mode() <= PRV_S && cpu.csr().is_delegated(MCAUSE_INTERRUPT | cause);
    let tvec = if delegated {
        cpu.csr().stvec
    } else {
        cpu.csr().mtvec
    };
    let base = tvec & !0x3;
    Some(if tvec & 0x3 == 1 {
        base + cause * 4
    } else {
        base
    })
}

fn check_insn(cpu: &RiscvCpu, commit: &Commit, index: usize, name: &str) -> Result<(), String> {
    let word = cpu.read_phys(commit.pc, 4) as u32;
    let mask = if word & 0x3 == 0x3 {
        0xffff_ffff
    } else {
        0xffff
    };
    if word & mask != commit.insn & mask {
        return Err(format!(
            "{name}: commit {index} at pc {:#x}: insn {:#010x} != spike {:#010x}",
            commit.pc, word, commit.insn
        ));
    }
    Ok(())
}

fn check_trap(cpu: &RiscvCpu, trap: &TrapEvent, index: usize, name: &str) -> Result<(), String> {
    let expected_cause = if trap.interrupt {
        MCAUSE_INTERRUPT | trap.cause
    } else {
        trap.cause
    };
    let state = trap_csrs(cpu);
    let (cause, epc, tval, target) = match state.priv_mode {
        PRV_M => (state.mcause, state.mepc, state.mtval, "M"),
        PRV_S => (state.scause, state.sepc, state.stval, "S"),
        other => {
            return Err(format!(
                "{name}: trap {index} at pc {:#x}: unexpected target privilege {other}",
                trap.epc
            ))
        }
    };
    if cause != expected_cause {
        return Err(format!(
            "{name}: trap {index} at pc {:#x}: {target}cause {cause:#x} != spike {expected_cause:#x} ({trap:?})",
            trap.epc
        ));
    }
    if epc != trap.epc {
        return Err(format!(
            "{name}: trap {index}: {target}epc {epc:#x} != spike {:#x}",
            trap.epc
        ));
    }
    let expected_tval = trap.tval.unwrap_or(0);
    if tval != expected_tval {
        return Err(format!(
            "{name}: trap {index} at pc {:#x}: {target}tval {tval:#x} != spike {expected_tval:#x}",
            trap.epc
        ));
    }
    Ok(())
}

fn check_writes(cpu: &RiscvCpu, commit: &Commit, index: usize, name: &str) -> Result<(), String> {
    // mvendorid/marchid/mimpid are implementation-defined: Spike and RhetSim
    // report different IDs by design, so skip the destination of reads of them.
    let id_read = commit.insn & 0x7f == 0x73
        && matches!((commit.insn >> 12) & 0x7, 2 | 3)
        && matches!(commit.insn >> 20, 0xF11..=0xF13);
    let id_rd = ((commit.insn >> 7) & 0x1f) as usize;

    for &(reg, expected) in &commit.x_writes {
        if id_read && reg == id_rd {
            continue;
        }
        let actual = cpu.reg(reg);
        if actual != expected {
            return Err(format!(
                "{name}: commit {index} at pc {:#x} ({:#010x}): x{reg} {:#x} != spike {:#x}",
                commit.pc, commit.insn, actual, expected
            ));
        }
    }
    for &(reg, expected) in &commit.f_writes {
        let actual = cpu.freg(reg);
        if !fp_bits_equal(actual, expected) {
            return Err(format!(
                "{name}: commit {index} at pc {:#x} ({:#010x}): f{reg} {:#x} != spike {:#x}",
                commit.pc, commit.insn, actual, expected
            ));
        }
    }
    for &(addr, expected) in &commit.csr_writes {
        let Some(actual) = csr_value(cpu, addr) else {
            // Spike's H-mode-enabled build logs the mvip (0x309) alias when
            // guest code writes mip; the virt profile does not implement H.
            if addr == 0x309 {
                continue;
            }
            return Err(format!(
                "{name}: commit {index} at pc {:#x} ({:#010x}): spike wrote CSR {addr:#x} but RhetSim does not implement it",
                commit.pc, commit.insn
            ));
        };
        // mip/sip include externally pending interrupt bits (MTIP from the
        // platform timer, etc.); compare only the software-writable bits.
        let mask = if addr == 0x344 {
            (1 << 1) | (1 << 3) | (1 << 5) | (1 << 9) | (1 << 13)
        } else {
            u64::MAX
        };
        if actual & mask != expected & mask {
            return Err(format!(
                "{name}: commit {index} at pc {:#x} ({:#010x}): csr {addr:#x} {actual:#x} != spike {expected:#x}",
                commit.pc, commit.insn
            ));
        }
    }
    Ok(())
}

fn effective_priv_mode(cpu: &RiscvCpu) -> u8 {
    let mstatus = cpu.csr().mstatus;
    if cpu.priv_mode() == PRV_M && mstatus & (1 << 17) != 0 {
        ((mstatus >> 11) & 0x3) as u8
    } else {
        cpu.priv_mode()
    }
}

fn translate_virtual(cpu: &RiscvCpu, va: u64, access: AccessType) -> Result<u64, String> {
    let mstatus = cpu.csr().mstatus;
    translate_sv39(
        va,
        cpu.csr().satp,
        access,
        effective_priv_mode(cpu),
        mstatus,
        0,
        &|addr| cpu.read_phys(addr, 8),
    )
    .map_err(|fault| {
        format!(
            "translate {va:#x} failed with cause {} tval {:#x}",
            fault.cause, fault.tval
        )
    })
}

type PreparedMem = Vec<Option<(u64, u8, u64)>>;

/// Translate the memory addresses Spike logged for a commit using the state
/// before the instruction executes. Store entries become `(pa, bytes, value)`;
/// load entries are validated for translation only (their value is checked by
/// the destination register write).
fn prepare_memory(
    cpu: &RiscvCpu,
    commit: &Commit,
    index: usize,
    name: &str,
) -> Result<PreparedMem, String> {
    let mut prepared = Vec::with_capacity(commit.mem.len());
    for access in &commit.mem {
        match access.store {
            Some((expected, bytes)) => {
                let pa = translate_virtual(cpu, access.addr, AccessType::Store).map_err(|e| {
                    format!(
                        "{name}: commit {index} at pc {:#x}: store mem {:#x}: {e}",
                        commit.pc, access.addr
                    )
                })?;
                prepared.push(Some((pa, bytes, expected)));
            }
            None => {
                translate_virtual(cpu, access.addr, AccessType::Load).map_err(|e| {
                    format!(
                        "{name}: commit {index} at pc {:#x}: load mem {:#x}: {e}",
                        commit.pc, access.addr
                    )
                })?;
                prepared.push(None);
            }
        }
    }
    Ok(prepared)
}

fn verify_memory(
    cpu: &RiscvCpu,
    commit: &Commit,
    prepared: &PreparedMem,
    index: usize,
    name: &str,
) -> Result<(), String> {
    for (access, prepared) in commit.mem.iter().zip(prepared) {
        let Some((pa, bytes, expected)) = prepared else {
            continue;
        };
        let mask = if *bytes == 8 {
            u64::MAX
        } else {
            (1u64 << (*bytes as u32 * 8)) - 1
        };
        let actual = cpu.read_phys(*pa, *bytes as usize) & mask;
        if actual != expected & mask {
            return Err(format!(
                "{name}: commit {index} at pc {:#x} ({:#010x}): store {expected:#x} ({bytes}B) at va {:#x} (pa {pa:#x}), memory is {actual:#x}",
                commit.pc, commit.insn, access.addr
            ));
        }
    }
    Ok(())
}

fn run_interpreter(
    image: &Image,
    trace: &[Event],
    name: &str,
    write_tohost: u64,
) -> Result<RiscvCpu, String> {
    let mut cpu = cpu_with_ram_type("spike-difftest", MEM_SIZE, MEM_BASE, RiscvCpuType::Virt);
    cpu.set_jit_enabled(false);
    for (offset, bytes) in &image.segments {
        cpu.load_binary(bytes, *offset).expect("load binary");
    }
    cpu.set_pc(image.entry);
    cpu.set_reg(10, 0); // a0 = hartid
    cpu.set_reg(11, 0); // a1 = DTB

    let mut pending_interrupt: Option<TrapEvent> = None;
    let mut commit_index = 0usize;
    for event in trace {
        match event {
            Event::Trap(trap) if trap.interrupt => {
                if pending_interrupt.is_some() {
                    return Err(format!(
                        "{name}: commit {commit_index}: consecutive interrupts before commit"
                    ));
                }
                let pending = cpu.csr().pending_interrupt(cpu.priv_mode());
                if pending != Some(trap.cause) {
                    return Err(format!(
                        "{name}: commit {commit_index}: spike interrupt #{} but RhetSim pending interrupt is {:?}",
                        trap.cause, pending
                    ));
                }
                pending_interrupt = Some(trap.clone());
            }
            Event::Trap(trap) => {
                if pending_interrupt.is_some() {
                    return Err(format!(
                        "{name}: commit {commit_index}: synchronous trap while interrupt pending"
                    ));
                }
                if cpu.pc() != trap.epc {
                    return Err(format!(
                        "{name}: commit {commit_index}: spike trapped at {:#x}, RhetSim pc is {:#x}",
                        trap.epc,
                        cpu.pc()
                    ));
                }
                cpu.exec(1).map_err(|e| {
                    format!(
                        "{name}: commit {commit_index} trap at {:#x}: {e:?}",
                        trap.epc
                    )
                })?;
                check_trap(&cpu, trap, commit_index, name)?;
            }
            Event::Commit(commit) => {
                if let Some(interrupt) = pending_interrupt.take() {
                    let target = pending_interrupt_target(&cpu).ok_or_else(|| {
                        format!(
                            "{name}: commit {commit_index}: spike interrupt #{} but RhetSim has none pending",
                            interrupt.cause
                        )
                    })?;
                    if target != commit.pc {
                        return Err(format!(
                            "{name}: commit {commit_index}: pending interrupt vectors to {target:#x}, spike commits {:#x}",
                            commit.pc
                        ));
                    }
                    check_insn(&cpu, commit, commit_index, name)?;
                    cpu.exec(1)
                        .map_err(|e| format!("{name}: commit {commit_index}: {e:?}"))?;
                    check_trap(&cpu, &interrupt, commit_index, name)?;
                    if cpu.priv_mode() != commit.priv_mode {
                        return Err(format!(
                            "{name}: commit {commit_index} at pc {:#x}: priv {} != spike {}",
                            commit.pc,
                            cpu.priv_mode(),
                            commit.priv_mode
                        ));
                    }
                    check_writes(&cpu, commit, commit_index, name)?;
                    let prepared = prepare_memory(&cpu, commit, commit_index, name)?;
                    verify_memory(&cpu, commit, &prepared, commit_index, name)?;
                    commit_index += 1;
                    continue;
                } else {
                    if cpu.pc() != commit.pc {
                        let state = trap_csrs(&cpu);
                        return Err(format!(
                            "{name}: commit {commit_index}: RhetSim pc {:#x} != spike {:#x} (priv={} mcause={:#x} mepc={:#x} mtval={:#x})",
                            cpu.pc(), commit.pc, cpu.priv_mode(), state.mcause, state.mepc, state.mtval
                        ));
                    }
                    if cpu.priv_mode() != commit.priv_mode {
                        return Err(format!(
                            "{name}: commit {commit_index} at pc {:#x}: priv {} != spike {}",
                            commit.pc,
                            cpu.priv_mode(),
                            commit.priv_mode
                        ));
                    }
                    check_insn(&cpu, commit, commit_index, name)?;
                    let prepared = prepare_memory(&cpu, commit, commit_index, name)?;
                    cpu.exec(1)
                        .map_err(|e| format!("{name}: commit {commit_index}: {e:?}"))?;
                    check_writes(&cpu, commit, commit_index, name)?;
                    verify_memory(&cpu, commit, &prepared, commit_index, name)?;
                    commit_index += 1;
                    continue;
                }
            }
        }
    }

    if cpu.pc() != write_tohost {
        return Err(format!(
            "{name}: replay ended at {:#x}, expected write_tohost {write_tohost:#x}",
            cpu.pc()
        ));
    }
    Ok(cpu)
}

struct Outcome {
    tohost: u64,
    gprs: [u64; 32],
    fregs: [u64; 32],
    fcsr: u32,
    csrs: Vec<(u16, u64)>,
    memory: Vec<(u64, Vec<u8>)>,
}

fn is_counter_csr(addr: u16) -> bool {
    matches!(addr, 0xB00..=0xB1F | 0xC00..=0xC1F)
}

fn read_memory_bytes(cpu: &RiscvCpu, addr: u64, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut offset = 0usize;
    while offset < len {
        let chunk = (len - offset).min(8);
        let value = cpu.read_phys(addr + offset as u64, chunk);
        let bytes = value.to_le_bytes();
        out.extend_from_slice(&bytes[..chunk]);
        offset += chunk;
    }
    out
}

fn capture_outcome(cpu: &RiscvCpu, image: &Image) -> Outcome {
    let mut gprs = [0u64; 32];
    let mut fregs = [0u64; 32];
    for (i, reg) in gprs.iter_mut().enumerate() {
        *reg = cpu.reg(i);
    }
    for (i, reg) in fregs.iter_mut().enumerate() {
        *reg = cpu.freg(i);
    }
    let mut csrs = Vec::new();
    for addr in 0..0x1000u16 {
        if is_counter_csr(addr) {
            continue;
        }
        if let Some(value) = cpu.csr().read(addr, 0) {
            csrs.push((addr, value));
        }
    }
    let mut regions: Vec<(u64, usize)> = image
        .segments
        .iter()
        .map(|(offset, bytes)| (MEM_BASE + offset, bytes.len()))
        .collect();
    if let Some((begin, end)) = image.signature {
        regions.push((begin, (end - begin) as usize));
    }
    regions.push((image.tohost, 16));
    regions.sort_unstable();
    regions.dedup();
    let memory = regions
        .into_iter()
        .map(|(addr, len)| (addr, read_memory_bytes(cpu, addr, len)))
        .collect();
    Outcome {
        tohost: cpu.read_phys(image.tohost, 8),
        gprs,
        fregs,
        fcsr: cpu.csr().fcsr,
        csrs,
        memory,
    }
}

fn check_outcome_parity(name: &str, jit: &Outcome, interp: &Outcome) -> Option<String> {
    if jit.tohost != interp.tohost {
        return Some(format!(
            "{name}: JIT tohost {:#x} != interpreter {:#x}",
            jit.tohost, interp.tohost
        ));
    }
    if jit.tohost != 1 {
        return Some(format!(
            "{name}: test did not pass (JIT tohost={:#x}, interpreter tohost={:#x})",
            jit.tohost, interp.tohost
        ));
    }
    for i in 0..32 {
        // x30 (t5) is the write_tohost loop's scratch register; the JIT may
        // stop one iteration later than the single-stepped interpreter.
        if i == 30 {
            continue;
        }
        if jit.gprs[i] != interp.gprs[i] {
            return Some(format!(
                "{name}: JIT x{i} {:#x} != interpreter {:#x}",
                jit.gprs[i], interp.gprs[i]
            ));
        }
    }
    for i in 0..32 {
        if !fp_bits_equal(jit.fregs[i], interp.fregs[i]) {
            return Some(format!(
                "{name}: JIT f{i} {:#x} != interpreter {:#x}",
                jit.fregs[i], interp.fregs[i]
            ));
        }
    }
    if jit.fcsr != interp.fcsr {
        return Some(format!(
            "{name}: JIT fcsr {:#x} != interpreter {:#x}",
            jit.fcsr, interp.fcsr
        ));
    }
    if jit.csrs.len() != interp.csrs.len() {
        return Some(format!(
            "{name}: JIT CSR set size {} != interpreter {}",
            jit.csrs.len(),
            interp.csrs.len()
        ));
    }
    for ((a_addr, a_val), (b_addr, b_val)) in jit.csrs.iter().zip(&interp.csrs) {
        if a_addr != b_addr || a_val != b_val {
            return Some(format!(
                "{name}: JIT CSR {a_addr:#x}={a_val:#x} != interpreter CSR {b_addr:#x}={b_val:#x}"
            ));
        }
    }
    if jit.memory.len() != interp.memory.len() {
        return Some(format!("{name}: JIT memory region count != interpreter"));
    }
    for ((addr, a), (b_addr, b)) in jit.memory.iter().zip(&interp.memory) {
        if addr != b_addr || a != b {
            return Some(format!(
                "{name}: JIT memory differs from interpreter at region {addr:#x} (interp {b_addr:#x})"
            ));
        }
    }
    None
}

fn run_to_tohost(image: &Image, trace: &[Event], name: &str) -> Result<Outcome, String> {
    let write_tohost = image
        .write_tohost
        .ok_or_else(|| format!("{name}: ELF has no write_tohost symbol"))?;
    let mut interp_cpu = run_interpreter(image, trace, name, write_tohost)?;
    for _ in 0..16 {
        if interp_cpu.read_phys(image.tohost, 8) != 0 || interp_cpu.is_halted() {
            break;
        }
        interp_cpu
            .exec(1)
            .map_err(|e| format!("{name}: interpreter completion: {e:?}"))?;
    }
    let interp = capture_outcome(&interp_cpu, image);

    let mut jit_cpu =
        cpu_with_ram_type("spike-difftest-jit", MEM_SIZE, MEM_BASE, RiscvCpuType::Virt);
    jit_cpu.set_jit_enabled(true);
    jit_cpu.set_jit_hot_threshold(1);
    for (offset, bytes) in &image.segments {
        jit_cpu.load_binary(bytes, *offset).expect("load binary");
    }
    jit_cpu.set_pc(image.entry);
    jit_cpu.set_reg(10, 0);
    jit_cpu.set_reg(11, 0);
    let mut steps = 0u64;
    while steps < MAX_JIT_STEPS {
        jit_cpu
            .exec(JIT_SLICE)
            .map_err(|e| format!("{name}: JIT exec: {e:?}"))?;
        steps += JIT_SLICE;
        if jit_cpu.read_phys(image.tohost, 8) != 0 || jit_cpu.is_halted() {
            break;
        }
    }
    let stats = jit_cpu
        .jit_stats()
        .ok_or_else(|| format!("{name}: JIT stats unavailable"))?;
    if stats.0 == 0 {
        return Err(format!("{name}: JIT compiled no blocks (stats={stats:?})"));
    }
    let jit = capture_outcome(&jit_cpu, image);
    if let Some(message) = check_outcome_parity(name, &jit, &interp) {
        return Err(message);
    }
    Ok(jit)
}

fn check_test(spike: &Path, isa: &str, path: &Path) -> Result<usize, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let image = parse_image(path);
    let write_tohost = image
        .write_tohost
        .ok_or_else(|| format!("{name}: ELF has no write_tohost symbol"))?;

    let events =
        spike_trace(spike, isa, path, SPIKE_TIMEOUT_SECS).map_err(|e| format!("{name}: {e}"))?;
    if events.len() > MAX_COMMITS {
        return Err(format!(
            "{name}: spike log has {} events (limit {MAX_COMMITS})",
            events.len()
        ));
    }

    // Spike boots from its ROM at 0x1000 and jumps to the ELF entry; skip the
    // ROM prefix and stop before the `write_tohost` loop.
    let start = events
        .iter()
        .position(|event| matches!(event, Event::Commit(c) if c.pc == image.entry))
        .ok_or_else(|| format!("{name}: spike never reached entry {:#x}", image.entry))?;
    let stop = events[start..]
        .iter()
        .position(|event| matches!(event, Event::Commit(c) if c.pc == write_tohost))
        .map(|i| start + i)
        .ok_or_else(|| format!("{name}: spike never reached write_tohost {write_tohost:#x}"))?;

    let trace = &events[start..stop];
    let commits = trace
        .iter()
        .filter(|event| matches!(event, Event::Commit(_)))
        .count();
    if commits == 0 {
        return Err(format!("{name}: empty trace"));
    }
    run_to_tohost(&image, trace, &name)?;
    Ok(commits)
}

#[test]
fn riscv_tests_match_spike() {
    let spike = match std::env::var_os("RHETSIM_SPIKE") {
        Some(path) => PathBuf::from(path),
        None => {
            support::skip("spike_difftest", "RHETSIM_SPIKE is not set");
            return;
        }
    };
    if !spike.is_file() {
        support::skip(
            "spike_difftest",
            &format!("RHETSIM_SPIKE={} is not a file", spike.display()),
        );
        return;
    }
    let dir = match std::env::var_os("RHETSIM_ISA_TESTS") {
        Some(dir) => PathBuf::from(dir),
        None => {
            support::skip("spike_difftest", "RHETSIM_ISA_TESTS is not set");
            return;
        }
    };
    if !dir.is_dir() {
        support::skip(
            "spike_difftest",
            &format!("RHETSIM_ISA_TESTS={} is not a directory", dir.display()),
        );
        return;
    }
    // Default to the exact ISA string of the CPU profile under test. No extra
    // Spike flags are added to paper over implementation differences.
    let isa = std::env::var("RHETSIM_SPIKE_ISA")
        .unwrap_or_else(|_| RiscvCpuType::Virt.profile().dts_isa.to_string());

    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("read ISA test directory")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            is_riscv_ptest(&path).then_some(path)
        })
        .collect();
    entries.sort();
    assert!(
        !entries.is_empty(),
        "no rv64*-p-* tests under {}",
        dir.display()
    );

    let mut failures = Vec::new();
    let mut excluded = Vec::new();
    let mut ran = 0usize;
    let mut commits = 0usize;
    for path in &entries {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if let Some(exclusion) = PROFILE_EXCLUSIONS.iter().find(|e| e.test == name) {
            excluded.push(format!(
                "{name} (needs {}: {})",
                exclusion.extension, exclusion.reason
            ));
            continue;
        }
        match check_test(&spike, &isa, path) {
            Ok(count) => {
                ran += 1;
                commits += count;
            }
            Err(message) => failures.push(message),
        }
    }

    eprintln!(
        "spike difftest: {ran}/{} tests, {commits} retired instructions, {} profile exclusions and JIT parity checked (isa: {isa}){}",
        entries.len(),
        excluded.len(),
        if excluded.is_empty() {
            String::new()
        } else {
            format!("; excluded: {}", excluded.join(", "))
        }
    );
    if !failures.is_empty() {
        panic!(
            "{} of {} riscv-tests diverged from Spike:\n{}",
            failures.len(),
            entries.len(),
            failures.join("\n")
        );
    }
    for exclusion in PROFILE_EXCLUSIONS {
        if !entries
            .iter()
            .any(|path| path.file_name().is_some_and(|n| n == exclusion.test))
        {
            panic!(
                "profile exclusion {} is stale: test not found in {}",
                exclusion.test,
                dir.display()
            );
        }
    }
}
