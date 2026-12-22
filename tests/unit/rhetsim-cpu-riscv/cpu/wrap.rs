//! Top-of-address-space PC advance regressions.

use rhetsim_cpu_riscv::isa::arch::ArchState;
use rhetsim_cpu_riscv::isa::decode::Instruction;
use rhetsim_cpu_riscv::isa::memory::MemoryOps;
use rhetsim_cpu_riscv::isa::mmu::{AccessType, PageFault};
use rhetsim_cpu_riscv::profile::RiscvCpuType;
use rhetsim_kit::backend::ExecutionBackend;

struct NoMemory;

impl MemoryOps for NoMemory {
    fn translate(
        &mut self,
        _state: &mut ArchState,
        va: u64,
        _access: AccessType,
        _size: u64,
    ) -> Result<u64, PageFault> {
        Err(PageFault { cause: 1, tval: va })
    }

    fn phys_read(&mut self, _state: &ArchState, _addr: u64, _size: usize) -> u64 {
        0
    }

    fn phys_write(&mut self, _state: &ArchState, _addr: u64, _size: usize, _value: u64) {}

    fn load(&mut self, _state: &mut ArchState, va: u64, _size: usize) -> Result<u64, PageFault> {
        Err(PageFault { cause: 5, tval: va })
    }

    fn store(
        &mut self,
        _state: &mut ArchState,
        va: u64,
        _size: usize,
        _value: u64,
    ) -> Result<(), PageFault> {
        Err(PageFault { cause: 7, tval: va })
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
    }
}

#[test]
fn sequential_pc_advance_wraps_at_top_of_address_space() {
    let mut arch = ArchState::new(RiscvCpuType::default(), u64::MAX - 3);
    arch.insn_size = 4;
    arch.execute(&mut NoMemory, Instruction::Lui { rd: 1, imm: 1 });
    assert_eq!(arch.pc, 0, "sequential PC advance must wrap modulo 2^64");
    assert_ne!(arch.regs[1], 0, "instruction must still execute");
}

#[test]
fn link_address_wraps_at_top_of_address_space() {
    let mut arch = ArchState::new(RiscvCpuType::default(), u64::MAX - 3);
    arch.insn_size = 4;
    arch.execute(&mut NoMemory, Instruction::Jal { rd: 1, offset: 8 });
    assert_eq!(
        arch.regs[1], 0,
        "link address pc + insn_size must wrap modulo 2^64"
    );
    assert_eq!(arch.pc, 4);
}

#[test]
fn sequential_pc_wrap_through_runner_exec() {
    // Keep the integration path covered too: a RAM ending at u64::MAX cannot
    // map the final byte, but the interpreter/JIT fetch at max-4 advances to
    // max without an arithmetic overflow.
    let base = u64::MAX - 0xFFF;
    let mut cpu =
        super::support::cpu::cpu_with_ram_type("wrap", 0xFFF, base, RiscvCpuType::default());
    let insn = super::helpers::addi(1, 0, 7);
    cpu.load_binary(&insn.to_le_bytes(), 0xFFB).expect("load");
    cpu.pc = u64::MAX - 4;
    cpu.exec(1).expect("exec");
    assert_eq!(cpu.reg(1), 7);
    assert_eq!(cpu.pc, u64::MAX);
}
