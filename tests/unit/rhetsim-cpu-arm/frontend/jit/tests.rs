use rhetsim_cpu_arm::frontend::jit::*;

struct TestMem {
    memory: Vec<u8>,
}

fn test_load(cpu: *mut u8, addr: u64, size: usize, _fault: *mut u64) -> u64 {
    let cpu = unsafe { &*(cpu as *const TestMem) };
    let start = addr as usize;
    let end = start + size;
    if end > cpu.memory.len() {
        return 0;
    }
    let mut value = 0u64;
    for (index, byte) in cpu.memory[start..end].iter().enumerate() {
        value |= (*byte as u64) << (index * 8);
    }
    value
}

fn test_store(cpu: *mut u8, addr: u64, size: usize, value: u64, _fault: *mut u64) -> u64 {
    let cpu = unsafe { &mut *(cpu as *mut TestMem) };
    let start = addr as usize;
    let end = start + size;
    if end > cpu.memory.len() {
        return 0;
    }
    for index in 0..size {
        cpu.memory[start + index] = (value >> (index * 8)) as u8;
    }
    0
}

fn run(insns: &[u32]) -> ArmJitState {
    let mut memory = TestMem {
        memory: vec![0u8; 65536],
    };
    for (index, insn) in insns.iter().enumerate() {
        let offset = index * 4;
        memory.memory[offset..offset + 4].copy_from_slice(&insn.to_le_bytes());
    }
    let mut state = ArmJitState {
        regs: [0; 31],
        sp: memory.memory.len() as u64,
        pc: 0,
        nzcv: 0,
        daif: 0,
        vbar_el1: 0,
        elr_el1: 0,
        spsr_el1: 0,
        eret_applied: 0,
        exit_reason: 0,
        exit_pc: 0,
        insn_count: 0,
    };
    let mut context = HelperContext::new(
        &mut memory as *mut TestMem as *mut u8,
        test_load,
        test_store,
    );
    let mut engine = ArmJitEngine::new();
    engine.set_hot_threshold(1);
    let fetch = |pc: u64| -> Result<u64, (u64, u64)> {
        let start = pc as usize;
        if start + 4 > memory.memory.len() {
            return Err((0, pc));
        }
        Ok(u32::from_le_bytes(memory.memory[start..start + 4].try_into().unwrap()) as u64)
    };
    for _ in 0..1000 {
        engine.execute(&mut state, &mut context, &fetch);
        if matches!(
            state.exit_reason,
            EXIT_SVC | EXIT_WFI | EXIT_FAULT | EXIT_UNDEFINED
        ) {
            break;
        }
    }
    state
}

#[test]
fn movz_add() {
    let state = run(&[
        0xD2800140, // MOVZ X0, #10
        0xD2800281, // MOVZ X1, #20
        0x8B010002, // ADD X2, X0, X1
        0xD4000001, // SVC #0
    ]);
    assert_eq!(state.regs[2], 30);
}

#[test]
fn sub_imm() {
    let state = run(&[
        0xD2800C80, // MOVZ X0, #100
        0xD100A801, // SUB X1, X0, #42
        0xD4000001,
    ]);
    assert_eq!(state.regs[1], 58);
}

#[test]
fn str_ldr() {
    let state = run(&[
        0xD2800540, // MOVZ X0, #42
        0xD2802001, // MOVZ X1, #0x100
        0xF9000020, // STR X0, [X1]
        0xF9400022, // LDR X2, [X1]
        0xD4000001,
    ]);
    assert_eq!(state.regs[2], 42);
}

#[test]
fn b_cond() {
    let state = run(&[
        0xD2800140, // MOVZ X0, #10
        0xD2800141, // MOVZ X1, #10
        0xEB01001F, // SUBS XZR, X0, X1
        0x54000040, // B.EQ +8
        0xD2800C62, // MOVZ X2, #99
        0xD2800023, // MOVZ X3, #1
        0xD4000001,
    ]);
    assert_eq!(state.regs[2], 0);
    assert_eq!(state.regs[3], 1);
}

#[test]
fn bl_ret() {
    let state = run(&[
        0x94000003, // BL +12
        0xD2800C60, // MOVZ X0, #99
        0xD4000001, // SVC #0
        0xD2800541, // MOVZ X1, #42
        0xD65F03C0, // RET
    ]);
    assert_eq!(state.regs[1], 42);
    assert_eq!(state.regs[0], 99);
}

#[test]
fn cbz() {
    let state = run(&[
        0xD2800000, // MOVZ X0, #0
        0xB4000040, // CBZ X0, +8
        0xD2800C61, // MOVZ X1, #99
        0xD2800022, // MOVZ X2, #1
        0xD4000001,
    ]);
    assert_eq!(state.regs[1], 0);
    assert_eq!(state.regs[2], 1);
}

#[test]
fn b_ne_not_taken() {
    let state = run(&[
        0xD2800080, // MOVZ X0, #4
        0xF1001001, // SUBS X1, X0, #4 (Z=1)
        0x54000041, // B.NE +8 (not taken)
        0xD2800C62, // MOVZ X2, #99
        0xD2800023, // MOVZ X3, #1
        0xD4000001,
    ]);
    assert_eq!(state.regs[2], 99);
    assert_eq!(state.regs[3], 1);
}

#[test]
fn sdiv_udiv() {
    let state = run(&[
        0xD2800540, // MOVZ X0, #42
        0xD28000E1, // MOVZ X1, #7
        0x9AC10C02, // SDIV X2, X0, X1
        0x9AC10803, // UDIV X3, X0, X1
        0xD4000001,
    ]);
    assert_eq!(state.regs[2], 6);
    assert_eq!(state.regs[3], 6);
}

#[test]
fn msr_mrs_nzcv() {
    let state = run(&[
        0xD2A80000, // MOVZ X0, #0x4000, LSL #16 (Z flag)
        0xD51B4200, // MSR NZCV, X0
        0xD53B4201, // MRS X1, NZCV
        0xD4000001,
    ]);
    assert_eq!(state.regs[1], 0x4000_0000);
}

#[test]
fn wfi_exits_with_wfi_reason() {
    let state = run(&[
        0xD2800020, // MOVZ X0, #1
        0xD503207F, // WFI
        0xD2800041, // MOVZ X1, #2
        0xD4000001,
    ]);
    assert_eq!(state.regs[0], 1);
    assert_eq!(
        state.regs[1], 0,
        "WFI must stop before the next instruction"
    );
    assert_eq!(state.exit_reason, EXIT_WFI);
    assert_eq!(state.pc, 8);
}

#[test]
fn eret_to_elr() {
    let state = run(&[
        0xD2800200, // MOVZ X0, #0x10
        0xD5184020, // MSR ELR_EL1, X0
        0xD69F03E0, // ERET
        0xD503201F, // NOP
        0xD4000001, // SVC at 0x10
    ]);
    assert_eq!(state.exit_reason, EXIT_SVC);
}
