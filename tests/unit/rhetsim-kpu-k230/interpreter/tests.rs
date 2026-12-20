use rhetsim_kit::bus::mem_bus::MemBus;
use rhetsim_kit::error::OmniError;
use rhetsim_kit::error::OmniResult;
use rhetsim_kit::mem::{MemAccessSize, MemAttrs, MemTarget};
use rhetsim_kit::security::SecurityWorld;
use rhetsim_kpu_k230::interpreter::*;
use rhetsim_kpu_k230_model_api::isa;
use std::sync::{Arc, RwLock};

const BASE: u32 = 0x1000;
const RAM_SIZE: usize = 0x3000;

struct TestRam {
    base: u64,
    data: RwLock<Vec<u8>>,
}

impl TestRam {
    fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            data: RwLock::new(vec![0u8; size]),
        }
    }
}

impl MemTarget for TestRam {
    fn target_id(&self) -> u32 {
        0
    }

    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.data.read().expect("test ram").len() as u64
    }

    fn read(&self, offset: u64, size: MemAccessSize) -> OmniResult<u64> {
        let data = self.data.read().expect("test ram");
        let start = offset as usize;
        let mut value = 0u64;
        for i in 0..size as usize {
            let byte = data
                .get(start + i)
                .copied()
                .ok_or(OmniError::AddressNotMapped(self.base + offset))?;
            value |= u64::from(byte) << (i * 8);
        }
        let mask = match size {
            MemAccessSize::U8 => 0xff,
            MemAccessSize::U16 => 0xffff,
            MemAccessSize::U32 => 0xffff_ffff,
            _ => u64::MAX,
        };
        Ok(value & mask)
    }

    fn write(&self, offset: u64, size: MemAccessSize, val: u64) -> OmniResult<()> {
        let mut data = self.data.write().expect("test ram");
        let start = offset as usize;
        for i in 0..size as usize {
            let byte = data
                .get_mut(start + i)
                .ok_or(OmniError::AddressNotMapped(self.base + offset))?;
            *byte = (val >> (i * 8)) as u8;
        }
        Ok(())
    }
}

/// Encode one instruction with the ISA table. Fields not given are zero
/// (the selector field falls back to the class selector).
fn encode(mnemonic: &str, fields: &[(&str, u32)]) -> Vec<u8> {
    isa::encode(mnemonic, fields).unwrap_or_else(|| panic!("no instruction {mnemonic}"))
}

struct Program {
    bytes: Vec<u8>,
}

impl Program {
    fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    fn at(&self) -> u32 {
        BASE + self.bytes.len() as u32
    }

    fn push(&mut self, mnemonic: &str, fields: &[(&str, u32)]) -> &mut Self {
        self.bytes.extend(encode(mnemonic, fields));
        self
    }

    /// 12-bit PC-relative offset from the next pushed instruction to
    /// `target`.
    fn branch_to(&self, target: u32) -> u32 {
        (target as i64 - self.at() as i64) as u32 & 0xfff
    }
}

fn with_vm_data(
    program: &Program,
    data: &[(u32, Vec<u8>)],
    max_steps: u64,
    check: impl FnOnce(&mut Interpreter<'_>, &MemBus, Result<Stop, Fault>),
) {
    let mut bus = MemBus::new("vm-test");
    let ram = Arc::new(TestRam::new(u64::from(BASE), RAM_SIZE));
    bus.map(ram, u64::from(BASE), MemAttrs::rw(), None)
        .expect("map test ram");
    bus.write_bytes(u64::from(BASE), &program.bytes, 2, SecurityWorld::Normal)
        .expect("program image");
    for (addr, bytes) in data {
        bus.write_bytes(u64::from(*addr), bytes, 2, SecurityWorld::Normal)
            .expect("test data");
    }
    let mut vm = Interpreter::new(&bus, 2, SecurityWorld::Normal);
    let result = vm.run(BASE, BASE + program.bytes.len() as u32 - 1, max_steps);
    check(&mut vm, &bus, result);
}

fn with_vm(
    program: &Program,
    max_steps: u64,
    check: impl FnOnce(&mut Interpreter<'_>, &MemBus, Result<Stop, Fault>),
) {
    with_vm_data(program, &[], max_steps, check);
}

fn with_vm_l2(
    program: &Program,
    l2: &[(u32, Vec<u8>)],
    max_steps: u64,
    check: impl FnOnce(&mut Interpreter<'_>, Result<Stop, Fault>),
) {
    with_vm_l2_data(program, l2, &[], max_steps, |vm, _, result| {
        check(vm, result)
    });
}

fn with_vm_l2_data(
    program: &Program,
    l2: &[(u32, Vec<u8>)],
    data: &[(u32, Vec<u8>)],
    max_steps: u64,
    check: impl FnOnce(&mut Interpreter<'_>, &MemBus, Result<Stop, Fault>),
) {
    let mut bus = MemBus::new("vm-test");
    let ram = Arc::new(TestRam::new(u64::from(BASE), RAM_SIZE));
    bus.map(ram, u64::from(BASE), MemAttrs::rw(), None)
        .expect("map test ram");
    bus.write_bytes(u64::from(BASE), &program.bytes, 2, SecurityWorld::Normal)
        .expect("program image");
    for (addr, bytes) in data {
        bus.write_bytes(u64::from(*addr), bytes, 2, SecurityWorld::Normal)
            .expect("test data");
    }
    let mut vm = Interpreter::new(&bus, 2, SecurityWorld::Normal);
    for (addr, bytes) in l2 {
        vm.l2_write(*addr, bytes).expect("l2 image");
    }
    let result = vm.run(BASE, BASE + program.bytes.len() as u32 - 1, max_steps);
    check(&mut vm, &bus, result);
}

fn expect_end(result: &Result<Stop, Fault>) {
    match result {
        Ok(Stop::End { .. }) => {}
        other => panic!("expected END, got {other:?}"),
    }
}

#[test]
fn scalar_alu_and_upper_immediates() {
    let mut program = Program::new();
    program
        .push("ADDI", &[("rd", 1), ("rs", 0), ("imm", 16)])
        .push("LUI", &[("rd", 2), ("imm", 2)])
        .push("AUIPC", &[("rd", 3), ("imm", 0)])
        .push("ADD", &[("rd", 4), ("rs1", 1), ("rs2", 2)])
        .push("ADDI", &[("rd", 5), ("rs", 0), ("imm", 0xffc)])
        .push("SUB", &[("rd", 6), ("rs1", 5), ("rs2", 1)])
        .push("MUL", &[("rd", 7), ("rs1", 1), ("rs2", 2)])
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |vm, _, result| {
        expect_end(&result);
        assert_eq!(vm.gpr(1), 16);
        assert_eq!(vm.gpr(2), 0x2000);
        assert_eq!(vm.gpr(3), BASE + 8);
        assert_eq!(vm.gpr(4), 0x2010);
        assert_eq!(vm.gpr(5), 0xffff_fffc);
        assert_eq!(vm.gpr(6), 0xffff_ffec);
        assert_eq!(vm.gpr(7), 0x2_0000);
        assert_eq!(vm.gpr(0), 0, "x0 stays zero");
    });
}

#[test]
fn div_rem_signed_and_unsigned() {
    let mut program = Program::new();
    program
        .push("ADDI", &[("rd", 1), ("rs", 0), ("imm", 0xff9)])
        .push("ADDI", &[("rd", 2), ("rs", 0), ("imm", 2)])
        .push("DIV", &[("rd", 3), ("rs1", 1), ("rs2", 2)])
        .push("REM", &[("rd", 4), ("rs1", 1), ("rs2", 2)])
        .push("DIVU", &[("rd", 5), ("rs1", 1), ("rs2", 2)])
        .push("REMU", &[("rd", 6), ("rs1", 1), ("rs2", 2)])
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |vm, _, result| {
        expect_end(&result);
        assert_eq!(vm.gpr(1), 0xffff_fff9);
        assert_eq!(vm.gpr(3), (-3i32) as u32);
        assert_eq!(vm.gpr(4), (-1i32) as u32);
        assert_eq!(vm.gpr(5), 0x7fff_fffc);
        assert_eq!(vm.gpr(6), 1);
    });
}

#[test]
fn load_store_widths_and_sign_extension() {
    let mut program = Program::new();
    program
        .push("LUI", &[("rd", 1), ("imm", 2)])
        .push("ADDI", &[("rd", 2), ("rs", 0), ("imm", 0xfff)])
        .push("SW", &[("rd", 2), ("rs", 1), ("offset", 0)])
        .push("LB", &[("rd", 3), ("rs", 1), ("offset", 0)])
        .push("LBU", &[("rd", 4), ("rs", 1), ("offset", 0)])
        .push("LH", &[("rd", 5), ("rs", 1), ("offset", 0)])
        .push("LHU", &[("rd", 6), ("rs", 1), ("offset", 0)])
        .push("LW", &[("rd", 7), ("rs", 1), ("offset", 0)])
        .push("SB", &[("rd", 2), ("rs", 1), ("offset", 4)])
        .push("LB", &[("rd", 8), ("rs", 1), ("offset", 4)])
        .push("LBU", &[("rd", 9), ("rs", 1), ("offset", 4)])
        .push("SH", &[("rd", 2), ("rs", 1), ("offset", 6)])
        .push("LH", &[("rd", 10), ("rs", 1), ("offset", 6)])
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |vm, _, result| {
        expect_end(&result);
        // LUI x1, 2 -> 0x2000 (bank 0 offset 0x2000).
        assert_eq!(vm.gpr(1), 0x2000);
        assert_eq!(vm.gpr(3), 0xffff_ffff);
        assert_eq!(vm.gpr(4), 0xff);
        assert_eq!(vm.gpr(5), 0xffff_ffff);
        assert_eq!(vm.gpr(6), 0xffff);
        assert_eq!(vm.gpr(7), 0xffff_ffff);
        assert_eq!(vm.gpr(8), 0xffff_ffff);
        assert_eq!(vm.gpr(9), 0xff);
        assert_eq!(vm.gpr(10), 0xffff_ffff);
        assert_eq!(vm.l2_read(0x2004, 1).expect("byte"), [0xff]);
        assert_eq!(vm.l2_read(0x2006, 2).expect("half"), [0xff, 0xff]);
    });
}

#[test]
fn branch_loop_and_unsigned_compares() {
    let mut program = Program::new();
    // ADDI x10, x0, 3
    program.push("ADDI", &[("rd", 10), ("rs", 0), ("imm", 3)]);
    // loop: ADDI x10, x10, -1
    let loop_pc = program.at();
    program.push("ADDI", &[("rd", 10), ("rs", 10), ("imm", 0xfff)]);
    let offset = program.branch_to(loop_pc);
    program.push("BNE", &[("rs1", 10), ("rs2", 0), ("offset", offset)]);
    program.push("END", &[("rs", 0)]);
    with_vm(&program, 100, |vm, _, result| {
        expect_end(&result);
        assert_eq!(vm.gpr(10), 0);
    });
}

#[test]
fn signed_and_unsigned_branches() {
    let mut program = Program::new();
    program
        .push("ADDI", &[("rd", 1), ("rs", 0), ("imm", 0xfff)])
        .push("ADDI", &[("rd", 2), ("rs", 0), ("imm", 1)]);
    // BLT x1, x2, +8 -> taken for -1 < 1 (skip the body to BGEU)
    let blt_target = program.at() + 8;
    let offset = program.branch_to(blt_target);
    program
        .push("BLT", &[("rs1", 1), ("rs2", 2), ("offset", offset)])
        .push("ADDI", &[("rd", 3), ("rs", 0), ("imm", 1)]);
    // BGEU x1, x2, +8 -> taken for 0xffffffff >= 1 (skip the body to END)
    let bgeu_target = program.at() + 8;
    let offset = program.branch_to(bgeu_target);
    program
        .push("BGEU", &[("rs1", 1), ("rs2", 2), ("offset", offset)])
        .push("ADDI", &[("rd", 4), ("rs", 0), ("imm", 1)])
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |vm, _, result| {
        expect_end(&result);
        assert_eq!(vm.gpr(3), 0, "BLT must skip the body");
        assert_eq!(vm.gpr(4), 0, "BGEU must skip the body");
    });
}

#[test]
fn jal_and_jalr_link_and_jump() {
    let mut program = Program::new();
    // JAL x1, +12 -> 0x100c
    let target = program.at() + 12;
    let offset = program.branch_to(target);
    program
        .push("JAL", &[("rd", 1), ("offset", offset)])
        .push("ADDI", &[("rd", 2), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 5), ("rs", 0), ("imm", 2)])
        .push("LUI", &[("rd", 8), ("imm", 1)])
        .push("ADDI", &[("rd", 8), ("rs", 8), ("imm", 0x1c)])
        .push("JALR", &[("rd", 9), ("rs", 8), ("offset", 0)])
        .push("ADDI", &[("rd", 10), ("rs", 0), ("imm", 3)])
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |vm, _, result| {
        expect_end(&result);
        assert_eq!(vm.gpr(1), BASE + 4, "JAL links pc + 4");
        assert_eq!(vm.gpr(2), 0);
        assert_eq!(vm.gpr(5), 0);
        assert_eq!(vm.gpr(8), BASE + 0x1c);
        assert_eq!(vm.gpr(9), BASE + 0x18, "JALR links pc + 4");
        assert_eq!(vm.gpr(10), 0, "JALR must skip the body");
    });
}

#[test]
fn divide_by_zero_faults_instead_of_panicking() {
    let mut program = Program::new();
    program
        .push("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)])
        .push("DIVU", &[("rd", 2), ("rs1", 1), ("rs2", 0)])
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |_, _, result| match result {
        Err(Fault::DivideByZero { mnemonic, .. }) => assert_eq!(mnemonic, "DIVU"),
        other => panic!("expected DivideByZero, got {other:?}"),
    });
}

#[test]
fn shape_mmu_ccr_and_pc_width() {
    let mut program = Program::new();
    program
        .push("ADDI", &[("rd", 1), ("rs", 0), ("imm", 2)])
        .push("ADDI", &[("rd", 2), ("rs", 0), ("imm", 3)])
        .push("ADDI", &[("rd", 3), ("rs", 0), ("imm", 4)])
        .push("ADDI", &[("rd", 4), ("rs", 0), ("imm", 5)])
        .push(
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 2), ("rh", 3), ("rw", 4), ("rss", 1)],
        )
        .push(
            "SS_PACK_STRIDE",
            &[("rn", 1), ("rc", 2), ("rh", 3), ("rss", 2)],
        )
        .push("MMU_CONF", &[("rstart", 1), ("rdepth", 2), ("mmu_id", 3)])
        .push("ADDI", &[("rd", 5), ("rs", 0), ("imm", 0x123)])
        .push("MMU_SETID", &[("rd", 5), ("mmu_id", 7)])
        .push("CCR_DECL", &[("rnum", 1)])
        .push("CCR_SET", &[("ccr", 3), ("value", 9)])
        .push("CCR_CLR", &[("ccr", 3)])
        .push("FENCE", &[])
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |vm, _, result| {
        expect_end(&result);
        assert_eq!(vm.shape(1), (2u64 << 48) | (3 << 32) | (4 << 16) | 5);
        assert_eq!(vm.shape(2), (2u64 << 32) | (3 << 16) | 4);
        assert_eq!(vm.mmu(3), MmuItem { start: 2, depth: 3 });
        assert_eq!(vm.gpr(5), 0x7000_0123);
        assert_eq!(vm.ccr_count(), 2);
        assert_eq!(vm.ccr(3), 8);
    });
}

#[test]
fn mfu_act1_quantizes_with_per_channel_linefit() {
    let mut program = Program::new();
    program
        .push("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 2), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 3), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 8), ("rs", 0), ("imm", 4)])
        .push(
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 2), ("rh", 3), ("rw", 8), ("rss", 1)],
        )
        .push("ADDI", &[("rd", 7), ("rs", 0), ("imm", 4)])
        .push("LUI", &[("rd", 4), ("imm", 0x10004)])
        .push("LUI", &[("rd", 5), ("imm", 0x10000)])
        .push("LUI", &[("rd", 6), ("imm", 0x60000)])
        .push(
            "MFU_ACT1_CONF_STRIDE",
            &[("rstride_s1", 0), ("rstride_s2", 0), ("rstride_d1", 0)],
        )
        .push(
            "MFU_ACT1_CONF_SRC1",
            &[
                ("rslice", 7),
                ("rright_repeats", 1),
                ("rslice_repeats", 1),
                ("sid", 0),
                ("slice_loc", 1),
            ],
        )
        .push(
            "MFU_ACT1_CONF_SRC2",
            &[
                ("rleft_repeats", 1),
                ("rshape", 1),
                ("sid", 0),
                ("source_type", 0),
            ],
        )
        .push("MFU_ACT1_CONF_DEST", &[("rlen", 7), ("rshape", 1)])
        .push(
            "MFU_ACT1_CONF_DEQ",
            &[
                ("rscale", 0),
                ("rbias", 0),
                ("quant_type", 0),
                ("sid", 0),
                ("rshift_bits", 0),
            ],
        )
        .push(
            "MFU_ACT1_CONF_DEQ",
            &[
                ("rscale", 0),
                ("rbias", 0),
                ("quant_type", 0),
                ("sid", 1),
                ("rshift_bits", 0),
            ],
        )
        .push(
            "MFU_ACT1_CONF_QUANT",
            &[("quant_type", 1), ("rshift_bits", 0)],
        )
        .push(
            "MFU_ACT1_CONF",
            &[("funct4", 0), ("is_by_channel", 1), ("is_16_segments", 0)],
        )
        .push(
            "MFU_ACT1_COMPUTE",
            &[
                ("raddr_d1", 4),
                ("raddr_s1", 5),
                ("raddr_s2", 0),
                ("raddr_arg", 6),
            ],
        )
        .push("END", &[("rs", 0)]);

    let input: [f32; 4] = [0.0, 0.5, 1.0, -0.5];
    let input_bytes: Vec<u8> = input
        .iter()
        .flat_map(|v| f32_to_f16(*v).to_le_bytes())
        .collect();
    let arg: Vec<u8> = [0.0f32, 255.0, 255.0, 0.0, 0.0, 0.0, 255.0]
        .iter()
        .flat_map(|v| f32_to_f16(*v).to_le_bytes())
        .collect();
    let l2 = vec![(0x1000_0000u32, input_bytes), (0x6000_0000u32, arg)];
    with_vm_l2(&program, &l2, 100, |vm, result| {
        expect_end(&result);
        assert_eq!(vm.l2_read(0x1000_4000, 4).expect("out"), [0, 128, 255, 0]);
    });
}

fn pack_shape(n: u64, c: u64, h: u64, w: u64) -> u64 {
    (n << 48) | (c << 32) | (h << 16) | w
}

#[test]
fn split_conv_uses_per_row_shifts_and_psum() {
    let bus = MemBus::new("vm-test");
    let mut vm = Interpreter::new(&bus, 2, SecurityWorld::Normal);
    // One input channel with a 3x3 i16 tile (low byte 5, high byte 2).
    let value: i16 = 5 | (2 << 8);
    let mut input = Vec::new();
    for _ in 0..9 {
        input.extend_from_slice(&value.to_le_bytes());
    }
    vm.l2_write(0x2000_0000, &input).expect("input");
    // Nine 24-byte weight rows with a single unit weight per row.
    let mut weights = vec![0u8; 9 * 24];
    for row in 0..9 {
        weights[row * 24] = 1;
    }
    vm.l2_write(0x3000_0000, &weights).expect("weights");
    vm.l2_write(0x5000_0000, &[0]).expect("zero point");
    let act0: Vec<u8> = [1.0f32, 1.0, 0.0, 0.0, 0.0, 255.0, 0.0]
        .iter()
        .flat_map(|v| f32_to_f16(*v).to_le_bytes())
        .collect();
    vm.l2_write(0x4000_0000, &act0).expect("act0 params");
    let cfg = ConvState {
        if_addr: 0x2000_0000,
        if_shape: pack_shape(1, 1, 3, 3),
        if_datatype: 2,
        if_offset: 0,
        if_quant: 1,
        weights_addr: 0x3000_0000,
        bias_addr: 0x5000_0000,
        kernel_h: 3,
        kernel_w: 3,
        stride_w: 1,
        stride_h: 1,
        padded_h: 3,
        padded_w: 3,
        out_channels: 1,
        out_shape: pack_shape(1, 1, 1, 1),
        act0_addr: 0x4000_0000,
        act0_shift: 4,
        act0_datatype: 2,
        act0_target: 1,
        store_addr: 0x1000_1000,
        store_datatype: 1,
        dest_target: 0,
        weight_group: 1,
        ..Default::default()
    };
    // Each kernel row sums 3 * 5 = 15 and is shifted right by four
    // separately, so the psum is 0 (a total shift would give 2).
    vm.conv_compute(cfg, 2).expect("first pass");
    assert_eq!(vm.psum(), &[0]);
    // The second pass accumulates the high byte plane (3 * 2 * 16 per
    // row) and applies ACT0 with a shift of four: 288 / 16 = 18.
    let cfg = ConvState {
        dest_target: 1,
        load_psum: true,
        if_offset: 0x200,
        if_quant: 2,
        ..cfg
    };
    vm.conv_compute(cfg, 1).expect("second pass");
    let out = vm.l2_read(0x1000_1000, 2).expect("output");
    assert_eq!(
        u16::from_le_bytes([out[0], out[1]]),
        f32_to_f16(18.0),
        "ACT0 output"
    );
}

#[test]
fn conv_and_pdp_pipeline_math() {
    let bus = MemBus::new("vm-test");
    let mut vm = Interpreter::new(&bus, 2, SecurityWorld::Normal);
    vm.l2_write(0x1000_0000, &[1, 2, 3, 4]).expect("input");
    vm.l2_write(0x2000_0000, &[2]).expect("weight");
    vm.l2_write(0x5000_0000, &[0]).expect("zero point");
    let act0: Vec<u8> = [1.0f32, 1.0, 0.0, 0.0, 0.0, 255.0, 0.0]
        .iter()
        .flat_map(|v| f32_to_f16(*v).to_le_bytes())
        .collect();
    vm.l2_write(0x3000_0000, &act0).expect("act0 params");
    let cfg = ConvState {
        if_addr: 0x1000_0000,
        if_shape: pack_shape(1, 1, 2, 2),
        weights_addr: 0x2000_0000,
        bias_addr: 0x5000_0000,
        kernel_h: 1,
        kernel_w: 1,
        stride_w: 1,
        stride_h: 1,
        padded_h: 2,
        padded_w: 2,
        out_channels: 1,
        out_shape: pack_shape(1, 1, 2, 2),
        act0_addr: 0x3000_0000,
        act0_shift: 0,
        act0_datatype: 0,
        act0_target: 1,
        store_addr: 0x1000_1000,
        store_datatype: 0,
        dest_target: 1,
        weight_group: 1,
        ..Default::default()
    };
    vm.conv_compute(cfg, 0).expect("conv");
    assert_eq!(vm.l2_read(0x1000_1000, 4).expect("conv out"), [2, 4, 6, 8]);

    vm.psum = (1..=16i32).collect();
    let pdp_act0: Vec<u8> = [1.0f32, 1.0, 0.0, 0.0, 0.0, 255.0, 0.0]
        .iter()
        .flat_map(|v| f32_to_f16(*v).to_le_bytes())
        .collect();
    vm.l2_write(0x4000_0000, &pdp_act0)
        .expect("pool act0 params");
    let pdp = PdpState {
        kernel_h: 2,
        kernel_w: 2,
        stride_w: 2,
        stride_h: 2,
        in_shape: pack_shape(1, 1, 4, 4),
        out_shape: pack_shape(1, 1, 2, 2),
        params_addr: 0x4000_0000,
        shift: 0,
        mode: 2,
        store_addr: 0x1000_2000,
        act0_datatype: 0,
        ..Default::default()
    };
    vm.pdp_compute(pdp).expect("pool");
    assert_eq!(
        vm.l2_read(0x1000_2000, 4).expect("pool out"),
        [6, 8, 14, 16]
    );
}

#[test]
fn compute_instructions_fault_as_unsupported() {
    let mut program = Program::new();
    // Mode 1 (a non-conv PU mode) is not modeled.
    program.push("PU_COMPUTE_CONF", &[("mode", 1)]);
    program.push("PU_COMPUTE", &[("tcu_id", 0)]);
    with_vm(&program, 100, |_, _, result| match result {
        Err(Fault::Unsupported { mnemonic, .. }) => {
            assert!(mnemonic.starts_with("PU_COMPUTE"), "{mnemonic}")
        }
        other => panic!("expected Unsupported, got {other:?}"),
    });
}

#[test]
fn pc_out_of_range_and_step_limit() {
    // Program without END: fall off the end.
    let mut program = Program::new();
    program.push("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)]);
    with_vm(&program, 100, |_, _, result| match result {
        Ok(Stop::PcOutOfRange { .. }) => {}
        other => panic!("expected PcOutOfRange, got {other:?}"),
    });

    // Infinite loop hits the step limit.
    let mut program = Program::new();
    let loop_pc = program.at();
    program.push("ADDI", &[("rd", 1), ("rs", 1), ("imm", 1)]);
    let offset = program.branch_to(loop_pc);
    program.push("BEQ", &[("rs1", 0), ("rs2", 0), ("offset", offset)]);
    with_vm(&program, 50, |_, _, result| match result {
        Ok(Stop::StepLimit { steps, .. }) => assert_eq!(steps, 50),
        other => panic!("expected StepLimit, got {other:?}"),
    });
}

#[test]
fn float16_conversions_match_ieee() {
    let cases: &[(f32, u16)] = &[
        (0.0, 0x0000),
        (-0.0, 0x8000),
        (1.0, 0x3c00),
        (-2.0, 0xc000),
        (65504.0, 0x7bff),
        (65520.0, 0x7c00),
        (2f32.powi(-24), 0x0001),
        (2f32.powi(-25), 0x0000),
        (3.0 * 2f32.powi(-25), 0x0002),
        (1.0 + 2f32.powi(-10), 0x3c01),
        (1.0 + 2f32.powi(-11), 0x3c00),
        (1e-8, 0x0000),
        (f32::from_bits(0x4049_0fd0), 0x4248),
        (-0.1, 0xae66),
        (f32::INFINITY, 0x7c00),
        (f32::NEG_INFINITY, 0xfc00),
    ];
    for (value, bits) in cases {
        assert_eq!(f32_to_f16(*value), *bits, "f32 {value} -> f16");
    }
    assert_eq!(f32_to_f16(f32::NAN), 0x7e00);
    assert_eq!(f32_to_f16(-f32::NAN), 0xfe00);
    assert_eq!(f16_to_f32(0x3c00), 1.0);
    assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24));
    assert_eq!(f16_to_f32(0x7bff), 65504.0);
    assert_eq!(f16_to_f32(0xfc00), f32::NEG_INFINITY);
    assert!(f16_to_f32(0x7e00).is_nan());
}

fn l2_program(l2_datatype: u32, ddr_datatype: u32, ddr_store: u32, w: u32) -> Program {
    let mut program = Program::new();
    program
        .push("LUI", &[("rd", 1), ("imm", 0x10000)])
        .push("LUI", &[("rd", 2), ("imm", 2)])
        .push("ADDI", &[("rd", 3), ("rs", 0), ("imm", w)])
        .push("ADDI", &[("rd", 4), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 5), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 6), ("rs", 0), ("imm", 1)])
        .push(
            "SS_PACK_SHAPE",
            &[("rn", 4), ("rc", 5), ("rh", 6), ("rw", 3), ("rss", 1)],
        )
        .push(
            "L2_LOAD_CONF",
            &[
                ("rstride_d", 0),
                ("rstride_s", 0),
                ("l2_datatype", l2_datatype),
                ("ddr_datatype", ddr_datatype),
            ],
        )
        .push("L2_LOAD", &[("raddr_d", 1), ("raddr_s", 2), ("rshape", 1)])
        .push("LUI", &[("rd", 7), ("imm", ddr_store >> 12)])
        .push("ADDI", &[("rd", 7), ("rs", 7), ("imm", ddr_store & 0xfff)])
        .push(
            "L2_STORE_CONF",
            &[
                ("rstride_d", 0),
                ("rstride_s", 0),
                ("l2_datatype", l2_datatype),
                ("ddr_datatype", ddr_datatype),
            ],
        )
        .push("L2_STORE", &[("raddr_d", 7), ("raddr_s", 1), ("rshape", 1)])
        .push("END", &[("rs", 0)]);
    program
}

#[test]
fn l2_load_store_raw_bytes() {
    let payload: Vec<u8> = (0..16u8).collect();
    let program = l2_program(0, 0, 0x2100, 16);
    let data = vec![(0x2000u32, payload.clone())];
    with_vm_data(&program, &data, 100, |vm, bus, result| {
        expect_end(&result);
        assert_eq!(vm.l2_read(0x1000_0000, 16).expect("l2"), payload.as_slice());
        let out = bus
            .read_bytes(0x2100, 16, 2, SecurityWorld::Normal)
            .expect("ddr");
        assert_eq!(out, payload);
    });
}

#[test]
fn l2_load_store_convert_f32_f16() {
    let values: [f32; 4] = [1.0, -2.5, 0.25, 65504.0];
    let mut bytes = Vec::new();
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let program = l2_program(1, 2, 0x2200, 4);
    let data = vec![(0x2000u32, bytes)];
    with_vm_data(&program, &data, 100, |vm, bus, result| {
        expect_end(&result);
        let expected: Vec<u8> = values
            .iter()
            .flat_map(|v| f32_to_f16(*v).to_le_bytes())
            .collect();
        assert_eq!(
            vm.l2_read(0x1000_0000, expected.len()).expect("l2"),
            expected.as_slice()
        );
        let out = bus
            .read_bytes(0x2200, expected.len() * 2, 2, SecurityWorld::Normal)
            .expect("ddr");
        for (i, value) in values.iter().enumerate() {
            let got =
                f32::from_le_bytes([out[i * 4], out[i * 4 + 1], out[i * 4 + 2], out[i * 4 + 3]]);
            assert_eq!(got, f16_to_f32(f32_to_f16(*value)));
        }
    });
}

#[test]
fn l2_load_uses_cumulative_channel_stride() {
    // Shape (1,2,1,4) with the packed stride registers (rn=2, rc=1,
    // rh=4): the vendor derives channel stride = rc*rh = 4 elements, so
    // the copy is the flat 8-element tensor. Treating the packed fields
    // as direct strides would overlap the two channels.
    let mut program = Program::new();
    program
        .push("LUI", &[("rd", 1), ("imm", 0x10000)])
        .push("LUI", &[("rd", 2), ("imm", 2)])
        .push("ADDI", &[("rd", 3), ("rs", 0), ("imm", 4)])
        .push("ADDI", &[("rd", 4), ("rs", 0), ("imm", 2)])
        .push("ADDI", &[("rd", 5), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 6), ("rs", 0), ("imm", 4)])
        .push("ADDI", &[("rd", 7), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 8), ("rs", 0), ("imm", 1)])
        .push(
            "SS_PACK_STRIDE",
            &[("rn", 4), ("rc", 5), ("rh", 6), ("rss", 0)],
        )
        .push(
            "SS_PACK_STRIDE",
            &[("rn", 4), ("rc", 5), ("rh", 6), ("rss", 1)],
        )
        .push(
            "SS_PACK_SHAPE",
            &[("rn", 7), ("rc", 4), ("rh", 8), ("rw", 3), ("rss", 1)],
        )
        .push(
            "L2_LOAD_CONF",
            &[
                ("rstride_d", 1),
                ("rstride_s", 0),
                ("l2_datatype", 1),
                ("ddr_datatype", 2),
            ],
        )
        .push("L2_LOAD", &[("raddr_d", 1), ("raddr_s", 2), ("rshape", 1)])
        .push("END", &[("rs", 0)]);
    let values: [f32; 8] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let mut bytes = Vec::new();
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    with_vm_data(&program, &[(0x2000, bytes)], 100, |vm, _, result| {
        expect_end(&result);
        let expected: Vec<u8> = values
            .iter()
            .flat_map(|v| f32_to_f16(*v).to_le_bytes())
            .collect();
        assert_eq!(
            vm.l2_read(0x1000_0000, expected.len()).expect("l2"),
            expected.as_slice()
        );
    });
}

#[test]
fn l2_load_w_keeps_untouched_row_bytes() {
    // rvalid_c_num=0 packs one element per 24-byte row; the two loaded
    // fp16 values land at byte offsets 0 and 48 while the pre-existing
    // bytes between the rows must survive.
    let mut program = Program::new();
    program
        .push("LUI", &[("rd", 1), ("imm", 0x10000)])
        .push("LUI", &[("rd", 2), ("imm", 2)])
        .push("ADDI", &[("rd", 4), ("rs", 0), ("imm", 2)])
        .push(
            "L2_LOAD_W_CONF",
            &[
                ("rlen_compressed", 4),
                ("rlen_decompressed", 4),
                ("l2_datatype", 1),
                ("ddr_datatype", 1),
                ("enable_decompress", 0),
            ],
        )
        .push(
            "L2_LOAD_W",
            &[("raddr_d", 1), ("raddr_s", 2), ("rvalid_c_num", 0)],
        )
        .push("END", &[("rs", 0)]);
    let source: Vec<u8> = [0x3c00u16, 0x4000]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let seed = vec![0xaau8; 64];
    with_vm_l2_data(
        &program,
        &[(0x1000_0000u32, seed)],
        &[(0x2000u32, source)],
        100,
        |vm, _bus, result| {
            expect_end(&result);
            let out = vm.l2_read(0x1000_0000, 64).expect("l2");
            assert_eq!(&out[0..2], &[0x00, 0x3c]);
            assert!(out[2..48].iter().all(|b| *b == 0xaa));
            assert_eq!(&out[48..50], &[0x00, 0x40]);
            assert!(out[50..].iter().all(|b| *b == 0xaa));
        },
    );
}

#[test]
fn mfu_replicates_and_stores_i16() {
    // Source (1,1,1,2) expanded to (1,1,2,4) with rright_repeats=2 and
    // rslice_repeats=2, then a linefit with slope 2 stored as i16.
    let mut program = Program::new();
    program
        .push("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 2), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 3), ("rs", 0), ("imm", 1)])
        .push("ADDI", &[("rd", 9), ("rs", 0), ("imm", 2)])
        .push("ADDI", &[("rd", 10), ("rs", 0), ("imm", 2)])
        .push("ADDI", &[("rd", 11), ("rs", 0), ("imm", 4)])
        .push("ADDI", &[("rd", 12), ("rs", 0), ("imm", 2)])
        .push("ADDI", &[("rd", 13), ("rs", 0), ("imm", 8)])
        .push(
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 2), ("rh", 3), ("rw", 10), ("rss", 1)],
        )
        .push(
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 2), ("rh", 12), ("rw", 11), ("rss", 2)],
        )
        .push("LUI", &[("rd", 4), ("imm", 0x10004)])
        .push("LUI", &[("rd", 5), ("imm", 0x10000)])
        .push("LUI", &[("rd", 6), ("imm", 0x60000)])
        .push(
            "MFU_ACT1_CONF_STRIDE",
            &[("rstride_s1", 0), ("rstride_s2", 0), ("rstride_d1", 0)],
        )
        .push(
            "MFU_ACT1_CONF_SRC1",
            &[
                ("rslice", 10),
                ("rright_repeats", 9),
                ("rslice_repeats", 9),
                ("sid", 0),
                ("slice_loc", 1),
            ],
        )
        .push(
            "MFU_ACT1_CONF_SRC2",
            &[
                ("rleft_repeats", 1),
                ("rshape", 1),
                ("sid", 0),
                ("source_type", 0),
            ],
        )
        .push("MFU_ACT1_CONF_DEST", &[("rlen", 13), ("rshape", 2)])
        .push(
            "MFU_ACT1_CONF_DEQ",
            &[
                ("rscale", 0),
                ("rbias", 0),
                ("quant_type", 0),
                ("sid", 0),
                ("rshift_bits", 0),
            ],
        )
        .push(
            "MFU_ACT1_CONF_DEQ",
            &[
                ("rscale", 0),
                ("rbias", 0),
                ("quant_type", 0),
                ("sid", 1),
                ("rshift_bits", 0),
            ],
        )
        .push(
            "MFU_ACT1_CONF_QUANT",
            &[("quant_type", 3), ("rshift_bits", 0)],
        )
        .push(
            "MFU_ACT1_CONF",
            &[("funct4", 0), ("is_by_channel", 1), ("is_16_segments", 0)],
        )
        .push(
            "MFU_ACT1_COMPUTE",
            &[
                ("raddr_d1", 4),
                ("raddr_s1", 5),
                ("raddr_s2", 0),
                ("raddr_arg", 6),
            ],
        )
        .push("END", &[("rs", 0)]);
    let input: Vec<u8> = [0.5f32, 1.0]
        .iter()
        .flat_map(|v| f32_to_f16(*v).to_le_bytes())
        .collect();
    let arg: Vec<u8> = [0.0f32, 0.0, 2.0, 0.0, 0.0, -2047.0, 2047.0]
        .iter()
        .flat_map(|v| f32_to_f16(*v).to_le_bytes())
        .collect();
    let l2 = vec![(0x1000_0000u32, input), (0x6000_0000u32, arg)];
    with_vm_l2(&program, &l2, 100, |vm, result| {
        expect_end(&result);
        let out = vm.l2_read(0x1000_4000, 16).expect("out");
        let values: Vec<i16> = out
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair))
            .collect();
        assert_eq!(values, [1, 1, 2, 2, 1, 1, 2, 2]);
    });
}

#[test]
fn interrupt_stop_carries_register_value() {
    let mut program = Program::new();
    program
        .push("ADDI", &[("rd", 7), ("rs", 0), ("imm", 42)])
        .push("INTR", &[("rs", 7)])
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |_, _, result| match result {
        Ok(Stop::Interrupt { num, .. }) => assert_eq!(num, 42),
        other => panic!("expected Interrupt, got {other:?}"),
    });
}

#[test]
fn conv_and_pdp_extreme_shapes_fault_without_panicking() {
    let bus = MemBus::new("vm-test");
    let mut vm = Interpreter::new(&bus, 2, SecurityWorld::Normal);
    let base = ConvState {
        if_addr: 0x1000_0000,
        if_shape: pack_shape(1, 1, 0xffff, 0xffff),
        out_shape: pack_shape(1, 1, 1, 1),
        out_channels: 1,
        weights_addr: 0x2000_0000,
        bias_addr: 0x3000_0000,
        store_addr: 0x4000_0000,
        kernel_h: 1,
        kernel_w: 1,
        stride_h: 1,
        stride_w: 1,
        weight_group: 1,
        weight_groups: 1,
        oc_per_group: 1,
        ..Default::default()
    };
    assert!(matches!(
        vm.conv_compute(base, 0),
        Err(Fault::DimensionOverflow { .. })
    ));

    let overflow = ConvState {
        if_shape: pack_shape(1, 1, 1, 1),
        out_shape: pack_shape(1, 0xffff, 0xffff, 0xffff),
        ..base
    };
    assert!(matches!(
        vm.conv_compute(overflow, 0),
        Err(Fault::DimensionOverflow { .. })
    ));

    let pdp = PdpState {
        in_shape: pack_shape(1, 1, 0xffff, 0xffff),
        out_shape: pack_shape(1, 1, 1, 1),
        mode: 2,
        kernel_h: 1,
        kernel_w: 1,
        ..Default::default()
    };
    assert!(vm.pdp_compute(pdp).is_err());
}

#[test]
fn l2_load_w_rejects_oversized_length_and_group_overflow() {
    let mut program = Program::new();
    program
        .push("LUI", &[("rd", 1), ("imm", 0x10000)])
        .push("LUI", &[("rd", 2), ("imm", 0x1000)])
        .push("LUI", &[("rd", 3), ("imm", 2)])
        .push(
            "L2_LOAD_W_CONF",
            &[
                ("rlen_compressed", 0),
                ("rlen_decompressed", 1),
                ("l2_datatype", 0),
                ("ddr_datatype", 0),
                ("enable_decompress", 0),
            ],
        )
        .push(
            "L2_LOAD_W",
            &[("raddr_d", 2), ("raddr_s", 3), ("rvalid_c_num", 0)],
        )
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |_, _, result| match result {
        Err(Fault::DimensionOverflow { mnemonic, .. }) => assert_eq!(mnemonic, "L2_LOAD_W"),
        other => panic!("expected L2_LOAD_W DimensionOverflow, got {other:?}"),
    });

    let mut program = Program::new();
    program
        .push("LUI", &[("rd", 2), ("imm", 0x1000)])
        .push("LUI", &[("rd", 3), ("imm", 2)])
        .push("ADDI", &[("rd", 4), ("rs", 0), ("imm", 0xfff)])
        .push("ADDI", &[("rd", 5), ("rs", 0), ("imm", 1)])
        .push(
            "L2_LOAD_W_CONF",
            &[
                ("rlen_compressed", 5),
                ("rlen_decompressed", 5),
                ("l2_datatype", 0),
                ("ddr_datatype", 0),
                ("enable_decompress", 0),
            ],
        )
        .push(
            "L2_LOAD_W",
            &[("raddr_d", 2), ("raddr_s", 3), ("rvalid_c_num", 4)],
        )
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |_, _, result| match result {
        Err(Fault::DimensionOverflow { mnemonic, .. }) => assert_eq!(mnemonic, "L2_LOAD_W"),
        other => panic!("expected L2_LOAD_W DimensionOverflow, got {other:?}"),
    });
}

#[test]
fn mfu_rejects_oversized_destination_allocation() {
    let mut program = Program::new();
    program
        .push("ADDI", &[("rd", 1), ("rs", 0), ("imm", 1)])
        .push("LUI", &[("rd", 2), ("imm", 0x10000)])
        .push(
            "SS_PACK_SHAPE",
            &[("rn", 1), ("rc", 1), ("rh", 1), ("rw", 1), ("rss", 1)],
        )
        .push("MFU_ACT1_CONF_DEST", &[("rlen", 2), ("rshape", 1)])
        .push(
            "MFU_ACT1_CONF",
            &[("funct4", 0), ("is_by_channel", 1), ("is_16_segments", 0)],
        )
        .push(
            "MFU_ACT1_COMPUTE",
            &[
                ("raddr_d1", 1),
                ("raddr_s1", 0),
                ("raddr_s2", 0),
                ("raddr_arg", 0),
            ],
        )
        .push("END", &[("rs", 0)]);
    with_vm(&program, 100, |_, _, result| match result {
        Err(Fault::DimensionOverflow { mnemonic, .. }) => {
            assert_eq!(mnemonic, "MFU_ACT1_COMPUTE")
        }
        other => panic!("expected MFU_ACT1_COMPUTE DimensionOverflow, got {other:?}"),
    });
}

#[test]
fn randomized_compute_configs_do_not_panic() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn pick<T: Copy>(&mut self, values: &[T]) -> T {
            values[(self.next() as usize) % values.len()]
        }
    }
    let bus = MemBus::new("vm-test");
    let mut vm = Interpreter::new(&bus, 2, SecurityWorld::Normal);
    let mut rng = Rng(0x4b50_555f_4655_5a5a);
    let dims = [0u32, 1, 2, 0xffff];
    let kernels = [0u32, 1, 3, u32::MAX];
    let small = [0u32, 1, 2, 3, 0xffff_ffff];
    let shape = |rng: &mut Rng| {
        pack_shape(
            u64::from(rng.pick(&dims)),
            u64::from(rng.pick(&dims)),
            u64::from(rng.pick(&dims)),
            u64::from(rng.pick(&dims)),
        )
    };
    for _ in 0..96 {
        let cfg = ConvState {
            if_shape: shape(&mut rng),
            out_shape: shape(&mut rng),
            if_datatype: rng.pick(&[0, 2]),
            if_quant: rng.pick(&[1, 2]),
            if_c_stride: rng.pick(&small),
            if_row_stride: rng.pick(&small),
            kernel_h: rng.pick(&kernels),
            kernel_w: rng.pick(&kernels),
            stride_h: rng.pick(&kernels),
            stride_w: rng.pick(&kernels),
            pad_top: rng.pick(&kernels),
            pad_left: rng.pick(&kernels),
            out_channels: rng.pick(&small),
            weight_group: rng.pick(&[0, 1, 2, 3, 0xffff_ffff]),
            weight_groups: rng.pick(&[0, 1, 2, 3, 0xffff_ffff]),
            oc_per_group: rng.pick(&[0, 1, 2, 3, 0xffff_ffff]),
            weight_oc_stride: rng.pick(&small),
            store_c_stride: rng.pick(&small),
            store_row_stride: rng.pick(&small),
            dest_target: rng.pick(&[0, 1, u32::MAX]),
            act0_datatype: rng.pick(&[0, 2, 3, 9]),
            act0_target: rng.pick(&[0, 1, 2]),
            ..Default::default()
        };
        let _ = vm.conv_compute(cfg, rng.next() as u32 % 4);
        let pdp = PdpState {
            in_shape: shape(&mut rng),
            out_shape: shape(&mut rng),
            kernel_h: rng.pick(&kernels),
            kernel_w: rng.pick(&kernels),
            stride_h: rng.pick(&kernels),
            stride_w: rng.pick(&kernels),
            pad_top: rng.pick(&kernels),
            pad_bottom: rng.pick(&kernels),
            pad_left: rng.pick(&kernels),
            pad_right: rng.pick(&kernels),
            mode: rng.pick(&[0, 2, u32::MAX]),
            weight_oc_stride: rng.pick(&small),
            store_c_stride: rng.pick(&small),
            store_row_stride: rng.pick(&small),
            act0_datatype: rng.pick(&[0, 2, 3, 9]),
            ..Default::default()
        };
        let _ = vm.pdp_compute(pdp);
    }
}
