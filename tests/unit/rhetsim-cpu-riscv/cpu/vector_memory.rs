//! Vector memory addressing, segment, gather and mask tests.

use super::*;
use crate::helpers::*;

#[test]
fn test_vector_whole_register_alignment_and_vstart() {
    // vl2re32.v v8, (x1): nf=1 -> two 16-byte registers.
    let mut cpu = vector_cpu(&[vector_mem_word(0x07, 6, 0, 1, 0x08, 1, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e32
    cpu.regs[1] = 0x8000_0200;
    for i in 0..32u64 {
        cpu.phys_write(0x8000_0200 + i, 1, 0xA0 + i);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_byte(8, 0), 0xA0);
    assert_eq!(cpu.vreg_read_byte(9, 15), 0xBF);

    // vstart counts EEW elements, not bytes: skip the first 4 bytes.
    let mut cpu = vector_cpu(&[vector_mem_word(0x07, 6, 0, 1, 0x08, 1, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vstart = 1;
    cpu.regs[1] = 0x8000_0200;
    for i in 0..32u64 {
        cpu.phys_write(0x8000_0200 + i, 1, 0xA0 + i);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_byte(8, 0), 0);
    assert_eq!(cpu.vreg_read_byte(8, 4), 0xA4);

    // An unaligned vd for a two-register group traps.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 6, 0, 1, 0x08, 1), 1, 9);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // vd=24 with NREG=8 ends exactly at v31.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 0, 0, 1, 0x08, 7),
        1,
        24,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.phys_write(0x8000_0200, 1, 0x5A);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_byte(24, 0), 0x5A);
}

#[test]
fn test_vector_mixed_width_load_store() {
    // e8 vtype + vle32.v v4: data EMUL=4, vd must be 4-aligned.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 6, 0, 1, 0, 0),
        1,
        4,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    cpu.regs[1] = 0x8000_0200;
    for i in 0..4u64 {
        cpu.phys_write(0x8000_0200 + i * 4, 4, 0x1122_3300 + i);
    }
    cpu.exec(1).unwrap();
    for i in 0..4u64 {
        assert_eq!(cpu.vreg_read_elem(4, i, 4), 0x1122_3300 + i);
    }

    // vd=5 is unaligned for EMUL=4.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 6, 0, 1, 0, 0), 1, 5);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e8/m1 + vlseg2e32.v v8: EMUL=4, fields at v8 and v12.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 6, 0, 1, 0, 1),
        1,
        8,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    for i in 0..2u64 {
        for f in 0..2u64 {
            cpu.phys_write(0x8000_0200 + i * 8 + f * 4, 4, 0x100 + i * 2 + f);
        }
    }
    cpu.exec(1).unwrap();
    for i in 0..2u64 {
        assert_eq!(cpu.vreg_read_elem(8, i, 4), 0x100 + i * 2);
        assert_eq!(cpu.vreg_read_elem(12, i, 4), 0x101 + i * 2);
    }

    // e8/m2 + vlseg2e32: EMUL=8, fields=2 -> span 16 > 8.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 6, 0, 1, 0, 1), 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e8/m8 + vle64: EMUL=64 exceeds the 8-register cap.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 7, 0, 1, 0, 0), 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x03; // e8, m8
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e64/mf2 + vle8: EMUL=1/16 is below the architectural minimum.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 0, 0, 1, 0, 0), 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x1F; // e64, mf2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_fractional_lmul_segment_fields() {
    // e32/mf2 + vlseg2e8: EMUL=1/8 but each field still occupies one
    // whole register (vd and vd+1), not the same register.
    let mut cpu = vector_cpu(&[vector_mem_word(0x07, 0, 0, 1, 0, 1, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x17; // e32, mf2
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    for (i, value) in [0x11u64, 0x21, 0x12, 0x22].iter().enumerate() {
        cpu.phys_write(0x8000_0200 + i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 0x11);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 0x12);
    assert_eq!(cpu.vreg_read_elem(9, 0, 1), 0x21);
    assert_eq!(cpu.vreg_read_elem(9, 1, 1), 0x22);
}

#[test]
fn test_vector_indexed_width_and_emul() {
    // e16 data with 8-bit indices.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 0, 1, 1, 3, 0),
        1,
        11,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08; // e16, m1
    cpu.csr_mut().vl = 4;
    cpu.regs[1] = 0x8000_0200;
    for i in 0..4u64 {
        cpu.vreg_write_elem(3, i, 1, i * 2);
        cpu.phys_write(0x8000_0200 + i * 2, 2, 0x5000 + i);
    }
    cpu.exec(1).unwrap();
    for i in 0..4u64 {
        assert_eq!(cpu.vreg_read_elem(11, i, 2), 0x5000 + i);
    }

    // e8 data with 32-bit indices: index EMUL=4, vs2 must be aligned.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 6, 1, 1, 4, 0),
        1,
        11,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    cpu.regs[1] = 0x8000_0200;
    for i in 0..4u64 {
        cpu.vreg_write_elem(4, i, 4, i);
        cpu.phys_write(0x8000_0200 + i, 1, 0x60 + i);
    }
    cpu.exec(1).unwrap();
    for i in 0..4u64 {
        assert_eq!(cpu.vreg_read_elem(11, i, 1), 0x60 + i);
    }

    // e64 data with 32-bit indices.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 6, 1, 1, 4, 0),
        1,
        11,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(4, 0, 4, 0);
    cpu.vreg_write_elem(4, 1, 4, 8);
    cpu.phys_write(0x8000_0200, 8, 0x1122_3344_5566_7788);
    cpu.phys_write(0x8000_0208, 8, 0x99AA_BBCC_DDEE_FF00);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 0x1122_3344_5566_7788);
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), 0x99AA_BBCC_DDEE_FF00);

    // Index EMUL > 8: e8/m2 + vluxei64.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 7, 1, 1, 4, 0), 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Index EMUL < 1/8: e64/mf2 + vluxei8.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 0, 1, 1, 8, 0), 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x1F; // e64, mf2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Misaligned index group: e8/m1 + vluxei32 requires vs2 % 4 == 0.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 6, 1, 1, 3, 0), 1, 11);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Misaligned data group: e8/m2 + vluxei8 with vd=9.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 0, 1, 1, 4, 0), 1, 9);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Single-field overlap when the index EEW is narrower than SEW.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 0, 1, 1, 11, 0), 1, 11);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08; // e16
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_indexed_segments() {
    // vluxseg2ei8.v v8, (x1), v3: 8-bit indices, two 8-bit data fields.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 0, 1, 1, 3, 1),
        1,
        8,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(3, 0, 1, 0);
    cpu.vreg_write_elem(3, 1, 1, 4);
    for (addr, value) in [(0u64, 0x11u64), (1, 0x21), (4, 0x12), (5, 0x22)] {
        cpu.phys_write(0x8000_0200 + addr, 1, value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 0x11);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 0x12);
    assert_eq!(cpu.vreg_read_elem(9, 0, 1), 0x21);
    assert_eq!(cpu.vreg_read_elem(9, 1, 1), 0x22);

    // vsuxseg2ei8.v v8, (x1), v3.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x27, 0, 1, 1, 3, 1),
        1,
        8,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(3, 0, 1, 0);
    cpu.vreg_write_elem(3, 1, 1, 4);
    cpu.vreg_write_elem(8, 0, 1, 0x33);
    cpu.vreg_write_elem(8, 1, 1, 0x44);
    cpu.vreg_write_elem(9, 0, 1, 0x55);
    cpu.vreg_write_elem(9, 1, 1, 0x66);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.phys_read(0x8000_0200, 1), 0x33);
    assert_eq!(cpu.phys_read(0x8000_0201, 1), 0x55);
    assert_eq!(cpu.phys_read(0x8000_0204, 1), 0x44);
    assert_eq!(cpu.phys_read(0x8000_0205, 1), 0x66);

    // e16 data with 8-bit indices: data width comes from vtype SEW.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 0, 1, 1, 3, 1),
        1,
        8,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x08; // e16, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(3, 0, 1, 0);
    cpu.vreg_write_elem(3, 1, 1, 4);
    for (addr, value) in [(0u64, 0x1111u64), (2, 0x2222), (4, 0x3333), (6, 0x4444)] {
        cpu.phys_write(0x8000_0200 + addr, 2, value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 2), 0x1111);
    assert_eq!(cpu.vreg_read_elem(8, 1, 2), 0x3333);
    assert_eq!(cpu.vreg_read_elem(9, 0, 2), 0x2222);
    assert_eq!(cpu.vreg_read_elem(9, 1, 2), 0x4444);

    // e8/m2: field step is LMUL, so fields live at v8 and v10.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 0, 1, 1, 4, 1),
        1,
        8,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(4, 0, 1, 0);
    cpu.vreg_write_elem(4, 1, 1, 4);
    for (addr, value) in [(0u64, 0x11u64), (1, 0x21), (4, 0x12), (5, 0x22)] {
        cpu.phys_write(0x8000_0200 + addr, 1, value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 0x11);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 0x12);
    assert_eq!(cpu.vreg_read_elem(10, 0, 1), 0x21);
    assert_eq!(cpu.vreg_read_elem(10, 1, 1), 0x22);

    // e32/mf2: fractional data group but one whole register per field.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 0, 1, 1, 4, 1),
        1,
        8,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x17; // e32, mf2
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(4, 0, 1, 0);
    cpu.vreg_write_elem(4, 1, 1, 8);
    for (addr, value) in [(0u64, 0xA0u64), (4, 0xA1), (8, 0xA2), (12, 0xA3)] {
        cpu.phys_write(0x8000_0200 + addr, 4, value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 4), 0xA0);
    assert_eq!(cpu.vreg_read_elem(8, 1, 4), 0xA2);
    assert_eq!(cpu.vreg_read_elem(9, 0, 4), 0xA1);
    assert_eq!(cpu.vreg_read_elem(9, 1, 4), 0xA3);

    // Masked load: only lane 0 is active.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 0, 1, 0, 3, 1),
        1,
        8,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(3, 0, 1, 0);
    cpu.vreg_write_elem(3, 1, 1, 4);
    cpu.phys_write(0x8000_0200, 1, 0x77);
    cpu.phys_write(0x8000_0201, 1, 0x78);
    cpu.vreg_write_elem(8, 0, 1, 0xEE);
    cpu.vreg_write_elem(8, 1, 1, 0xEE);
    cpu.vreg_write_elem(9, 0, 1, 0xEE);
    cpu.vreg_write_elem(9, 1, 1, 0xEE);
    cpu.vmask_set(0, 0);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 0x77);
    assert_eq!(cpu.vreg_read_elem(9, 0, 1), 0x78);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(9, 1, 1), 0xEE);

    // vstart restarts at element 1.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x07, 0, 1, 1, 3, 1),
        1,
        8,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.csr_mut().vstart = 1;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(3, 0, 1, 0);
    cpu.vreg_write_elem(3, 1, 1, 4);
    cpu.phys_write(0x8000_0200, 1, 0x91);
    cpu.phys_write(0x8000_0204, 1, 0x92);
    cpu.phys_write(0x8000_0205, 1, 0x93);
    cpu.vreg_write_elem(8, 0, 1, 0xEE);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(8, 1, 1), 0x92);
    assert_eq!(cpu.vreg_read_elem(9, 1, 1), 0x93);
}

#[test]
fn test_vector_indexed_segment_checks() {
    // Multi-field load with destination/index overlap: vd=vs2=v8, m2.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 0, 1, 1, 8, 1), 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e8/m4 with three fields needs 12 registers, over the cap of 8.
    let raw = vector_mem_word_vd(VectorMemEncoding::new(0x07, 0, 1, 1, 4, 2), 1, 8);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x02; // e8, m4
    cpu.csr_mut().vl = 0;
    cpu.regs[1] = 0x8000_0200;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // A masked indexed store may use v0 as its data source.
    let mut cpu = vector_cpu(&[vector_mem_word_vd(
        VectorMemEncoding::new(0x27, 0, 1, 0, 4, 1),
        1,
        0,
    )]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 1;
    cpu.regs[1] = 0x8000_0200;
    cpu.vreg_write_elem(4, 0, 1, 0);
    cpu.vreg_write_elem(0, 0, 1, 0x01); // mask bit 0 set and field 0 data
    cpu.vreg_write_elem(1, 0, 1, 0x22);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.phys_read(0x8000_0200, 1), 0x01);
    assert_eq!(cpu.phys_read(0x8000_0201, 1), 0x22);
}

#[test]
fn test_vector_masked_gather() {
    let setup = |raw: u32| -> RiscvCpu {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 4;
        for (i, value) in [10u64, 20, 30, 40].iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
            cpu.vreg_write_elem(11, i as u64, 1, 0xEE);
        }
        for (i, value) in [3u64, 0, 1, 2].iter().enumerate() {
            cpu.vreg_write_elem(3, i as u64, 1, *value);
        }
        cpu.vmask_set(0, 0);
        cpu.vmask_set(0, 2);
        cpu
    };
    // vrgather.vv: active lanes 0 and 2 are permuted, others untouched.
    let mut cpu = setup(vector_alu_word(0x0C, 0, 0, 2, 3));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 40);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 20);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // vrgather.vx with scalar index 2.
    let mut cpu = setup(vector_alu_word(0x0C, 4, 0, 2, 1));
    cpu.regs[1] = 2;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 30);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 30);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // vrgather.vi with immediate index 1.
    let mut cpu = setup(vector_alu_word(0x0C, 3, 0, 2, 1));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 20);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 20);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
}

#[test]
fn test_vector_vrgatherei16() {
    // e8/m1: index EMUL=2, so vs1 must be even.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 0, 1, 2, 4)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    for (i, value) in [10u64, 20, 30, 40].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
    }
    for (i, value) in [3u16, 1, 16, 0].iter().enumerate() {
        cpu.vreg_write_elem(4, i as u64, 2, u64::from(*value));
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 40);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 20);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 0); // index >= VLMAX
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 10);

    // e32/m1: index EMUL=1/2; the 16-bit indices are packed in v3.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 0, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x10; // e32, m1
    cpu.csr_mut().vl = 4;
    for (i, value) in [0x1111_1111u64, 0x2222_2222, 0x3333_3333, 0x4444_4444]
        .iter()
        .enumerate()
    {
        cpu.vreg_write_elem(2, i as u64, 4, *value);
    }
    for (i, value) in [2u16, 0, 4, 1].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 2, u64::from(*value));
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 0x3333_3333);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 0x1111_1111);
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), 0);
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), 0x2222_2222);

    // e64/m1: index EMUL=1/4; VLMAX=2.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 0, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 8, 0xAAAA_AAAA_AAAA_AAAA);
    cpu.vreg_write_elem(2, 1, 8, 0xBBBB_BBBB_BBBB_BBBB);
    cpu.vreg_write_elem(3, 0, 2, 1);
    cpu.vreg_write_elem(3, 1, 2, 0);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 0xBBBB_BBBB_BBBB_BBBB);
    assert_eq!(cpu.vreg_read_elem(11, 1, 8), 0xAAAA_AAAA_AAAA_AAAA);

    // e8/m2: data group EMUL=2, index EMUL=4; vd must be even and the
    // index group must be 4-aligned.
    let mut cpu = vector_cpu(&[vector_alu_word_rd(0x0E, 0, 0, 12, 2, 4)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 4;
    for (i, value) in [50u64, 60, 70, 80].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
        cpu.vreg_write_elem(12, i as u64, 1, 0xEE);
    }
    for (i, value) in [1u16, 2, 3, 0].iter().enumerate() {
        cpu.vreg_write_elem(4, i as u64, 2, u64::from(*value));
    }
    cpu.vmask_set(0, 1);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(12, 0, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(12, 1, 1), 70);
    assert_eq!(cpu.vreg_read_elem(12, 2, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(12, 3, 1), 0xEE);

    // e64/mf2: index EMUL=1/8 is the fractional minimum and remains legal.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 0, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x1F; // e64, mf2
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, 0x1234_5678_9ABC_DEF0);
    cpu.vreg_write_elem(3, 0, 2, 0);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 0x1234_5678_9ABC_DEF0);
}

#[test]
fn test_vector_vrgatherei16_checks() {
    // Index EMUL > 8: e8/m8 gives 16.
    let raw = vector_alu_word_rd(0x0E, 0, 1, 8, 2, 4);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x03; // e8, m8
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Misaligned index group: e8/m1 index EMUL=2 with vs1=3.
    let raw = vector_alu_word(0x0E, 0, 1, 2, 3);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Misaligned destination: e8/m2 with vd=11.
    let raw = vector_alu_word_rd(0x0E, 0, 1, 11, 2, 4);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01;
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // rd == vs2.
    let raw = vector_alu_word(0x0E, 0, 1, 11, 4);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Destination/index group overlap: vd=v11, index group v10-v11.
    let raw = vector_alu_word(0x0E, 0, 1, 2, 10);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // Masked form may not write v0.
    let raw = vector_alu_word_rd(0x0E, 0, 0, 0, 2, 4);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_masked_slides() {
    let setup = |raw: u32| -> RiscvCpu {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 4;
        for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
            cpu.vreg_write_elem(11, i as u64, 1, 0xEE);
        }
        cpu.vmask_set(0, 0);
        cpu.vmask_set(0, 2);
        cpu
    };
    // vslide1up.vx: lane 0 gets the scalar, lane 2 shifts in vs2[1].
    let mut cpu = setup(vector_alu_word(0x0E, 6, 0, 2, 1));
    cpu.regs[1] = 9;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 9);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 2);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // vslide1down.vx: lane 0 = vs2[1], lane 2 = vs2[3].
    let mut cpu = setup(vector_alu_word(0x0F, 6, 0, 2, 1));
    cpu.regs[1] = 9;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 4);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // The slide1down scalar only lands on an active last lane.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0F, 6, 0, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
        cpu.vreg_write_elem(11, i as u64, 1, 0xEE);
    }
    cpu.regs[1] = 9;
    cpu.vmask_set(0, 3);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 9);

    // vslideup.vi offset 1: active lane 0 is below the offset and kept,
    // active lane 2 shifts in vs2[1].
    let mut cpu = setup(vector_alu_word(0x0E, 3, 0, 2, 1));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 2);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // vslidedown.vi offset 1.
    let mut cpu = setup(vector_alu_word(0x0F, 3, 0, 2, 1));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0xEE);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 4);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xEE);

    // slidedown may alias vd and vs2; slideup may not.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0F, 4, 1, 11, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(11, i as u64, 1, *value);
    }
    cpu.regs[1] = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 2);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 3);
    assert_eq!(cpu.vreg_read_elem(11, 2, 1), 4);
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0);

    for raw in [
        vector_alu_word(0x0E, 3, 1, 11, 1), // slideup vd == vs2
        vector_alu_word(0x0E, 6, 1, 11, 1), // slide1up vd == vs2
    ] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0;
        cpu.csr_mut().vl = 0;
        cpu.exec(1).unwrap();
        assert_eq!(cpu.csr().mcause, 2);
        assert_eq!(cpu.csr().mtval, u64::from(raw));
    }

    // e8/m2 with an odd vd is misaligned for the group.
    let raw = vector_alu_word_rd(0x0E, 3, 1, 11, 2, 1);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x01; // e8, m2
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_masked_fp_slides() {
    let setup = |raw: u32| -> RiscvCpu {
        let mut cpu = fp32_cpu(raw);
        write_f32_vec(&mut cpu, 2, &[1.0, 2.0, 3.0, 4.0]);
        write_f32_vec(&mut cpu, 11, &[9.0; 4]);
        cpu.set_fp32(1, 7.0);
        cpu.vmask_set(0, 0);
        cpu.vmask_set(0, 2);
        cpu
    };
    // vfslide1up.vf: lane 0 gets the scalar, lane 2 shifts in vs2[1].
    let mut cpu = setup(vector_alu_word(0x0E, 5, 0, 2, 1));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), u64::from(7.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), u64::from(9.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), u64::from(2.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), u64::from(9.0f32.to_bits()));

    // vfslide1down.vf.
    let mut cpu = setup(vector_alu_word(0x0F, 5, 0, 2, 1));
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), u64::from(2.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), u64::from(9.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 2, 4), u64::from(4.0f32.to_bits()));
    assert_eq!(cpu.vreg_read_elem(11, 3, 4), u64::from(9.0f32.to_bits()));

    // vfslide1up requires distinct vd/vs2 groups.
    let raw = vector_alu_word(0x0E, 5, 1, 11, 1);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // A masked FP slide may not write v0.
    let raw = vector_alu_word_rd(0x0E, 5, 0, 0, 2, 1);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e32/m2 with an odd vd is misaligned for the group.
    let raw = vector_alu_word_rd(0x0E, 5, 1, 11, 2, 1);
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vtype = 0x11; // e32, m2
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_alu_traps_on_nonzero_vstart() {
    for raw in [
        vector_alu_word(0x00, 0, 1, 2, 3), // vadd.vv
        vector_alu_word(0x0C, 0, 1, 2, 3), // vrgather.vv
        vector_alu_word(0x0E, 0, 1, 2, 4), // vrgatherei16.vv
        vector_alu_word(0x0E, 3, 1, 2, 1), // vslideup.vi
    ] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0;
        cpu.csr_mut().vl = 4;
        cpu.csr_mut().vstart = 1;
        cpu.exec(1).unwrap();
        assert_eq!(cpu.csr().mcause, 2, "{raw:08x}");
        assert_eq!(cpu.csr().mtval, u64::from(raw));
    }

    // The check also covers the FP ALU path.
    let raw = vector_alu_word(0x0E, 5, 1, 2, 1); // vfslide1up.vf
    let mut cpu = fp32_cpu(raw);
    cpu.csr_mut().vstart = 1;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_vta_vma_policy() {
    // Agnostic (vta/vma=1) permits undisturbed; this model always keeps
    // tail lanes and masked-off lanes unchanged. Pin all four bit
    // combinations with sentinel pre-fills.
    for policy in [0x00u64, 0x40, 0x80, 0xC0] {
        // Masked vadd.vv with vl=8 (< VLMAX=16) and mask 0x55.
        let mut cpu = vector_cpu(&[vector_alu_word(0x00, 0, 0, 2, 3)]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = policy; // e8, m1 plus the ta/ma bits
        cpu.csr_mut().vl = 8;
        for i in 0..16u64 {
            cpu.vreg_write_elem(11, i, 1, 0xEE);
            cpu.vreg_write_elem(2, i, 1, i);
            cpu.vreg_write_elem(3, i, 1, 0x10);
        }
        for bit in [0u64, 2, 4, 6] {
            cpu.vmask_set(0, bit);
        }
        cpu.exec(1).unwrap();
        for i in 0..16u64 {
            let expected = if matches!(i, 0 | 2 | 4 | 6) {
                i + 0x10
            } else {
                0xEE
            };
            assert_eq!(
                cpu.vreg_read_elem(11, i, 1),
                expected,
                "policy={policy:#x} lane={i}"
            );
        }
        assert_eq!(cpu.csr().vtype & 0xC0, policy);

        // Masked vle8.v: only active lanes load.
        let mut cpu = vector_cpu(&[vector_mem_word_vd(
            VectorMemEncoding::new(0x07, 0, 0, 0, 0, 0),
            1,
            8,
        )]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = policy;
        cpu.csr_mut().vl = 8;
        cpu.regs[1] = 0x8000_0200;
        for i in 0..8u64 {
            cpu.phys_write(0x8000_0200 + i, 1, 0x30 + i);
        }
        for i in 0..16u64 {
            cpu.vreg_write_elem(8, i, 1, 0xEE);
        }
        for bit in [0u64, 2, 4, 6] {
            cpu.vmask_set(0, bit);
        }
        cpu.exec(1).unwrap();
        for i in 0..16u64 {
            let expected = if matches!(i, 0 | 2 | 4 | 6) {
                0x30 + i
            } else {
                0xEE
            };
            assert_eq!(
                cpu.vreg_read_elem(8, i, 1),
                expected,
                "policy={policy:#x} lane={i}"
            );
        }

        // Masked vslideup.vi offset 1.
        let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 3, 0, 2, 1)]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = policy;
        cpu.csr_mut().vl = 8;
        for i in 0..16u64 {
            cpu.vreg_write_elem(11, i, 1, 0xEE);
            cpu.vreg_write_elem(2, i, 1, i);
        }
        for bit in [0u64, 2, 4, 6] {
            cpu.vmask_set(0, bit);
        }
        cpu.exec(1).unwrap();
        for i in 0..16u64 {
            let expected = match i {
                0 => 0xEE, // active but below the slide offset
                2 => 1,
                4 => 3,
                6 => 5,
                _ => 0xEE,
            };
            assert_eq!(
                cpu.vreg_read_elem(11, i, 1),
                expected,
                "policy={policy:#x} lane={i}"
            );
        }
    }
}

#[test]
fn test_vector_shift_left_and_zimm5() {
    // vsll.vv/vx/vi share funct6 0x25 with vmul.
    let mut cpu = vector_cpu(&[vector_alu_word(0x25, 0, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 4;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
    }
    for (i, value) in [1u64, 1, 2, 2].iter().enumerate() {
        cpu.vreg_write_elem(3, i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(
        [0, 1, 2, 3].map(|i| cpu.vreg_read_elem(11, i, 1)),
        [2, 4, 12, 16]
    );

    let mut cpu = vector_cpu(&[vector_alu_word(0x25, 4, 1, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
    }
    cpu.regs[1] = 3;
    cpu.exec(1).unwrap();
    assert_eq!(
        [0, 1, 2, 3].map(|i| cpu.vreg_read_elem(11, i, 1)),
        [8, 16, 24, 32]
    );

    // Shift-immediate amounts are zimm5 (zero-extended); with SEW=64 a
    // sign-extended 23 would shift by 55. This is the exact word the
    // official rootfs executes.
    let mut cpu = vector_cpu(&[0x968BB457]); // vsll.vi v8, v8, 23
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64, m1
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(8, 0, 8, 1);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(8, 0, 8), 1 << 23);

    let mut cpu = vector_cpu(&[vector_alu_word(0x28, 3, 1, 2, 23)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18;
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, 1 << 40);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), 1 << 17);

    let mut cpu = vector_cpu(&[vector_alu_word(0x29, 3, 1, 2, 23)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18;
    cpu.csr_mut().vl = 1;
    cpu.vreg_write_elem(2, 0, 8, 0x8000_0000_0000_0000);
    cpu.exec(1).unwrap();
    let expected = ((0x8000_0000_0000_0000u64 as i64) >> 23) as u64;
    assert_eq!(cpu.vreg_read_elem(11, 0, 8), expected);
}
