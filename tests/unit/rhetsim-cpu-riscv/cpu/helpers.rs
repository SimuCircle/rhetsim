//! Shared CPU construction and instruction-encoding helpers for CPU unit tests.

use super::*;

pub(crate) fn cpu_with(insns: &[u32]) -> RiscvCpu {
    cpu_with_type(insns, RiscvCpuType::default())
}

pub(crate) fn cpu_with_type(insns: &[u32], cpu_type: RiscvCpuType) -> RiscvCpu {
    let mut cpu = cpu_with_ram_type("test", 4096, 0x8000_0000, cpu_type);
    for (i, insn) in insns.iter().enumerate() {
        cpu.load_binary(&insn.to_le_bytes(), (i * 4) as u64)
            .expect("load binary");
    }
    cpu
}

/// Vector tests run on the C908-with-V profile; the execution gate
/// rejects vector instructions on profiles without V.
pub(crate) fn vector_cpu(insns: &[u32]) -> RiscvCpu {
    cpu_with_type(insns, RiscvCpuType::THeadC908V)
}

pub(crate) fn vector_alu_word(funct6: u32, funct3: u32, vm: u32, vs2: u32, vs1: u32) -> u32 {
    vector_alu_word_rd(funct6, funct3, vm, 11, vs2, vs1)
}

pub(crate) fn vector_alu_word_rd(
    funct6: u32,
    funct3: u32,
    vm: u32,
    vd: u32,
    vs2: u32,
    vs1: u32,
) -> u32 {
    (funct6 << 26) | (vm << 25) | (vs2 << 20) | (vs1 << 15) | (funct3 << 12) | (vd << 7) | 0x57
}

#[derive(Clone, Copy)]
pub(crate) struct VectorMemEncoding {
    opcode: u32,
    funct3: u32,
    mop: u32,
    vm: u32,
    field: u32,
    nf: u32,
}

impl VectorMemEncoding {
    pub(crate) fn new(opcode: u32, funct3: u32, mop: u32, vm: u32, field: u32, nf: u32) -> Self {
        Self {
            opcode,
            funct3,
            mop,
            vm,
            field,
            nf,
        }
    }
}

pub(crate) fn vector_mem_word(
    opcode: u32,
    funct3: u32,
    mop: u32,
    vm: u32,
    field: u32,
    nf: u32,
    rs1: u32,
) -> u32 {
    vector_mem_word_vd(
        VectorMemEncoding::new(opcode, funct3, mop, vm, field, nf),
        rs1,
        8,
    )
}

pub(crate) fn vector_mem_word_vd(encoding: VectorMemEncoding, rs1: u32, vd: u32) -> u32 {
    let VectorMemEncoding {
        opcode,
        funct3,
        mop,
        vm,
        field,
        nf,
    } = encoding;
    (nf << 29)
        | (mop << 26)
        | (vm << 25)
        | (field << 20)
        | (rs1 << 15)
        | (funct3 << 12)
        | (vd << 7)
        | opcode
}

/// Run `insns` on a V-capable CPU and require the last one to trap with
/// the instruction word in `mtval`.
pub(crate) fn expect_vector_trap(insns: &[u32]) {
    let mut cpu = vector_cpu(insns);
    enable_vector(&mut cpu);
    cpu.exec(insns.len() as u64).unwrap();
    let raw = *insns.last().expect("at least one instruction");
    assert_eq!(cpu.csr().mcause, 2, "{raw:08x}");
    assert_eq!(cpu.csr().mtval, u64::from(raw), "{raw:08x}");
}

pub(crate) fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xFFF) << 20) | (rs1 << 15) | (rd << 7) | 0x13
}

pub(crate) fn sd(rs2: u32, rs1: u32, imm: i32) -> u32 {
    let imm = imm as u32 & 0xFFF;
    ((imm >> 5) << 25) | (rs2 << 20) | (rs1 << 15) | (3 << 12) | ((imm & 0x1F) << 7) | 0x23
}

pub(crate) fn enable_vector(cpu: &mut RiscvCpu) {
    cpu.csr_mut().mstatus |= csr::MSTATUS_VS_INITIAL;
}

pub(crate) fn enable_fp_vector(cpu: &mut RiscvCpu) {
    cpu.csr_mut().mstatus |= csr::MSTATUS_VS_INITIAL | csr::MSTATUS_FS_INITIAL;
}

/// Fresh e32/m1 CPU with one vector FP instruction and FS enabled.
pub(crate) fn fp32_cpu(raw: u32) -> RiscvCpu {
    let mut cpu = vector_cpu(&[raw]);
    enable_fp_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x10; // e32, m1 -> VLMAX 4
    cpu.csr_mut().vl = 4;
    cpu
}

pub(crate) fn write_f32_vec(cpu: &mut RiscvCpu, reg: u8, values: &[f32]) {
    for (i, value) in values.iter().enumerate() {
        cpu.vreg_write_elem(reg, i as u64, 4, u64::from(value.to_bits()));
    }
}
