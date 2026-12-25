//! Pure ISA execution tests using ArchState + a mock MemoryOps backend.

use rhetsim_cpu_riscv::decode::{decode, Instruction};
use rhetsim_cpu_riscv::isa::mmu::{AccessType, PageFault};
use rhetsim_cpu_riscv::isa::{ArchState, MemoryOps};
use rhetsim_cpu_riscv::RiscvCpuType;

struct MockMemory {
    bytes: Vec<u8>,
    events: Vec<&'static str>,
}

impl MockMemory {
    fn new(size: usize) -> Self {
        Self {
            bytes: vec![0; size],
            events: Vec::new(),
        }
    }
}

impl MemoryOps for MockMemory {
    fn translate(
        &mut self,
        _state: &mut ArchState,
        va: u64,
        _access: AccessType,
        _size: u64,
    ) -> Result<u64, PageFault> {
        Ok(va)
    }

    fn phys_read(&mut self, _state: &ArchState, addr: u64, size: usize) -> u64 {
        let start = addr as usize;
        let mut value = 0u64;
        for (index, byte) in self.bytes[start..start + size].iter().enumerate() {
            value |= u64::from(*byte) << (index * 8);
        }
        value
    }

    fn phys_write(&mut self, _state: &ArchState, addr: u64, size: usize, value: u64) {
        let start = addr as usize;
        for index in 0..size {
            self.bytes[start + index] = (value >> (index * 8)) as u8;
        }
    }

    fn load(&mut self, state: &mut ArchState, va: u64, size: usize) -> Result<u64, PageFault> {
        Ok(self.phys_read(state, va, size))
    }

    fn store(
        &mut self,
        state: &mut ArchState,
        va: u64,
        size: usize,
        value: u64,
    ) -> Result<(), PageFault> {
        self.phys_write(state, va, size, value);
        Ok(())
    }

    fn amo(
        &mut self,
        _state: &mut ArchState,
        _funct5: u8,
        _funct3: u8,
        _rd: u8,
        _src: u64,
        _pa: u64,
    ) {
        self.events.push("amo");
    }

    fn fence(&mut self) {
        self.events.push("fence");
    }
}

fn fp_op(funct7: u32, rs2: u32, rs1: u32, funct3: u32, rd: u32) -> u32 {
    (funct7 << 25) | (rs2 << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | 0x53
}

#[test]
fn fp_conversion_decode_validates_rs2_and_reserved_fields() {
    // FCVT.S.D requires rs2=1; rs2=0 or 2 are reserved.
    assert!(matches!(
        decode(fp_op(0x20, 1, 2, 0, 1)),
        Instruction::FpOp {
            funct7: 0x20,
            rs2: 1,
            ..
        }
    ));
    assert!(matches!(
        decode(fp_op(0x20, 0, 2, 0, 1)),
        Instruction::Unknown(_)
    ));
    assert!(matches!(
        decode(fp_op(0x20, 2, 2, 0, 1)),
        Instruction::Unknown(_)
    ));
    // FCVT.D.S requires rs2=0.
    assert!(matches!(
        decode(fp_op(0x21, 0, 2, 0, 1)),
        Instruction::FpOp {
            funct7: 0x21,
            rs2: 0,
            ..
        }
    ));
    assert!(matches!(
        decode(fp_op(0x21, 1, 2, 0, 1)),
        Instruction::Unknown(_)
    ));
    // Integer conversion selectors W/WU/L/LU are rs2=0..=3.
    for funct7 in [0x60u32, 0x61, 0x68, 0x69] {
        for rs2 in 0..=3 {
            assert!(
                matches!(
                    decode(fp_op(funct7, rs2, 2, 0, 1)),
                    Instruction::FpOp { .. }
                ),
                "funct7={funct7:#x} rs2={rs2}"
            );
        }
        for rs2 in [4, 7, 31] {
            assert!(
                matches!(decode(fp_op(funct7, rs2, 2, 0, 1)), Instruction::Unknown(_)),
                "funct7={funct7:#x} rs2={rs2}"
            );
        }
        for rm in [5, 6] {
            assert!(
                matches!(decode(fp_op(funct7, 0, 2, rm, 1)), Instruction::Unknown(_)),
                "funct7={funct7:#x} rm={rm}"
            );
        }
    }
}

#[test]
fn arch_state_executes_against_narrow_memory_ops() {
    let mut state = ArchState::new(RiscvCpuType::default(), 0x1000);
    state.regs[1] = 0x100;
    state.regs[2] = 0x1234_5678;
    let mut memory = MockMemory::new(0x1000);

    // sw x2, 0(x1)
    state.execute(&mut memory, decode(0x0020_a023));
    assert_eq!(state.pc, 0x1004);
    assert_eq!(&memory.bytes[0x100..0x104], &0x1234_5678u32.to_le_bytes());

    // lw x3, 0(x1)
    state.execute(&mut memory, decode(0x0000_a183));
    assert_eq!(state.pc, 0x1008);
    assert_eq!(state.regs[3], 0x1234_5678);
}

#[test]
fn amo_acquire_release_bits_emit_ordered_fences() {
    fn amo_raw(f5: u32, aq: bool, rl: bool, rd: u32, rs1: u32, rs2: u32) -> u32 {
        (f5 << 27)
            | (u32::from(aq) << 26)
            | (u32::from(rl) << 25)
            | (rs2 << 20)
            | (rs1 << 15)
            | (2 << 12)
            | (rd << 7)
            | 0x2F
    }
    for (aq, rl, expected) in [
        (false, false, vec!["amo"]),
        (false, true, vec!["fence", "amo"]),
        (true, false, vec!["amo", "fence"]),
        (true, true, vec!["fence", "amo", "fence"]),
    ] {
        let raw = amo_raw(0x00, aq, rl, 3, 1, 2);
        let insn = decode(raw);
        assert!(matches!(
            insn,
            Instruction::Amo {
                aq: decoded_aq,
                rl: decoded_rl,
                ..
            } if decoded_aq == aq && decoded_rl == rl
        ));
        let mut arch = ArchState::new(RiscvCpuType::default(), 0);
        arch.regs[1] = 0x100;
        arch.regs[2] = 1;
        let mut mem = MockMemory::new(0x200);
        arch.execute(&mut mem, insn);
        assert_eq!(mem.events, expected, "aq={aq} rl={rl}");
    }
}
