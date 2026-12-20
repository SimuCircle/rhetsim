//! Base vector control, ALU, memory and widening tests.

use super::*;
use crate::helpers::*;

#[test]
fn test_vector_vsetvli_vmv_vse8() {
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x10008093, // addi x1, x1, 0x100
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x5e03b0d7, // vmv.v.i v1, 7
        0x020080a7, // vse8.v v1, (x1)
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(5), 16); // vl = VLMAX for e8/m1 at VLEN=128
    for i in 0..16 {
        assert_eq!(cpu.phys_read(0x8000_0100 + i, 1), 7);
    }
}

#[test]
fn test_vector_load_add_store() {
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x00000117, // auipc x2, 0 (pc = base + 8)
        0x2f810113, // addi x2, x2, 0x2f8 -> base + 0x300
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x02008087, // vle8.v v1, (x1)
        0x00a00193, // addi x3, x0, 10
        0x0211c157, // vadd.vx v2, v1, x3
        0x02010127, // vse8.v v2, (x2)
        0x00000073, // ecall
    ]);
    cpu.load_binary(
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        0x200,
    )
    .expect("load binary");
    enable_vector(&mut cpu);
    cpu.exec(20).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0300 + i, 1), i + 11);
    }
}

#[test]
fn test_vector_mask_logic_and_reductions() {
    let mut cpu = vector_cpu(&[
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x5e03b0d7, // vmv.v.i v1, 7
        0x66103157, // vmsne.vi v2, v1, 0  -> all ones
        0x6613b1d7, // vmsne.vi v3, v1, 7  -> all zeros
        0x6a21a257, // vmor.mm v4, v2, v3  -> all ones
        0x4248a557, // vfirst.m a0, v4      -> 0
        0x424825d7, // vcpop.m a1, v4       -> 16
        0x4238a657, // vfirst.m a2, v3      -> -1
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(20).unwrap();
    assert_eq!(cpu.reg(5), 16);
    assert_eq!(cpu.reg(10), 0);
    assert_eq!(cpu.reg(11), 16);
    assert_eq!(cpu.reg(12), u64::MAX);
}

#[test]
fn test_vector_vmul_and_vredsum() {
    // OPMVV integer multiply and reduction (used by the nncase K230 CPU
    // kernels): vmul.vv multiplies element-wise; vredsum.vs writes
    // vd[0] = vs1[0] + sum(vs2[0..vl]).
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x00000117, // auipc x2, 0
        0x2f810113, // addi x2, x2, 0x2f8 -> x2 = base + 0x300
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x5e0130d7, // vmv.v.i v1, 2
        0x5e01b157, // vmv.v.i v2, 3
        0x5e02b1d7, // vmv.v.i v3, 5
        0x961122d7, // vmul.vv v5, v1, v2
        0x0211a357, // vredsum.vs v6, v1, v3
        0x020082a7, // vse8.v v5, (x1)
        0x10008093, // addi x1, x1, 0x100 -> 0x300
        0x02008327, // vse8.v v6, (x1)
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(20).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0200 + i, 1), 6);
    }
    // vs1[0] = 5, plus 16 elements of 2.
    assert_eq!(cpu.phys_read(0x8000_0300, 1), 37);
}

#[test]
fn test_vector_vid() {
    // vid.v v1 with e8/m1 stores the element index 0..15.
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x5208a0d7, // vid.v v1
        0x020080a7, // vse8.v v1, (x1)
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(10).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0200 + i, 1), i);
    }
}

#[test]
fn test_vector_vmv1r() {
    // vid.v v1; vmv1r.v v2, v1; store v2 -> 0..15.
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x5208a0d7, // vid.v v1
        0x9e103157, // vmv1r.v v2, v1
        0x02008127, // vse8.v v2, (x1)
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(10).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0200 + i, 1), i);
    }
}

#[test]
fn test_vector_fractional_lmul_vncvt() {
    // The libstdc++ locale widen table: e64 vid, then an mf2 vncvt to
    // e32.  vl for e32/mf2 is 2, so two 64-bit elements narrow to two
    // 32-bit elements.
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x05807757, // vsetvli a4, zero, e64, m1, ta
        0x5208acd7, // vid.v v25
        0x9f903c57, // vmv1r.v v24, v25
        0x05707057, // vsetvli zero, zero, e32, mf2, ta
        0xb3804c57, // vncvt.x.x.w v24, v24
        0x0200ec27, // vse32.v v24, (x1)
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(10).unwrap();
    for i in 0..2u64 {
        let value = cpu.phys_read(0x8000_0200 + i * 4, 4);
        assert_eq!(value, i);
    }
}

#[test]
fn test_vector_segment_load_store() {
    // Load two interleaved byte fields with vlseg2e8.v, scatter the fields
    // with vse8.v, and store them back interleaved with vsseg2e8.v.
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x30008093, // addi x1, x1, 0x300
        0x00000117, // auipc x2, 0
        0x37810113, // addi x2, x2, 0x378 -> x2 = 0x380
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x22008107, // vlseg2e8.v v2, (x1)
        0x22010127, // vsseg2e8.v v2, (x2)
        0x10008093, // addi x1, x1, 0x100 -> 0x400
        0x02008127, // vse8.v v2, (x1)
        0x08008093, // addi x1, x1, 0x80 -> 0x480
        0x020081a7, // vse8.v v3, (x1)
        0x00000073, // ecall
    ]);
    let data: Vec<u8> = (1..=32).collect();
    cpu.load_binary(&data, 0x300).expect("load binary");
    enable_vector(&mut cpu);
    cpu.exec(20).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0300 + i, 1), i + 1);
        assert_eq!(cpu.phys_read(0x8000_0380 + i, 1), i + 1);
        assert_eq!(cpu.phys_read(0x8000_0400 + i, 1), 2 * i + 1);
        assert_eq!(cpu.phys_read(0x8000_0480 + i, 1), 2 * i + 2);
    }
}

#[test]
fn test_vector_vsetvl_forms() {
    let mut cpu = vector_cpu(&[
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x00800593, // addi a1, zero, 8
        0x05000613, // addi a2, zero, 0x50 (e32, m1, ta, mu)
        0x80c5f557, // vsetvl a0, a1, a2
        0xc5027357, // vsetivli t1, 4, e32, m1, ta, mu
        0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.exec(10).unwrap();
    assert_eq!(cpu.reg(5), 16);
    assert_eq!(cpu.reg(10), 4); // vsetvl: min(AVL=8, VLMAX=4)
    assert_eq!(cpu.reg(6), 4); // vsetivli uimm=4
    assert_eq!(cpu.csr().vtype, 0x50);
    assert_eq!(cpu.csr().vl, 4);
}

#[test]
fn test_vector_illegal_while_vs_off() {
    let mut cpu = vector_cpu(&[
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
    ]);
    cpu.csr_mut().mtvec = 0x8000_0100;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, 0x040072d7);
    assert_eq!(cpu.csr().mepc, 0x8000_0000);
    assert_eq!(cpu.pc(), 0x8000_0100);
}

#[test]
fn test_vector_requires_v_profile() {
    // A non-V profile traps even when VS is forced on.
    for raw in [
        0x040072d7, // vsetvli t0, zero, e8, m1, ta, mu
        0x023100d7, // vadd.vv v1, v2, v3
    ] {
        let mut cpu = cpu_with(&[raw]);
        enable_vector(&mut cpu);
        cpu.exec(1).unwrap();
        assert_eq!(cpu.csr().mcause, 2, "{raw:08x}");
        assert_eq!(cpu.csr().mtval, u64::from(raw), "{raw:08x}");
    }
}

#[test]
fn test_vector_csr_requires_v_profile() {
    let mut cpu = cpu_with(&[
        0xc20022f3, // csrr t0, vl
    ]);
    enable_vector(&mut cpu);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, 0xc20022f3);
}

#[test]
fn test_non_vector_profile_ignores_vs_writes() {
    let mut cpu = cpu_with(&[]);
    assert_eq!(cpu.csr().misa & (1 << 21), 0);
    cpu.csr_mut().write(csr::MSTATUS, csr::MSTATUS_VS_INITIAL);
    assert_eq!(cpu.csr().mstatus & csr::MSTATUS_VS_MASK, 0);
    cpu.csr_mut().write(csr::SSTATUS, csr::MSTATUS_VS_INITIAL);
    assert_eq!(cpu.csr().mstatus & csr::MSTATUS_VS_MASK, 0);
}

#[test]
fn test_vector_profile_accepts_vs_writes() {
    let mut cpu = vector_cpu(&[]);
    assert_ne!(cpu.csr().misa & (1 << 21), 0);
    cpu.csr_mut().write(csr::MSTATUS, csr::MSTATUS_VS_INITIAL);
    assert_eq!(
        cpu.csr().mstatus & csr::MSTATUS_VS_MASK,
        csr::MSTATUS_VS_INITIAL
    );
}

#[test]
fn test_vector_rejects_reserved_operand_classes() {
    for raw in [
        vector_alu_word(0x02, 3, 1, 2, 3), // vsub.vi (does not exist)
        vector_alu_word(0x03, 0, 1, 2, 3), // vrsub.vv (does not exist)
        vector_alu_word(0x24, 3, 1, 2, 3), // vmulhu.vi (does not exist)
        vector_alu_word(0x28, 2, 1, 2, 3), // vsrl with an OPMVV funct3
        vector_alu_word(0x17, 6, 1, 2, 3), // vmerge with an OPMVX funct3
        vector_alu_word(0x21, 3, 1, 3, 4), // vdiv.vi (does not exist)
        vector_alu_word(0x39, 2, 1, 2, 3), // reserved (vwmulsu is 0x3a)
    ] {
        expect_vector_trap(&[raw]);
    }
}

#[test]
fn test_vector_selector_fields_are_checked() {
    // Reserved vs1 selector for the 0x14 group.
    expect_vector_trap(&[vector_alu_word(0x14, 2, 1, 8, 15)]);
    // vid.v must be unmasked.
    expect_vector_trap(&[vector_alu_word(0x14, 2, 0, 8, 17)]);
    // vmvNr.v requires vm=1.
    expect_vector_trap(&[vector_alu_word(0x27, 3, 0, 1, 0)]);
    // Gathers may be masked but the destination may not alias the data
    // or (for .vv) the index register.
    expect_vector_trap(&[vector_alu_word(0x0C, 0, 1, 11, 4)]);
    expect_vector_trap(&[vector_alu_word(0x0C, 0, 0, 3, 11)]);
    // Slide forms are maskable but may not write v0; the up variants
    // may not alias vd and vs2.
    expect_vector_trap(&[vector_alu_word_rd(0x0E, 3, 0, 0, 3, 2)]);
    expect_vector_trap(&[vector_alu_word(0x0E, 3, 1, 11, 2)]);
    expect_vector_trap(&[vector_alu_word(0x0E, 6, 1, 11, 1)]);
    expect_vector_trap(&[vector_alu_word_rd(0x0E, 5, 0, 0, 2, 1)]);
}

#[test]
fn test_vector_traps_unknown_encoding_with_vl_zero() {
    let unknown = vector_alu_word(0x39, 2, 1, 2, 3); // reserved encoding
    let insns = [
        0xc00072d7, // vsetivli t0, 0, e8, m1, ta, mu -> vl = 0
        unknown,
    ];
    let mut cpu = vector_cpu(&insns);
    enable_vector(&mut cpu);
    cpu.exec(2).unwrap();
    assert_eq!(cpu.csr().vl, 0);
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(unknown));
}

#[test]
fn test_vector_supported_encoding_with_vl_zero() {
    let vid = vector_alu_word(0x14, 2, 1, 8, 17);
    let insns = [0xc00072d7, vid]; // vsetivli with AVL=0, then vid.v
    let mut cpu = vector_cpu(&insns);
    enable_vector(&mut cpu);
    cpu.exec(2).unwrap();
    assert_ne!(cpu.csr().mcause, 2);
    assert_eq!(cpu.pc(), 0x8000_0008);
}

#[test]
fn test_vector_rejects_unsupported_load_store_forms() {
    // Whole-register store with vm=0.
    expect_vector_trap(&[vector_mem_word(0x27, 6, 0, 0, 0x08, 0, 5)]);
    // Indexed segment (nf != 0) is not modelled yet.
    expect_vector_trap(&[vector_mem_word(0x07, 6, 1, 0, 2, 1, 5)]);
    // Fault-only-first store (sumop 0x10 on a store).
    expect_vector_trap(&[vector_mem_word(0x27, 6, 0, 0, 0x10, 0, 5)]);
}

#[test]
fn test_vector_rejects_invalid_whole_register_forms() {
    // nf must be 0/1/3/7.
    expect_vector_trap(&[vector_mem_word(0x07, 6, 0, 1, 0x08, 2, 5)]);
    // vlm/vsm are unmasked e8 forms.
    expect_vector_trap(&[vector_mem_word(0x07, 0, 0, 0, 0x0B, 0, 5)]);
    expect_vector_trap(&[vector_mem_word(0x07, 6, 0, 1, 0x0B, 0, 5)]);
}

#[test]
fn test_vector_whole_register_moves_ignore_lmul() {
    // e64/m1 is set, but vl4re32/vs4r transfer four whole registers
    // (4 * 16 bytes) regardless of SEW/LMUL.
    let load = vector_mem_word(0x07, 6, 0, 1, 0x08, 3, 1); // vl4re32.v v8, (x1)
    let store = vector_mem_word(0x27, 6, 0, 1, 0x08, 3, 2); // vs4r.v v8, (x2)
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x00000117, // auipc x2, 0
        0x2f810113, // addi x2, x2, 0x2f8 -> base + 0x300
        0x05807757, // vsetvli a4, zero, e64, m1, ta
        load, store, 0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    for i in 0..64u64 {
        cpu.phys_write(0x8000_0200 + i, 1, (i * 7 + 1) & 0xff);
    }
    cpu.exec(8).unwrap();
    for i in 0..64u64 {
        assert_eq!(
            cpu.phys_read(0x8000_0300 + i, 1),
            (i * 7 + 1) & 0xff,
            "byte {i}"
        );
    }
    // The group spans v8..v11.
    assert_eq!(cpu.vreg_read_byte(8, 0), 1);
    assert_eq!(cpu.vreg_read_byte(11, 15), ((63 * 7 + 1) & 0xff) as u8);
}

#[test]
fn test_vector_mask_register_moves() {
    let load = vector_mem_word(0x07, 0, 0, 1, 0x0B, 0, 1); // vlm.v v8, (x1)
    let store = vector_mem_word(0x27, 0, 0, 1, 0x0B, 0, 2); // vsm.v v8, (x2)
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x00000117, // auipc x2, 0
        0x2f810113, // addi x2, x2, 0x2f8 -> base + 0x300
        load, store, 0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    for i in 0..16u64 {
        cpu.phys_write(0x8000_0200 + i, 1, 0xA0 + i);
    }
    cpu.exec(7).unwrap();
    for i in 0..16u64 {
        assert_eq!(cpu.phys_read(0x8000_0300 + i, 1), 0xA0 + i, "byte {i}");
    }
    assert_eq!(cpu.vreg_read_byte(8, 0), 0xA0);
    assert_eq!(cpu.vreg_read_byte(8, 15), 0xAF);
}

#[test]
fn test_vector_viota() {
    let mut cpu = vector_cpu(&[vector_alu_word(0x14, 2, 1, 2, 16)]); // viota.m v11, v2
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 8;
    for i in [1u64, 3, 5] {
        cpu.vmask_set(2, i);
    }
    cpu.exec(1).unwrap();
    for (i, expect) in [0u64, 0, 1, 1, 2, 2, 3, 3].iter().enumerate() {
        assert_eq!(cpu.vreg_read_elem(11, i as u64, 1), *expect, "i={i}");
    }
}

#[test]
fn test_vector_vrgather() {
    let mut cpu = vector_cpu(&[vector_alu_word(0x0C, 0, 1, 3, 4)]); // vrgather.vv v11, v3, v4
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1 (VLMAX = 16)
    cpu.csr_mut().vl = 4;
    for (i, value) in [10u64, 20, 30, 40].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 1, *value);
    }
    for (i, index) in [0u64, 2, 16, 1].iter().enumerate() {
        cpu.vreg_write_elem(4, i as u64, 1, *index);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 10);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 30);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 0);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 20);
}

#[test]
fn test_vector_vslide() {
    // vslidedown.vx v11, v3, x5 with offset 2.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0F, 4, 1, 3, 5)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    cpu.regs[5] = 2;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 3);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 4);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 0);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0);

    // vslideup.vx v11, v3, x5 leaves the low elements undisturbed.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 4, 1, 3, 5)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    cpu.regs[5] = 2;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 1, *value);
    }
    for i in 0..4u64 {
        cpu.vreg_write_elem(11, i, 1, 0xFF);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 0xFF);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xFF);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 1);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 2);
}

/// Run an OPMVV `vv` binary op on e8/m1 with vd=v11, vs2=v3, vs1=v4.
fn run_vector_binary(funct6: u32, lhs: [u64; 4], rhs: [u64; 4]) -> [u64; 4] {
    let mut cpu = vector_cpu(&[vector_alu_word(funct6, 2, 1, 3, 4)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    for i in 0..4u64 {
        cpu.vreg_write_elem(3, i, 1, lhs[i as usize]);
        cpu.vreg_write_elem(4, i, 1, rhs[i as usize]);
    }
    cpu.exec(1).unwrap();
    [0, 1, 2, 3].map(|i| cpu.vreg_read_elem(11, i as u64, 1))
}

#[test]
fn test_vector_div_rem() {
    // Unsigned division/remainder, including division by zero.
    assert_eq!(
        run_vector_binary(0x20, [100, 7, 255, 8], [7, 0, 1, 2]),
        [14, 255, 255, 4]
    );
    assert_eq!(
        run_vector_binary(0x22, [100, 7, 255, 8], [7, 0, 1, 3]),
        [2, 7, 0, 2]
    );
    // Signed division: INT_MIN / -1 overflows to INT_MIN, division by
    // zero gives -1, and the quotient truncates toward zero.
    assert_eq!(
        run_vector_binary(0x21, [0x80, 0xFD, 7, 0xF9], [0xFF, 2, 0, 2]),
        [0x80, 0xFF, 0xFF, 0xFD]
    );
    // Signed remainder follows the dividend; INT_MIN % -1 is 0.
    assert_eq!(
        run_vector_binary(0x23, [0x80, 7, 0xF9, 0xFB], [0xFF, 0, 2, 2]),
        [0, 7, 0xFF, 0xFF]
    );
}

#[test]
fn test_vector_strided_segments() {
    let load = vector_mem_word(0x07, 0, 2, 1, 5, 1, 1); // vlsseg2e8.v v8, (x1), x5
    let store = vector_mem_word(0x27, 0, 2, 1, 5, 1, 2); // vssseg2e8.v v8, (x2), x5
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        0x00000117, // auipc x2, 0
        0x2f810113, // addi x2, x2, 0x2f8 -> base + 0x300
        load, store, 0x00000073, // ecall
    ]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[5] = 4;
    for i in 0..8u64 {
        cpu.phys_write(0x8000_0200 + i, 1, 10 + i);
    }
    cpu.exec(6).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 10);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 14);
    assert_eq!(cpu.vreg_read_elem(9, 0, 1), 11);
    assert_eq!(cpu.vreg_read_elem(9, 1, 1), 15);
    assert_eq!(cpu.phys_read(0x8000_0300, 1), 10);
    assert_eq!(cpu.phys_read(0x8000_0301, 1), 11);
    assert_eq!(cpu.phys_read(0x8000_0304, 1), 14);
    assert_eq!(cpu.phys_read(0x8000_0305, 1), 15);
}

#[test]
fn test_vector_indexed_load_store() {
    // vluxei8.v v11, (x1), v3 with indices 0,2,4,6.
    let mut cpu = vector_cpu(&[
        0x00000097, // auipc x1, 0
        0x20008093, // addi x1, x1, 0x200
        vector_mem_word(0x07, 0, 1, 1, 3, 0, 1),
    ]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    for i in 0..64u64 {
        cpu.phys_write(0x8000_0200 + i, 1, (i * 3 + 1) & 0xff);
    }
    for (i, index) in [0u64, 2, 4, 6].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 1, *index);
    }
    cpu.exec(3).unwrap();
    for i in 0..4u64 {
        assert_eq!(
            cpu.vreg_read_elem(8, i, 1),
            (i * 2 * 3 + 1) & 0xff,
            "index {i}"
        );
    }

    // vsuxei16.v v11, (x2), v3.
    let mut cpu = vector_cpu(&[
        0x00000117, // auipc x2, 0
        0x30010113, // addi x2, x2, 0x300
        vector_mem_word(0x27, 5, 1, 1, 3, 0, 2),
    ]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08; // e16, m1
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(8, 0, 2, 0x1111);
    cpu.vreg_write_elem(8, 1, 2, 0x2222);
    cpu.vreg_write_elem(3, 0, 2, 0);
    cpu.vreg_write_elem(3, 1, 2, 4);
    cpu.exec(3).unwrap();
    assert_eq!(cpu.phys_read(0x8000_0300, 2), 0x1111);
    assert_eq!(cpu.phys_read(0x8000_0304, 2), 0x2222);
}

#[test]
fn test_vector_widening_add_sub_mul() {
    // e8 -> e16; vd=v2, vs2=v4, vs1=v6.
    let run = |raw: u32| -> [u64; 2] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 2;
        cpu.vreg_write_elem(4, 0, 1, 0x80);
        cpu.vreg_write_elem(4, 1, 1, 0xFF);
        cpu.vreg_write_elem(6, 0, 1, 1);
        cpu.vreg_write_elem(6, 1, 1, 2);
        cpu.exec(1).unwrap();
        [cpu.vreg_read_elem(2, 0, 2), cpu.vreg_read_elem(2, 1, 2)]
    };
    assert_eq!(run(0xc2432157), [0x0081, 0x0101]); // vwaddu.vv
    assert_eq!(run(0xc6432157), [0xFF81, 0x0001]); // vwadd.vv
    assert_eq!(run(0xce432157), [0xFF7F, 0xFFFD]); // vwsub.vv
    assert_eq!(run(0xee432157), [0xFF80, 0xFFFE]); // vwmul.vv
}

#[test]
fn test_vector_widening_accumulate() {
    let mut cpu = vector_cpu(&[0xf6456157]); // vwmacc.vx v2, a0, v4
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[10] = 3;
    cpu.vreg_write_elem(4, 0, 1, 2);
    cpu.vreg_write_elem(4, 1, 1, 0xFF);
    cpu.vreg_write_elem(2, 0, 2, 10);
    cpu.vreg_write_elem(2, 1, 2, 0);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(2, 0, 2), 16);
    assert_eq!(cpu.vreg_read_elem(2, 1, 2), 0xFFFD);
}

#[test]
fn test_vector_widening_wv_operand_order() {
    // .wv reads vs2 at 2*SEW and vs1 at SEW; the old code had them
    // reversed and treated the wv add forms as subtractions.
    let run = |funct6: u32| -> [u64; 2] {
        let raw = vector_alu_word(funct6, 2, 1, 4, 6);
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 2;
        cpu.vreg_write_elem(4, 0, 2, 0x0100);
        cpu.vreg_write_elem(4, 1, 2, 0x00FF);
        cpu.vreg_write_elem(6, 0, 1, 0x20);
        cpu.vreg_write_elem(6, 1, 1, 0x02);
        cpu.exec(1).unwrap();
        [cpu.vreg_read_elem(11, 0, 2), cpu.vreg_read_elem(11, 1, 2)]
    };
    assert_eq!(run(0x34), [0x0120, 0x0101]); // vwaddu.wv
    assert_eq!(run(0x35), [0x0120, 0x0101]); // vwadd.wv
    assert_eq!(run(0x36), [0x00E0, 0x00FD]); // vwsubu.wv
}

#[test]
fn test_vector_widening_mixed_sign() {
    // vwmaccsu.vv: unsigned vs2 x signed vs1.
    let raw = vector_alu_word(0x3F, 2, 1, 4, 6);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(4, 0, 1, 0xFF);
    cpu.vreg_write_elem(6, 0, 1, 0x02);
    cpu.vreg_write_elem(11, 0, 2, 10);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 2), 520);

    // vwmaccus.vx: signed vs2 x unsigned rs1.
    let raw = vector_alu_word(0x3E, 6, 1, 4, 10);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 1;
    cpu.regs[10] = 0xFF;
    cpu.vreg_write_elem(4, 0, 1, 0xFF);
    cpu.vreg_write_elem(11, 0, 2, 300);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 2), 45);

    // vwmaccus has no .vv form.
    expect_vector_trap(&[vector_alu_word(0x3E, 2, 1, 4, 6)]);
}

#[test]
fn test_vector_widening_rejects_reserved_el_en() {
    // SEW=64 widening would need a 128-bit destination element (ELEN=64).
    let raw = vector_alu_word(0x30, 2, 1, 4, 6);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.csr_mut().vl = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // EMUL = 2*LMUL must not exceed 8.
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 3; // e8, m8
    cpu.csr_mut().vl = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_reduction_traps_on_vstart() {
    let raw = vector_alu_word(0x00, 2, 1, 4, 6); // vredsum.vs
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.csr_mut().vstart = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_zext_and_sext() {
    // e16 destination, e8 source: vzext.vf2 v1, v2.
    let mut cpu = vector_cpu(&[0x4a2320d7]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08; // e16, m1
    cpu.csr_mut().vl = 4;
    for (i, value) in [0x7Fu64, 0x80, 0xFF, 0x01].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(1, 0, 2), 0x007F);
    assert_eq!(cpu.vreg_read_elem(1, 1, 2), 0x0080);
    assert_eq!(cpu.vreg_read_elem(1, 2, 2), 0x00FF);

    // vsext.vf2 v3, v4.
    let mut cpu = vector_cpu(&[0x4a43a1d7]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08;
    cpu.csr_mut().vl = 4;
    for (i, value) in [0x7Fu64, 0x80, 0xFF, 0x01].iter().enumerate() {
        cpu.vreg_write_elem(4, i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(3, 0, 2), 0x007F);
    assert_eq!(cpu.vreg_read_elem(3, 1, 2), 0xFF80);
    assert_eq!(cpu.vreg_read_elem(3, 2, 2), 0xFFFF);
}

#[test]
fn test_vector_rejects_invalid_vzext_forms() {
    // Reserved selector (vs1=1).
    expect_vector_trap(&[vector_alu_word(0x12, 2, 1, 2, 1)]);
    // vzext.vf2 with e8 has a 4-bit source element; reserved.
    let mut cpu = vector_cpu(&[0x4a2320d7]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, 0x4a2320d7);
}

#[test]
fn test_vector_supported_loads_still_execute() {
    // vle32.v v0, (x1) with vl=0 touches no memory and must not trap.
    let mut cpu = vector_cpu(&[vector_mem_word(0x07, 6, 0, 0, 0, 0, 1)]);
    enable_vector(&mut cpu);
    cpu.exec(1).unwrap();
    assert_ne!(cpu.csr().mcause, 2);
}
