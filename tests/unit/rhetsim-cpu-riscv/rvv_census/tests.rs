use rhetsim_cpu_riscv::rvv_census::*;

fn alu(funct6: u32, funct3: u32, vm: u32, vs2: u32, vs1: u32) -> u32 {
    (funct6 << 26) | (vm << 25) | (vs2 << 20) | (vs1 << 15) | (funct3 << 12) | (1 << 7) | 0x57
}

fn mem(funct3: u32, mop: u32, vm: u32, field: u32, nf: u32, base: u32) -> u32 {
    (nf << 29) | (mop << 26) | (vm << 25) | (field << 20) | (base << 15) | (funct3 << 12) | 0x07
}

#[test]
fn operands_do_not_split_a_class() {
    assert_eq!(
        class_key(alu(0x00, 0, 1, 2, 3)),
        class_key(alu(0x00, 0, 1, 7, 9))
    );
    assert_eq!(
        class_key(mem(6, 2, 0, 2, 0, 5)),
        class_key(mem(6, 2, 0, 3, 0, 5))
    );
    assert_eq!(
        class_key(mem(6, 1, 0, 2, 0, 5)),
        class_key(mem(6, 1, 0, 3, 0, 5))
    );
    assert_eq!(
        class_key(alu(0x10, 6, 1, 8, 3)),
        class_key(alu(0x10, 6, 1, 8, 4))
    );
}

#[test]
fn selectors_and_lumops_are_kept() {
    assert_ne!(
        class_key(alu(0x14, 2, 1, 8, 17)),
        class_key(alu(0x14, 2, 1, 8, 16))
    );
    assert_ne!(
        class_key(alu(0x10, 2, 1, 8, 0)),
        class_key(alu(0x10, 2, 1, 8, 16))
    );
    assert_ne!(
        class_key(mem(6, 0, 0, 0x00, 0, 5)),
        class_key(mem(6, 0, 1, 0x08, 0, 5))
    );
    assert_ne!(
        class_key(mem(6, 0, 1, 0x08, 0, 5)),
        class_key(mem(6, 0, 1, 0x08, 1, 5))
    );
}

#[test]
fn fp_selectors_are_kept() {
    // vfcvt/vfwcvt/vfncvt (funct6 0x12) selectors must not collapse.
    assert_ne!(
        class_key(alu(0x12, 1, 1, 8, 0)),
        class_key(alu(0x12, 1, 1, 8, 12))
    );
    // vfsqrt (0), vfrec7 (4), vfrsqrt7 (5) and vfclass (16) differ.
    assert_ne!(
        class_key(alu(0x13, 1, 1, 8, 0)),
        class_key(alu(0x13, 1, 1, 8, 4))
    );
    assert_ne!(
        class_key(alu(0x13, 1, 1, 8, 4)),
        class_key(alu(0x13, 1, 1, 8, 5))
    );
    assert_ne!(
        class_key(alu(0x13, 1, 1, 8, 5)),
        class_key(alu(0x13, 1, 1, 8, 16))
    );
}
