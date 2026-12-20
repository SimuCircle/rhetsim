//! Vector fixed-point, narrowing, high-multiply and slide-one tests.

use super::*;
use crate::helpers::*;

#[test]
fn test_vector_fixed_point_averaging() {
    let run = |raw: u32, vxrm: u64, a: [u64; 2], b: [u64; 2]| -> [u64; 2] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 2;
        cpu.csr_mut().vcsr = vxrm << 1;
        for (i, (left, right)) in a.iter().zip(b.iter()).enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *left);
            cpu.vreg_write_elem(3, i as u64, 1, *right);
        }
        cpu.regs[1] = b[0];
        cpu.exec(1).unwrap();
        [cpu.vreg_read_elem(11, 0, 1), cpu.vreg_read_elem(11, 1, 1)]
    };
    // vaaddu.vv: 0xFF + 0 and 0x01 + 0.
    let vaaddu = vector_alu_word(0x08, 2, 1, 2, 3);
    assert_eq!(run(vaaddu, 0, [0xFF, 1], [0, 0]), [0x80, 1]); // RNU
    assert_eq!(run(vaaddu, 1, [0xFF, 1], [0, 0]), [0x80, 0]); // RNE
    assert_eq!(run(vaaddu, 2, [0xFF, 1], [0, 0]), [0x7F, 0]); // RDN
    assert_eq!(run(vaaddu, 3, [0xFF, 1], [0, 0]), [0x7F, 1]); // ROD
                                                              // .vx form reads the scalar at SEW width.
    assert_eq!(
        run(vector_alu_word(0x08, 6, 1, 2, 1), 0, [0xFF, 0xFF], [0, 0]),
        [0x80, 0x80]
    );

    // vaadd.vv: -1 + 0 and 1 + 0.
    let vaadd = vector_alu_word(0x09, 2, 1, 2, 3);
    assert_eq!(run(vaadd, 0, [0xFF, 1], [0, 0]), [0, 1]);
    assert_eq!(run(vaadd, 1, [0xFF, 1], [0, 0]), [0, 0]);
    assert_eq!(run(vaadd, 2, [0xFF, 1], [0, 0]), [0xFF, 0]);
    assert_eq!(run(vaadd, 3, [0xFF, 1], [0, 0]), [0xFF, 1]);

    // vasubu.vv: 0 - 1 and 1 - 0.
    let vasubu = vector_alu_word(0x0A, 2, 1, 2, 3);
    assert_eq!(run(vasubu, 0, [0, 1], [1, 0]), [0, 1]);
    assert_eq!(run(vasubu, 1, [0, 1], [1, 0]), [0, 0]);
    assert_eq!(run(vasubu, 2, [0, 1], [1, 0]), [0xFF, 0]);
    assert_eq!(run(vasubu, 3, [0, 1], [1, 0]), [0xFF, 1]);

    // vasub.vv: -128 - 0 averages to -64 under every mode.
    let vasub = vector_alu_word(0x0B, 2, 1, 2, 3);
    assert_eq!(run(vasub, 0, [0x80, 1], [0, 0]), [0xC0, 1]);
    assert_eq!(run(vasub, 1, [0x80, 1], [0, 0]), [0xC0, 0]);
    assert_eq!(run(vasub, 2, [0x80, 1], [0, 0]), [0xC0, 0]);
    assert_eq!(run(vasub, 3, [0x80, 1], [0, 0]), [0xC0, 1]);
}

#[test]
fn test_vector_fixed_point_scaling_shifts() {
    let run = |raw: u32, vxrm: u64, values: [u64; 2], scalar_shift: u64| -> [u64; 2] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 2;
        cpu.csr_mut().vcsr = vxrm << 1;
        for (i, value) in values.iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
            cpu.vreg_write_elem(3, i as u64, 1, scalar_shift);
        }
        cpu.regs[1] = scalar_shift;
        cpu.exec(1).unwrap();
        [cpu.vreg_read_elem(11, 0, 1), cpu.vreg_read_elem(11, 1, 1)]
    };
    let vssrl_vx = vector_alu_word(0x2A, 4, 1, 2, 1);
    assert_eq!(run(vssrl_vx, 0, [3, 0xFB], 1), [2, 126]); // RNU
    assert_eq!(run(vssrl_vx, 1, [3, 0xFB], 1), [2, 126]); // RNE
    assert_eq!(run(vssrl_vx, 2, [3, 0xFB], 1), [1, 125]); // RDN
    assert_eq!(run(vssrl_vx, 3, [3, 0xFB], 1), [1, 125]); // ROD
                                                          // The shift is masked to log2(SEW): 9 acts as 1.
    assert_eq!(run(vssrl_vx, 0, [3, 0xFB], 9), [2, 126]);

    let vssra_vx = vector_alu_word(0x2B, 4, 1, 2, 1);
    assert_eq!(run(vssra_vx, 0, [3, 0xFB], 1), [2, 0xFE]); // RNU
    assert_eq!(run(vssra_vx, 1, [3, 0xFB], 1), [2, 0xFE]); // RNE
    assert_eq!(run(vssra_vx, 2, [3, 0xFB], 1), [1, 0xFD]); // RDN
    assert_eq!(run(vssra_vx, 3, [3, 0xFB], 1), [1, 0xFD]); // ROD

    // vv reads the shift from vs1; vi uses the zero-extended 5-bit field.
    let vssrl_vv = vector_alu_word(0x2A, 0, 1, 2, 3);
    assert_eq!(run(vssrl_vv, 0, [3, 0xFB], 1), [2, 126]);
    let vssrl_vi = vector_alu_word(0x2A, 3, 1, 2, 31);
    assert_eq!(run(vssrl_vi, 0, [0xFF, 0xFF], 0), [2, 2]); // shift 31 & 7
    assert_eq!(run(vssrl_vi, 2, [0xFF, 0xFF], 0), [1, 1]);
}

#[test]
fn test_vector_narrowing_shifts() {
    let run = |raw: u32, values: [u64; 2]| -> [u64; 2] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8 destination
        cpu.csr_mut().vl = 2;
        for (i, value) in values.iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 2, *value);
        }
        cpu.exec(1).unwrap();
        [cpu.vreg_read_elem(11, 0, 1), cpu.vreg_read_elem(11, 1, 1)]
    };
    // vnsrl/vnsra.vi shift 15: the logical/arithmetic difference only
    // shows once the shift exceeds the destination width.
    let vnsrl_vi = vector_alu_word(0x2C, 3, 1, 2, 15);
    assert_eq!(run(vnsrl_vi, [0x8000, 0x1234]), [1, 0]);
    let vnsra_vi = vector_alu_word(0x2D, 3, 1, 2, 15);
    assert_eq!(run(vnsra_vi, [0x8000, 0x1234]), [0xFF, 0]);

    // .vv and .vx shift sources.
    let mut cpu = vector_cpu(&[vector_alu_word(0x2C, 0, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 2, 0x8000);
    cpu.vreg_write_elem(2, 1, 2, 0x1234);
    cpu.vreg_write_elem(3, 0, 1, 15);
    cpu.vreg_write_elem(3, 1, 1, 15);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 1);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0);

    let mut cpu = vector_cpu(&[vector_alu_word(0x2D, 4, 1, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 15;
    cpu.vreg_write_elem(2, 0, 2, 0x8000);
    cpu.vreg_write_elem(2, 1, 2, 0x1234);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 1), 0xFF);
    assert_eq!(cpu.vreg_read_elem(11, 1, 1), 0);

    // vncvt.x.x.w is vnsrl.wx with vs1=0 (shift 0) at SEW=32.
    let mut cpu = vector_cpu(&[vector_alu_word(0x2C, 4, 1, 2, 0)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x10; // e32
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 8, 0xFFFF_FFFF_0000_0007);
    cpu.vreg_write_elem(2, 1, 8, 0x0000_0001_0000_0002);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 7);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 2);
}

#[test]
fn test_vector_narrowing_clip() {
    let run = |raw: u32, vxrm: u64, values: [u64; 2]| -> ([u64; 2], bool) {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8 destination
        cpu.csr_mut().vl = 2;
        cpu.csr_mut().vcsr = vxrm << 1;
        for (i, value) in values.iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 2, *value);
        }
        cpu.exec(1).unwrap();
        (
            [cpu.vreg_read_elem(11, 0, 1), cpu.vreg_read_elem(11, 1, 1)],
            cpu.csr().vcsr & 1 != 0,
        )
    };
    // vnclip.vi shift 0 saturates both directions and sets VXSAT.
    let vnclip_vi0 = vector_alu_word(0x2F, 3, 1, 2, 0);
    let (result, sat) = run(vnclip_vi0, 0, [0x1234, 0xEDCC]);
    assert_eq!(result, [0x7F, 0x80]);
    assert!(sat);
    let (result, sat) = run(vnclip_vi0, 0, [0x0010, 0x00F0]);
    assert_eq!(result, [0x10, 0x7F]);
    assert!(sat);

    // vnclip.vi shift 1: 255 rounds to 128 under RNU/RNE and saturates;
    // RDN/ROD stay at 127 without setting VXSAT.
    let vnclip_vi1 = vector_alu_word(0x2F, 3, 1, 2, 1);
    for (vxrm, expect, expect_sat) in [
        (0, [0x7F, 0x01], true),
        (1, [0x7F, 0x00], true),
        (2, [0x7F, 0x00], false),
        (3, [0x7F, 0x01], false),
    ] {
        let (result, sat) = run(vnclip_vi1, vxrm, [0x00FF, 0x0001]);
        assert_eq!(result, expect, "vxrm={vxrm}");
        assert_eq!(sat, expect_sat, "vxrm={vxrm}");
    }

    // vnclipu.vi shift 1: 511 rounds to 256 under RNU and saturates.
    let vnclipu_vi1 = vector_alu_word(0x2E, 3, 1, 2, 1);
    for (vxrm, want) in [(0, [0xFF, 0x01]), (2, [0xFF, 0x01])] {
        let (result, _) = run(vnclipu_vi1, vxrm, [0x01FF, 0x0002]);
        assert_eq!(result, want, "vxrm={vxrm}");
    }
    let (_, sat) = run(vnclipu_vi1, 0, [0x01FF, 0x0002]);
    assert!(sat);
    let (_, sat) = run(vnclipu_vi1, 2, [0x01FF, 0x0002]);
    assert!(!sat);
    let (result, sat) = run(vnclipu_vi1, 0, [0x1234, 0x0000]);
    assert_eq!(result, [0xFF, 0]);
    assert!(sat);
}

#[test]
fn test_vector_narrowing_reserved_forms() {
    // SEW=64 would read 128-bit sources; ELEN=64 forbids it.
    let raw = vector_alu_word(0x2C, 3, 1, 2, 0);
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x18; // e64
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));

    // e32/m8 would need EMUL=16 for the narrow source group.
    let mut cpu = vector_cpu(&[raw]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x13; // e32, m8
    cpu.csr_mut().vl = 0;
    cpu.exec(1).unwrap();
    assert_eq!(cpu.csr().mcause, 2);
    assert_eq!(cpu.csr().mtval, u64::from(raw));
}

#[test]
fn test_vector_vwmulsu() {
    // vwmulsu.vv: signed vs2 x unsigned vs1, widened to 2*SEW.
    let mut cpu = vector_cpu(&[vector_alu_word(0x3A, 2, 1, 2, 3)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0; // e8, m1
    cpu.csr_mut().vl = 2;
    cpu.vreg_write_elem(2, 0, 1, 0xFF); // -1
    cpu.vreg_write_elem(2, 1, 1, 0x80); // -128
    cpu.vreg_write_elem(3, 0, 1, 0xFF); // 255
    cpu.vreg_write_elem(3, 1, 1, 0x02);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 2), 0xFF01); // -255
    assert_eq!(cpu.vreg_read_elem(11, 1, 2), 0xFF00); // -256

    // .vx: the scalar is unsigned at SEW width.
    let mut cpu = vector_cpu(&[vector_alu_word(0x3A, 6, 1, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0xFF;
    cpu.vreg_write_elem(2, 0, 1, 0xFF);
    cpu.vreg_write_elem(2, 1, 1, 0x80);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 2), 0xFF01);
    assert_eq!(cpu.vreg_read_elem(11, 1, 2), 0x8080); // -32640
}

#[test]
fn test_vector_high_multiply() {
    let run = |raw: u32| -> [u64; 3] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 3;
        for (i, value) in [0xFFu64, 0x80, 0x12].iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
        }
        for (i, value) in [0xFFu64, 0x80, 0x34].iter().enumerate() {
            cpu.vreg_write_elem(3, i as u64, 1, *value);
        }
        cpu.exec(1).unwrap();
        [0, 1, 2].map(|i| cpu.vreg_read_elem(11, i, 1))
    };
    assert_eq!(run(vector_alu_word(0x24, 2, 1, 2, 3)), [0xFE, 0x40, 0x03]); // vmulhu
    assert_eq!(run(vector_alu_word(0x27, 2, 1, 2, 3)), [0x00, 0x40, 0x03]); // vmulh
    assert_eq!(run(vector_alu_word(0x26, 2, 1, 2, 3)), [0xFF, 0xC0, 0x03]); // vmulhsu

    // .vx forms with rs1 = 0xFF.
    let run_vx = |raw: u32| -> [u64; 3] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0;
        cpu.csr_mut().vl = 3;
        cpu.regs[1] = 0xFF;
        for (i, value) in [0xFFu64, 0x80, 0x12].iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
        }
        cpu.exec(1).unwrap();
        [0, 1, 2].map(|i| cpu.vreg_read_elem(11, i, 1))
    };
    assert_eq!(
        run_vx(vector_alu_word(0x24, 6, 1, 2, 1)),
        [0xFE, 0x7F, 0x11]
    );
    assert_eq!(
        run_vx(vector_alu_word(0x27, 6, 1, 2, 1)),
        [0x00, 0x00, 0xFF]
    );
    assert_eq!(
        run_vx(vector_alu_word(0x26, 6, 1, 2, 1)),
        [0xFF, 0x80, 0x11]
    );

    // SEW=64 uses a 128-bit intermediate product.
    let run64 = |raw: u32, a: u64, b: u64| -> u64 {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0x18; // e64, m1
        cpu.csr_mut().vl = 1;
        cpu.vreg_write_elem(2, 0, 8, a);
        cpu.vreg_write_elem(3, 0, 8, b);
        cpu.exec(1).unwrap();
        cpu.vreg_read_elem(11, 0, 8)
    };
    assert_eq!(
        run64(
            vector_alu_word(0x27, 2, 1, 2, 3),
            i64::MIN as u64,
            i64::MIN as u64
        ),
        1u64 << 62
    );
    assert_eq!(
        run64(vector_alu_word(0x24, 2, 1, 2, 3), u64::MAX, u64::MAX),
        u64::MAX - 1
    );
    assert_eq!(
        run64(vector_alu_word(0x26, 2, 1, 2, 3), u64::MAX, 2),
        u64::MAX
    );
}

#[test]
fn test_vector_integer_slide_one() {
    let run = |raw: u32| -> [u64; 4] {
        let mut cpu = vector_cpu(&[raw]);
        enable_vector(&mut cpu);
        cpu.csr_mut().vtype = 0; // e8, m1
        cpu.csr_mut().vl = 4;
        cpu.regs[1] = 9;
        for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
            cpu.vreg_write_elem(2, i as u64, 1, *value);
        }
        cpu.exec(1).unwrap();
        [0, 1, 2, 3].map(|i| cpu.vreg_read_elem(11, i, 1))
    };
    assert_eq!(
        run(vector_alu_word(0x0E, 6, 1, 2, 1)),
        [9, 1, 2, 3] // vslide1up.vx
    );
    assert_eq!(
        run(vector_alu_word(0x0F, 6, 1, 2, 1)),
        [2, 3, 4, 9] // vslide1down.vx
    );

    // The scalar is truncated to SEW (0x1FF -> 0xFF for e8), and e32
    // uses the low 32 bits.
    let mut cpu = vector_cpu(&[vector_alu_word(0x0F, 6, 1, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0;
    cpu.csr_mut().vl = 4;
    cpu.regs[1] = 0x1FF;
    for (i, value) in [1u64, 2, 3, 4].iter().enumerate() {
        cpu.vreg_write_elem(2, i as u64, 1, *value);
    }
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 3, 1), 0xFF);

    let mut cpu = vector_cpu(&[vector_alu_word(0x0E, 6, 1, 2, 1)]);
    enable_vector(&mut cpu);
    cpu.csr_mut().vtype = 0x10; // e32, m1
    cpu.csr_mut().vl = 2;
    cpu.regs[1] = 0x1_0000_0007;
    cpu.vreg_write_elem(2, 0, 4, 10);
    cpu.vreg_write_elem(2, 1, 4, 20);
    cpu.exec(1).unwrap();
    assert_eq!(cpu.vreg_read_elem(11, 0, 4), 7);
    assert_eq!(cpu.vreg_read_elem(11, 1, 4), 10);
}
