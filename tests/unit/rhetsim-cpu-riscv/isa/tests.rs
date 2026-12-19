//! Pure ISA execution tests using ArchState + a mock MemoryOps backend.

use rhetsim_cpu_riscv::decode::decode;
use rhetsim_cpu_riscv::isa::mmu::{AccessType, PageFault};
use rhetsim_cpu_riscv::isa::{ArchState, MemoryOps};
use rhetsim_cpu_riscv::RiscvCpuType;

struct MockMemory {
    bytes: Vec<u8>,
}

impl MockMemory {
    fn new(size: usize) -> Self {
        Self {
            bytes: vec![0; size],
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
