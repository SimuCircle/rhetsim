//! AArch64 instruction decoding (core integer subset)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reg {
    X(u8), // X0-X30
    Sp,    // X31 as SP
    Zr,    // X31 as zero register
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShiftType {
    Lsl,
    Lsr,
    Asr,
    Ror,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitfieldOp {
    Sbfm,
    Bfm,
    Ubfm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OneSourceOp {
    Rbit,
    Rev16,
    Rev32,
    Rev,
    Clz,
    Cls,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtendType {
    Uxtb,
    Uxth,
    Uxtw,
    Uxtx,
    Sxtb,
    Sxth,
    Sxtw,
    Sxtx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadStoreKind {
    Ldr64,
    Ldr32,
    Str64,
    Str32,
    Ldrb,
    Strb,
    Ldrh,
    Strh,
    Ldrsw,
    Ldrsb64,
    Ldrsb32,
    Ldrsh64,
    Ldrsh32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cond {
    Eq,
    Ne,
    Cs,
    Cc,
    Mi,
    Pl,
    Vs,
    Vc,
    Hi,
    Ls,
    Ge,
    Lt,
    Gt,
    Le,
    Al,
    Nv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarrierKind {
    Dmb,
    Dsb,
    Isb,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FpOp {
    Add,
    Sub,
    Mul,
    Div,
    Nmul,
    Max,
    Min,
    MaxNm,
    MinNm,
    Sqrt,
    Abs,
    Neg,
    RoundA,
    RoundZ,
    RoundM,
    RoundP,
    RoundN,
    RoundI,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FpRound {
    NearestEven,
    Away,
    PlusInf,
    MinusInf,
    Zero,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomicOp {
    Add,
    Clr,
    Eor,
    Set,
    SMax,
    SMin,
    UMax,
    UMin,
    Swap,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VecOp {
    Add,
    Sub,
    And,
    Orr,
    Eor,
    FAdd,
    FSub,
    FMul,
    FDiv,
    FMax,
    FMin,
    FMaxNm,
    FMinNm,
    Mul,
    Mla,
    Mls,
    Fmla,
    Fmls,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instruction {
    // Data processing — immediate
    AddImm {
        sf: bool,
        rd: u8,
        rn: u8,
        imm: u32,
        shift: bool,
    },
    SubImm {
        sf: bool,
        rd: u8,
        rn: u8,
        imm: u32,
        shift: bool,
    },
    AddsImm {
        sf: bool,
        rd: u8,
        rn: u8,
        imm: u32,
        shift: bool,
    },
    SubsImm {
        sf: bool,
        rd: u8,
        rn: u8,
        imm: u32,
        shift: bool,
    },
    MovZ {
        sf: bool,
        rd: u8,
        imm: u16,
        hw: u8,
    },
    MovK {
        sf: bool,
        rd: u8,
        imm: u16,
        hw: u8,
    },
    MovN {
        sf: bool,
        rd: u8,
        imm: u16,
        hw: u8,
    },
    // Logical — immediate
    AndImm {
        sf: bool,
        rd: u8,
        rn: u8,
        imm: u64,
    },
    OrrImm {
        sf: bool,
        rd: u8,
        rn: u8,
        imm: u64,
    },
    EorImm {
        sf: bool,
        rd: u8,
        rn: u8,
        imm: u64,
    },
    AndsImm {
        sf: bool,
        rd: u8,
        rn: u8,
        imm: u64,
    },
    // Data processing — register
    AddReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    SubReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    AddsReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    SubsReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    AddExt {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        extend: ExtendType,
        amount: u8,
    },
    SubExt {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        extend: ExtendType,
        amount: u8,
    },
    AddsExt {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        extend: ExtendType,
        amount: u8,
    },
    SubsExt {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        extend: ExtendType,
        amount: u8,
    },
    AndReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    OrrReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    EorReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    AndsReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    BicReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    OrnReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    EonReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    BicsReg {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        shift: ShiftType,
        amount: u8,
    },
    // Bitfield
    Bitfield {
        sf: bool,
        op: BitfieldOp,
        rd: u8,
        rn: u8,
        immr: u8,
        imms: u8,
    },
    // Add/subtract with carry
    AddCarry {
        sf: bool,
        sub: bool,
        set_flags: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    // Extract register
    Extr {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        imm6: u8,
    },
    // One-source data processing
    OneSource {
        op: OneSourceOp,
        sf: bool,
        rd: u8,
        rn: u8,
    },
    // RORV
    Rorv {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    // Three-source long multiply variants
    Smaddl {
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
    },
    Smsubl {
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
    },
    Umaddl {
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
    },
    Umsubl {
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
    },
    Smulh {
        rd: u8,
        rn: u8,
        rm: u8,
    },
    Umulh {
        rd: u8,
        rn: u8,
        rm: u8,
    },
    // Conditional select/compare
    CondSelect {
        sf: bool,
        op: bool,
        op2: bool,
        cond: Cond,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    CondCompare {
        sf: bool,
        op: bool,
        immediate: bool,
        cond: Cond,
        rn: u8,
        operand: u8,
        nzcv: u8,
    },
    // Multiply
    Madd {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
    },
    Msub {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
    },
    // Division
    Sdiv {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    Udiv {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    // Shifts
    Lslv {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    Lsrv {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    Asrv {
        sf: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    // Loads and stores
    LdrImm {
        sf: bool,
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    StrImm {
        sf: bool,
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    LdrLit {
        sf: bool,
        rt: u8,
        offset: i64,
    },
    Ldp {
        sf: bool,
        rt: u8,
        rt2: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    Stp {
        sf: bool,
        rt: u8,
        rt2: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    LdrbImm {
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    StrbImm {
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    LdrhImm {
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    StrhImm {
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    LdrswImm {
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    LdrsbImm {
        sf: bool,
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    LdrshImm {
        sf: bool,
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    LoadStoreReg {
        kind: LoadStoreKind,
        rt: u8,
        rn: u8,
        rm: u8,
        extend: ExtendType,
        shift: u8,
    },
    // Load/store exclusive and acquire/release
    Ldxr {
        size: u8,
        rt: u8,
        rn: u8,
        acquire: bool,
    },
    Stxr {
        size: u8,
        rs: u8,
        rt: u8,
        rn: u8,
        release: bool,
    },
    Ldar {
        size: u8,
        rt: u8,
        rn: u8,
    },
    Stlr {
        size: u8,
        rt: u8,
        rn: u8,
    },
    // Branches
    B {
        offset: i64,
    },
    Bl {
        offset: i64,
    },
    Br {
        rn: u8,
    },
    Blr {
        rn: u8,
    },
    Ret {
        rn: u8,
    },
    BCond {
        cond: Cond,
        offset: i64,
    },
    Cbz {
        sf: bool,
        rt: u8,
        offset: i64,
    },
    Cbnz {
        sf: bool,
        rt: u8,
        offset: i64,
    },
    TestBranch {
        is_64: bool,
        nz: bool,
        bit: u8,
        rt: u8,
        offset: i64,
    },
    // System
    Svc {
        imm: u16,
    },
    Mrs {
        rt: u8,
        sysreg: u16,
    },
    Msr {
        rt: u8,
        sysreg: u16,
    },
    Eret,
    Nop,
    Wfi,
    Barrier {
        kind: BarrierKind,
    },
    Clrex,
    DaifSet {
        imm: u8,
    },
    DaifClr {
        imm: u8,
    },
    Brk {
        imm: u16,
    },
    Tlbi {
        crm: u8,
        op2: u8,
        rt: u8,
    },
    // Address generation
    Adr {
        rd: u8,
        offset: i64,
    },
    Adrp {
        rd: u8,
        offset: i64,
    },

    // Floating point / SIMD
    Fp3 {
        op: FpOp,
        dp: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    FpFma {
        dp: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
        negate: bool,
        subtract: bool,
    },
    Fp1 {
        op: FpOp,
        dp: bool,
        rd: u8,
        rn: u8,
    },
    FpMovReg {
        dp: bool,
        rd: u8,
        rn: u8,
    },
    FpMovImm {
        dp: bool,
        rd: u8,
        imm8: u8,
    },
    FpMovGpr {
        dp: bool,
        to_fp: bool,
        gpr: u8,
        fp: u8,
    },
    FpCvtPrecision {
        to_double: bool,
        rd: u8,
        rn: u8,
    },
    FpCvtInt {
        dp: bool,
        sf: bool,
        unsigned: bool,
        round: FpRound,
        rd: u8,
        rn: u8,
    },
    FpCvtFp {
        dp: bool,
        sf: bool,
        unsigned: bool,
        rd: u8,
        rn: u8,
    },
    FpCompare {
        dp: bool,
        rn: u8,
        rm: u8,
        to_zero: bool,
        signal: bool,
    },
    FpCsel {
        dp: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        cond: Cond,
    },
    FpLdr {
        bytes: u8,
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    FpStr {
        bytes: u8,
        rt: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    FpLdp {
        bytes: u8,
        rt: u8,
        rt2: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    FpStp {
        bytes: u8,
        rt: u8,
        rt2: u8,
        rn: u8,
        offset: i64,
        wb: WriteBack,
    },
    VecBin {
        op: VecOp,
        size: u8,
        q: bool,
        rd: u8,
        rn: u8,
        rm: u8,
    },
    VecMovi {
        q: bool,
        rd: u8,
        imm8: u8,
        cmode: u8,
        op: bool,
    },
    VecDupElement {
        q: bool,
        rd: u8,
        rn: u8,
        size: u8,
        lane: u8,
    },
    VecDupGeneral {
        q: bool,
        rd: u8,
        rn: u8,
        size: u8,
    },
    NeonLd1 {
        q: bool,
        rt: u8,
        size: u8,
        rn: u8,
        post: bool,
        post_rm: u8,
    },
    NeonSt1 {
        q: bool,
        rt: u8,
        size: u8,
        rn: u8,
        post: bool,
        post_rm: u8,
    },
    // LSE atomics and cache maintenance
    Atomic {
        size: u8,
        acquire: bool,
        release: bool,
        rs: u8,
        op: AtomicOp,
        rn: u8,
        rt: u8,
    },
    Cas {
        size: u8,
        acquire: bool,
        release: bool,
        rs: u8,
        rt: u8,
        rn: u8,
    },
    Ldapr {
        size: u8,
        rt: u8,
        rn: u8,
    },
    CacheOp {
        op1: u8,
        crm: u8,
        op2: u8,
        rt: u8,
    },

    Unknown(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteBack {
    None,
    Pre,
    Post,
}

fn rd(insn: u32) -> u8 {
    (insn & 0x1F) as u8
}
fn rn(insn: u32) -> u8 {
    ((insn >> 5) & 0x1F) as u8
}
fn rm(insn: u32) -> u8 {
    ((insn >> 16) & 0x1F) as u8
}
fn rt2(insn: u32) -> u8 {
    ((insn >> 10) & 0x1F) as u8
}
fn sf(insn: u32) -> bool {
    insn >> 31 != 0
}

fn decode_shift(sh: u32) -> ShiftType {
    match sh & 3 {
        0 => ShiftType::Lsl,
        1 => ShiftType::Lsr,
        2 => ShiftType::Asr,
        3 => ShiftType::Ror,
        _ => unreachable!(),
    }
}

fn decode_cond(c: u32) -> Cond {
    match c & 0xF {
        0x0 => Cond::Eq,
        0x1 => Cond::Ne,
        0x2 => Cond::Cs,
        0x3 => Cond::Cc,
        0x4 => Cond::Mi,
        0x5 => Cond::Pl,
        0x6 => Cond::Vs,
        0x7 => Cond::Vc,
        0x8 => Cond::Hi,
        0x9 => Cond::Ls,
        0xA => Cond::Ge,
        0xB => Cond::Lt,
        0xC => Cond::Gt,
        0xD => Cond::Le,
        0xE => Cond::Al,
        0xF => Cond::Nv,
        _ => unreachable!(),
    }
}

fn sign_extend(val: u32, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((val as u64 as i64) << shift) >> shift
}

fn decode_extend(option: u32) -> Option<ExtendType> {
    Some(match option & 7 {
        0 => ExtendType::Uxtb,
        1 => ExtendType::Uxth,
        2 => ExtendType::Uxtw,
        3 => ExtendType::Uxtx,
        4 => ExtendType::Sxtb,
        5 => ExtendType::Sxth,
        6 => ExtendType::Sxtw,
        7 => ExtendType::Sxtx,
        _ => return None,
    })
}

fn load_store_kind(size: u32, opc: u32) -> Option<LoadStoreKind> {
    Some(match (size, opc) {
        (3, 0) => LoadStoreKind::Str64,
        (3, 1) => LoadStoreKind::Ldr64,
        (2, 0) => LoadStoreKind::Str32,
        (2, 1) => LoadStoreKind::Ldr32,
        (2, 2) => LoadStoreKind::Ldrsw,
        (0, 0) => LoadStoreKind::Strb,
        (0, 1) => LoadStoreKind::Ldrb,
        (0, 2) => LoadStoreKind::Ldrsb64,
        (0, 3) => LoadStoreKind::Ldrsb32,
        (1, 0) => LoadStoreKind::Strh,
        (1, 1) => LoadStoreKind::Ldrh,
        (1, 2) => LoadStoreKind::Ldrsh64,
        (1, 3) => LoadStoreKind::Ldrsh32,
        _ => return None,
    })
}

fn load_store_scale_bits(kind: LoadStoreKind) -> u8 {
    match kind {
        LoadStoreKind::Ldr64 | LoadStoreKind::Str64 => 3,
        LoadStoreKind::Ldr32 | LoadStoreKind::Str32 | LoadStoreKind::Ldrsw => 2,
        LoadStoreKind::Ldrh
        | LoadStoreKind::Strh
        | LoadStoreKind::Ldrsh64
        | LoadStoreKind::Ldrsh32 => 1,
        LoadStoreKind::Ldrb
        | LoadStoreKind::Strb
        | LoadStoreKind::Ldrsb64
        | LoadStoreKind::Ldrsb32 => 0,
    }
}

fn decode_bitmask_imm(sf: bool, n: u32, immr: u32, imms: u32) -> Option<u64> {
    if !sf && n != 0 {
        return None;
    }
    let len = if n != 0 {
        6
    } else {
        let combined = u64::from((!imms) & 0x3F);
        if combined == 0 {
            return None;
        }
        63 - combined.leading_zeros()
    };
    if len == 0 {
        return None;
    }
    let size = 1u32 << len;
    if !sf && size > 32 {
        return None;
    }
    let levels = size - 1;
    let s = imms & levels;
    let r = immr & levels;
    if s == levels {
        return None;
    }
    let welem: u64 = (1u64 << (s + 1)) - 1;
    let size_mask = if size == 64 {
        u64::MAX
    } else {
        (1u64 << size) - 1
    };
    let rotated = if r == 0 {
        welem
    } else {
        (welem >> r) | (welem << (size - r))
    } & size_mask;
    let mut result = 0u64;
    let mut pos = 0;
    while pos < 64 {
        result |= rotated << pos;
        pos += size;
    }
    if !sf {
        result &= 0xFFFF_FFFF;
    }
    Some(result)
}

pub fn decode(insn: u32) -> Instruction {
    // ═══ Branches ═════════════════════════════════════════════
    // B: 000101 imm26
    if insn >> 26 == 0b000101 {
        let imm26 = insn & 0x03FF_FFFF;
        return Instruction::B {
            offset: sign_extend(imm26 << 2, 28),
        };
    }
    // BL: 100101 imm26
    if insn >> 26 == 0b100101 {
        let imm26 = insn & 0x03FF_FFFF;
        return Instruction::Bl {
            offset: sign_extend(imm26 << 2, 28),
        };
    }
    // B.cond: 01010100 imm19 0 cond
    if (insn >> 24) & 0xFF == 0x54 {
        let imm19 = (insn >> 5) & 0x7FFFF;
        let cond = decode_cond(insn & 0xF);
        return Instruction::BCond {
            cond,
            offset: sign_extend(imm19 << 2, 21),
        };
    }
    // CBZ/CBNZ: sf 011010 op imm19 Rt  (bits[30:25] = 011010)
    if (insn >> 25) & 0x3F == 0b011010 {
        let is_sf = sf(insn);
        let op = (insn >> 24) & 1;
        let imm19 = (insn >> 5) & 0x7FFFF;
        let rt = rd(insn);
        let offset = sign_extend(imm19 << 2, 21);
        return if op == 0 {
            Instruction::Cbz {
                sf: is_sf,
                rt,
                offset,
            }
        } else {
            Instruction::Cbnz {
                sf: is_sf,
                rt,
                offset,
            }
        };
    }
    // TBZ/TBNZ: b5 011011 op b40 imm14 Rt
    if (insn >> 25) & 0x3F == 0b011011 {
        let is_64 = (insn >> 31) & 1 != 0;
        let bit = (((insn >> 31) & 1) << 5) | ((insn >> 19) & 0x1F);
        let imm14 = (insn >> 5) & 0x3FFF;
        return Instruction::TestBranch {
            is_64,
            nz: (insn >> 24) & 1 != 0,
            bit: bit as u8,
            rt: rd(insn),
            offset: sign_extend(imm14 << 2, 16),
        };
    }

    // BR/BLR/RET: 1101011 opc 11111 000000 Rn 00000
    if (insn >> 25) == 0b1101011
        && (insn >> 16) & 0x1F == 0b11111
        && (insn >> 10) & 0x3F == 0
        && insn & 0x1F == 0
    {
        let opc = (insn >> 21) & 0xF;
        let rn_val = rn(insn);
        return match opc {
            0b0000 => Instruction::Br { rn: rn_val },
            0b0001 => Instruction::Blr { rn: rn_val },
            0b0010 => Instruction::Ret { rn: rn_val },
            0b0100 => Instruction::Eret,
            _ => Instruction::Unknown(insn),
        };
    }

    // ═══ System instructions ══════════════════════════════════
    if insn == 0xD503201F {
        return Instruction::Nop;
    }
    if insn == 0xD503207F || insn == 0xD503205F {
        return Instruction::Wfi;
    }
    if insn == 0xD503209F || insn == 0xD50320BF {
        return Instruction::Nop;
    }
    // HINT space (BTI, CSDB, PAC/AUT hints, etc.): architectural no-ops when
    // the corresponding optional feature is absent.
    if (insn & 0xFFFF_F01F) == 0xD503_201F {
        return Instruction::Nop;
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_309F {
        return Instruction::Barrier {
            kind: BarrierKind::Dsb,
        };
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_30BF {
        return Instruction::Barrier {
            kind: BarrierKind::Dmb,
        };
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_30DF {
        return Instruction::Barrier {
            kind: BarrierKind::Isb,
        };
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_305F {
        return Instruction::Clrex;
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_40DF {
        return Instruction::DaifSet {
            imm: ((insn >> 8) & 0xF) as u8,
        };
    }
    if (insn & 0xFFFF_F0FF) == 0xD503_40FF {
        return Instruction::DaifClr {
            imm: ((insn >> 8) & 0xF) as u8,
        };
    }
    // BRK #imm16: 11010100 001 imm16 000 00
    if (insn & 0xFFE0_001F) == 0xD420_0000 {
        let imm16 = ((insn >> 5) & 0xFFFF) as u16;
        return Instruction::Brk { imm: imm16 };
    }
    // SYS (TLBI/DC/IC): 1101010100 0 00 001 ...
    if (insn & 0xFFF8_0000) == 0xD508_0000 {
        let op1 = (insn >> 16) & 7;
        let crn = (insn >> 12) & 0xF;
        if op1 == 0 && crn == 8 {
            let crm = ((insn >> 8) & 0xF) as u8;
            let op2 = ((insn >> 5) & 0x7) as u8;
            let rt = (insn & 0x1F) as u8;
            return Instruction::Tlbi { crm, op2, rt };
        }
        if crn == 7 {
            let crm = ((insn >> 8) & 0xF) as u8;
            let op2 = ((insn >> 5) & 0x7) as u8;
            let rt = (insn & 0x1F) as u8;
            return Instruction::CacheOp {
                op1: op1 as u8,
                crm,
                op2,
                rt,
            };
        }
    }
    // SVC: 11010100_000 imm16 000 01
    if insn >> 21 == 0b110_1010_0000 && (insn & 0x1F) == 1 {
        let imm16 = ((insn >> 5) & 0xFFFF) as u16;
        return Instruction::Svc { imm: imm16 };
    }
    // MRS: 1101010100 1 ...
    if (insn >> 20) & 0xFFF == 0xD53 {
        let sysreg = ((insn >> 5) & 0xFFFF) as u16;
        return Instruction::Mrs {
            rt: rd(insn),
            sysreg,
        };
    }
    // MSR: 1101010100 0 ...
    if (insn >> 20) & 0xFFF == 0xD51 {
        let sysreg = ((insn >> 5) & 0xFFFF) as u16;
        return Instruction::Msr {
            rt: rd(insn),
            sysreg,
        };
    }

    // ═══ Scalar floating-point ═══════════════════════════════
    // FMADD/FMSUB/FNMADD/FNMSUB: 00011111 ftype 0 N Rm S Ra Rn Rd
    if (insn & 0xFF80_0000) == 0x1F00_0000 {
        return Instruction::FpFma {
            dp: (insn >> 22) & 1 != 0,
            negate: (insn >> 21) & 1 != 0,
            rm: rm(insn),
            subtract: (insn >> 15) & 1 != 0,
            ra: ((insn >> 10) & 0x1F) as u8,
            rn: rn(insn),
            rd: rd(insn),
        };
    }
    // 3-source / 2-source arithmetic and min/max:
    // 0 0 0 11110 ftype 0 1 0 Rm opcode 1 0 Rn Rd
    if (insn & 0xFFA0_FC00) == 0x1E20_0800
        || (insn & 0xFFA0_FC00) == 0x1E20_1800
        || (insn & 0xFFA0_FC00) == 0x1E20_2800
        || (insn & 0xFFA0_FC00) == 0x1E20_3800
        || (insn & 0xFFA0_FC00) == 0x1E20_4800
        || (insn & 0xFFA0_FC00) == 0x1E20_5800
        || (insn & 0xFFA0_FC00) == 0x1E20_6800
        || (insn & 0xFFA0_FC00) == 0x1E20_7800
        || (insn & 0xFFA0_FC00) == 0x1E20_8800
    {
        let masked = insn & 0xFFA0_FC00;
        let op = match masked {
            0x1E20_0800 => FpOp::Mul,
            0x1E20_1800 => FpOp::Div,
            0x1E20_2800 => FpOp::Add,
            0x1E20_3800 => FpOp::Sub,
            0x1E20_4800 => FpOp::Max,
            0x1E20_5800 => FpOp::Min,
            0x1E20_6800 => FpOp::MaxNm,
            0x1E20_7800 => FpOp::MinNm,
            0x1E20_8800 => FpOp::Nmul,
            _ => FpOp::Add,
        };
        return Instruction::Fp3 {
            op,
            dp: (insn >> 22) & 1 != 0,
            rd: rd(insn),
            rn: rn(insn),
            rm: rm(insn),
        };
    }
    // Scalar FP 1-source: 00011110 ftype 1 opcode 10000 Rn Rd
    let fp1_masked = insn & 0xFFBF_FC00;
    let fp1 = match fp1_masked {
        0x1E20_4000 => Some((true, FpOp::Add)), // placeholder handled below
        0x1E20_C000 => Some((false, FpOp::Abs)),
        0x1E21_4000 => Some((false, FpOp::Neg)),
        0x1E21_C000 => Some((false, FpOp::Sqrt)),
        0x1E24_4000 => Some((false, FpOp::RoundN)),
        0x1E24_C000 => Some((false, FpOp::RoundP)),
        0x1E25_4000 => Some((false, FpOp::RoundM)),
        0x1E25_C000 => Some((false, FpOp::RoundZ)),
        0x1E26_4000 => Some((false, FpOp::RoundA)),
        0x1E27_C000 => Some((false, FpOp::RoundI)),
        _ => None,
    };
    if fp1_masked == 0x1E20_4000 {
        return Instruction::FpMovReg {
            dp: (insn >> 22) & 1 != 0,
            rd: rd(insn),
            rn: rn(insn),
        };
    }
    if let Some((_, op)) = fp1 {
        return Instruction::Fp1 {
            op,
            dp: (insn >> 22) & 1 != 0,
            rd: rd(insn),
            rn: rn(insn),
        };
    }
    // FMOV immediate: 00011110 ftype 0 0 1 imm8 10000 00000 Rd
    if (insn & 0xFFA0_1FE0) == 0x1E20_1000 {
        return Instruction::FpMovImm {
            dp: (insn >> 22) & 1 != 0,
            rd: rd(insn),
            imm8: ((insn >> 13) & 0xFF) as u8,
        };
    }
    // FCVT precision conversion S<->D
    if (insn & 0xFFFF_FC00) == 0x1E62_4000 {
        return Instruction::FpCvtPrecision {
            to_double: false,
            rd: rd(insn),
            rn: rn(insn),
        };
    }
    if (insn & 0xFFFF_FC00) == 0x1E22_C000 {
        return Instruction::FpCvtPrecision {
            to_double: true,
            rd: rd(insn),
            rn: rn(insn),
        };
    }
    // FMOV general/FP
    let mov_gpr_mask = insn & 0xFFFF_FC00;
    match mov_gpr_mask {
        0x1E26_0000 | 0x9E66_0000 => {
            return Instruction::FpMovGpr {
                dp: (insn >> 22) & 1 != 0,
                to_fp: false,
                gpr: rd(insn),
                fp: rn(insn),
            };
        }
        0x1E27_0000 | 0x9E67_0000 => {
            return Instruction::FpMovGpr {
                dp: (insn >> 22) & 1 != 0,
                to_fp: true,
                gpr: rn(insn),
                fp: rd(insn),
            };
        }
        _ => {}
    }
    // FCMP / FCMPE
    if (insn & 0xFFA0_FC00) == 0x1E20_2000 {
        let to_zero = (insn >> 3) & 1 != 0;
        return Instruction::FpCompare {
            dp: (insn >> 22) & 1 != 0,
            rn: rn(insn),
            rm: rm(insn),
            to_zero,
            signal: (insn >> 4) & 1 != 0,
        };
    }
    // FCSEL
    if (insn & 0xFFA0_0C00) == 0x1E20_0C00 {
        return Instruction::FpCsel {
            dp: (insn >> 22) & 1 != 0,
            rd: rd(insn),
            rn: rn(insn),
            rm: rm(insn),
            cond: decode_cond((insn >> 12) & 0xF),
        };
    }
    // SCVTF / UCVTF (integer -> FP)
    let cvt_fp_mask = insn & 0x7FBF_FC00;
    if cvt_fp_mask == 0x1E22_0000 || cvt_fp_mask == 0x1E23_0000 {
        return Instruction::FpCvtFp {
            dp: (insn >> 22) & 1 != 0,
            sf: sf(insn),
            unsigned: cvt_fp_mask == 0x1E23_0000,
            rd: rd(insn),
            rn: rn(insn),
        };
    }
    // FCVT* (FP -> integer)
    let cvt_int_mask = insn & 0x7FBF_FC00;
    let cvt_int_op = match cvt_int_mask {
        0x1E20_0000 => Some((FpRound::NearestEven, false)),
        0x1E21_0000 => Some((FpRound::NearestEven, true)),
        0x1E24_0000 => Some((FpRound::Away, false)),
        0x1E25_0000 => Some((FpRound::Away, true)),
        0x1E28_0000 => Some((FpRound::PlusInf, false)),
        0x1E29_0000 => Some((FpRound::PlusInf, true)),
        0x1E30_0000 => Some((FpRound::MinusInf, false)),
        0x1E31_0000 => Some((FpRound::MinusInf, true)),
        0x1E38_0000 => Some((FpRound::Zero, false)),
        0x1E39_0000 => Some((FpRound::Zero, true)),
        _ => None,
    };
    if let Some((round, unsigned)) = cvt_int_op {
        return Instruction::FpCvtInt {
            dp: (insn >> 22) & 1 != 0,
            sf: sf(insn),
            unsigned,
            round,
            rd: rd(insn),
            rn: rn(insn),
        };
    }

    // ═══ ADR/ADRP ═════════════════════════════════════════════
    if (insn >> 24) & 0x1F == 0b10000 {
        let op = (insn >> 31) & 1;
        let immlo = (insn >> 29) & 3;
        let immhi = (insn >> 5) & 0x7FFFF;
        let imm = (immhi << 2) | immlo;
        let rd_val = rd(insn);
        if op == 0 {
            return Instruction::Adr {
                rd: rd_val,
                offset: sign_extend(imm, 21),
            };
        } else {
            return Instruction::Adrp {
                rd: rd_val,
                offset: sign_extend(imm, 21) << 12,
            };
        }
    }

    // ═══ Bitfield ═══════════════════════════════════════════
    if (insn >> 23) & 0x3F == 0b100110 {
        let opc = (insn >> 29) & 0x3;
        let op = match opc {
            0 => Some(BitfieldOp::Sbfm),
            1 => Some(BitfieldOp::Bfm),
            2 => Some(BitfieldOp::Ubfm),
            _ => None,
        };
        if let Some(op) = op {
            return Instruction::Bitfield {
                sf: sf(insn),
                op,
                rd: rd(insn),
                rn: rn(insn),
                immr: ((insn >> 16) & 0x3F) as u8,
                imms: ((insn >> 10) & 0x3F) as u8,
            };
        }
    }

    // ═══ Extract register ══════════════════════════════════════
    // EXTR: sf 00 100111 N 0 Rm imm6 Rn Rd (N == sf)
    if (insn & 0x7F80_0000) == 0x1380_0000 {
        let is_sf = sf(insn);
        if ((insn >> 22) & 1) == u32::from(is_sf) {
            return Instruction::Extr {
                sf: is_sf,
                rd: rd(insn),
                rn: rn(insn),
                rm: rm(insn),
                imm6: ((insn >> 10) & 0x3F) as u8,
            };
        }
    }

    // ═══ Add/subtract with carry ══════════════════════════════
    // ADC/ADCS/SBC/SBCS: sf op S 11010000 Rm 000000 Rn Rd
    if (insn & 0x1FE0_FC00) == 0x1A00_0000 {
        return Instruction::AddCarry {
            sf: sf(insn),
            sub: (insn >> 30) & 1 != 0,
            set_flags: (insn >> 29) & 1 != 0,
            rd: rd(insn),
            rn: rn(insn),
            rm: rm(insn),
        };
    }

    // ═══ Data processing — immediate (bits[28:26] = 100) ═════
    if (insn >> 26) & 0x7 == 0b100 {
        // Add/Sub immediate: sf op S 100010 sh imm12 Rn Rd
        if (insn >> 23) & 0x3F == 0b100010 {
            let is_sf = sf(insn);
            let op = (insn >> 30) & 1;
            let s = (insn >> 29) & 1;
            let sh = (insn >> 22) & 1;
            let imm12 = (insn >> 10) & 0xFFF;
            let rn_val = rn(insn);
            let rd_val = rd(insn);
            return match (op, s) {
                (0, 0) => Instruction::AddImm {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    imm: imm12,
                    shift: sh != 0,
                },
                (0, 1) => Instruction::AddsImm {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    imm: imm12,
                    shift: sh != 0,
                },
                (1, 0) => Instruction::SubImm {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    imm: imm12,
                    shift: sh != 0,
                },
                (1, 1) => Instruction::SubsImm {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    imm: imm12,
                    shift: sh != 0,
                },
                _ => Instruction::Unknown(insn),
            };
        }
        // Move wide: sf opc 100101 hw imm16 Rd
        if (insn >> 23) & 0x3F == 0b100101 {
            let is_sf = sf(insn);
            let opc = (insn >> 29) & 0x3;
            let hw = ((insn >> 21) & 0x3) as u8;
            let imm16 = ((insn >> 5) & 0xFFFF) as u16;
            let rd_val = rd(insn);
            return match opc {
                0 => Instruction::MovN {
                    sf: is_sf,
                    rd: rd_val,
                    imm: imm16,
                    hw,
                },
                2 => Instruction::MovZ {
                    sf: is_sf,
                    rd: rd_val,
                    imm: imm16,
                    hw,
                },
                3 => Instruction::MovK {
                    sf: is_sf,
                    rd: rd_val,
                    imm: imm16,
                    hw,
                },
                _ => Instruction::Unknown(insn),
            };
        }
        // Logical immediate: sf opc 100100 N immr imms Rn Rd
        if (insn >> 23) & 0x3F == 0b100100 {
            let is_sf = sf(insn);
            let opc = (insn >> 29) & 0x3;
            let n = (insn >> 22) & 1;
            let immr = (insn >> 16) & 0x3F;
            let imms = (insn >> 10) & 0x3F;
            let rn_val = rn(insn);
            let rd_val = rd(insn);
            if let Some(imm) = decode_bitmask_imm(is_sf, n, immr, imms) {
                return match opc {
                    0 => Instruction::AndImm {
                        sf: is_sf,
                        rd: rd_val,
                        rn: rn_val,
                        imm,
                    },
                    1 => Instruction::OrrImm {
                        sf: is_sf,
                        rd: rd_val,
                        rn: rn_val,
                        imm,
                    },
                    2 => Instruction::EorImm {
                        sf: is_sf,
                        rd: rd_val,
                        rn: rn_val,
                        imm,
                    },
                    3 => Instruction::AndsImm {
                        sf: is_sf,
                        rd: rd_val,
                        rn: rn_val,
                        imm,
                    },
                    _ => Instruction::Unknown(insn),
                };
            }
            return Instruction::Unknown(insn);
        }
    }

    // ═══ LSE atomics and LDAPR ════════════════════════════════
    // CAS/CASA/CASL/CASAL: size 001000 A R 1 Rs 11111 Rn Rt
    if (insn & 0x3FA0_7C00) == 0x08A0_7C00 {
        let size_code = (insn >> 30) & 3;
        return Instruction::Cas {
            size: 1u8 << size_code,
            acquire: (insn >> 22) & 1 != 0,
            release: (insn >> 15) & 1 != 0,
            rs: rm(insn),
            rt: rd(insn),
            rn: rn(insn),
        };
    }
    // LDAPR: size 111000 1 0 11111 1 1 00000 Rn Rt
    if (insn & 0x3FFF_FC00) == 0x38BF_C000 {
        let size_code = (insn >> 30) & 3;
        return Instruction::Ldapr {
            size: 1u8 << size_code,
            rt: rd(insn),
            rn: rn(insn),
        };
    }
    // Atomic memory operations (LDADD/LDCLR/LDEOR/LDSET/LDSMAX/LDSMIN/
    // LDUMAX/LDUMIN/SWP and acquire/release forms). STADD is Rt=31.
    if (insn >> 24) & 0x3F == 0b111000 && (insn >> 21) & 1 == 1 && (insn & 0x0C00) == 0 {
        let opc = (insn >> 12) & 0xF;
        let op = match opc {
            0 => Some(AtomicOp::Add),
            1 => Some(AtomicOp::Clr),
            2 => Some(AtomicOp::Eor),
            3 => Some(AtomicOp::Set),
            4 => Some(AtomicOp::SMax),
            5 => Some(AtomicOp::SMin),
            6 => Some(AtomicOp::UMax),
            7 => Some(AtomicOp::UMin),
            8 => Some(AtomicOp::Swap),
            _ => None,
        };
        if let Some(op) = op {
            let size_code = (insn >> 30) & 3;
            return Instruction::Atomic {
                size: 1u8 << size_code,
                acquire: (insn >> 23) & 1 != 0,
                release: (insn >> 22) & 1 != 0,
                rs: rm(insn),
                op,
                rn: rn(insn),
                rt: rd(insn),
            };
        }
    }

    // ═══ Load/store exclusive and acquire/release ══════════════
    if (insn >> 24) & 0x3F == 0b001000 {
        let size_code = (insn >> 30) & 0x3;
        let size = 1u8 << size_code;
        let o2 = (insn >> 23) & 1;
        let l = (insn >> 22) & 1;
        let o1 = (insn >> 21) & 1;
        let rs = ((insn >> 16) & 0x1F) as u8;
        let o0 = (insn >> 15) & 1;
        let rt2_val = ((insn >> 10) & 0x1F) as u8;
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        if o1 == 0 && rt2_val == 31 && o2 == 0 {
            if l == 1 {
                if rs == 31 {
                    return Instruction::Ldxr {
                        size,
                        rt: rt_val,
                        rn: rn_val,
                        acquire: o0 != 0,
                    };
                }
            } else {
                return Instruction::Stxr {
                    size,
                    rs,
                    rt: rt_val,
                    rn: rn_val,
                    release: o0 != 0,
                };
            }
        } else if o1 == 0 && rt2_val == 31 && o2 == 1 && o0 == 1 && rs == 31 {
            return if l == 1 {
                Instruction::Ldar {
                    size,
                    rt: rt_val,
                    rn: rn_val,
                }
            } else {
                Instruction::Stlr {
                    size,
                    rt: rt_val,
                    rn: rn_val,
                }
            };
        }
    }

    // ═══ Loads and stores ═════════════════════════════════════

    // LDR (literal): opc 011 V=0 00 imm19 Rt  (bits[29:24] = 011000)
    if (insn >> 24) & 0x3F == 0b011000 {
        let opc30 = (insn >> 30) & 3;
        let imm19 = (insn >> 5) & 0x7FFFF;
        let rt_val = rd(insn);
        return match opc30 {
            0 => Instruction::LdrLit {
                sf: false,
                rt: rt_val,
                offset: sign_extend(imm19 << 2, 21),
            },
            1 => Instruction::LdrLit {
                sf: true,
                rt: rt_val,
                offset: sign_extend(imm19 << 2, 21),
            },
            _ => Instruction::Unknown(insn),
        };
    }

    // LDP/STP (SIMD&FP): opc V=1 101 type L imm7 Rt2 Rn Rt
    if (insn >> 27) & 0x7 == 0b101 && (insn >> 26) & 1 == 1 && (insn >> 25) & 1 == 0 {
        let opc = (insn >> 30) & 3;
        let bytes = match opc {
            0 => 4u8,
            1 => 8u8,
            2 => 16u8,
            _ => return Instruction::Unknown(insn),
        };
        let type_field = (insn >> 23) & 0x7;
        let wb = match type_field {
            0b000 | 0b010 => WriteBack::None,
            0b001 => WriteBack::Post,
            0b011 => WriteBack::Pre,
            _ => return Instruction::Unknown(insn),
        };
        let l = (insn >> 22) & 1;
        let imm7 = (insn >> 15) & 0x7F;
        let offset = sign_extend(imm7, 7) * i64::from(bytes);
        let rt_val = rd(insn);
        let rt2_val = rt2(insn);
        let rn_val = rn(insn);
        return if l == 1 {
            Instruction::FpLdp {
                bytes,
                rt: rt_val,
                rt2: rt2_val,
                rn: rn_val,
                offset,
                wb,
            }
        } else {
            Instruction::FpStp {
                bytes,
                rt: rt_val,
                rt2: rt2_val,
                rn: rn_val,
                offset,
                wb,
            }
        };
    }

    // LDP/STP: opc V=0 101 type L imm7 Rt2 Rn Rt  (bits[29:27]=101, bit[26]=0, bit[25]=0)
    if (insn >> 27) & 0x7 == 0b101 && (insn >> 26) & 1 == 0 && (insn >> 25) & 1 == 0 {
        let is_sf = sf(insn);
        let type_field = (insn >> 23) & 0x7;
        let l = (insn >> 22) & 1;
        let imm7 = (insn >> 15) & 0x7F;
        let scale: i64 = if is_sf { 8 } else { 4 };
        let offset = sign_extend(imm7, 7) * scale;
        let rt2_val = rt2(insn);
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        let wb = match type_field {
            0b000 | 0b010 => WriteBack::None,
            0b001 => WriteBack::Post,
            0b011 => WriteBack::Pre,
            _ => return Instruction::Unknown(insn),
        };
        if l == 1 {
            return Instruction::Ldp {
                sf: is_sf,
                rt: rt_val,
                rt2: rt2_val,
                rn: rn_val,
                offset,
                wb,
            };
        } else {
            return Instruction::Stp {
                sf: is_sf,
                rt: rt_val,
                rt2: rt2_val,
                rn: rn_val,
                offset,
                wb,
            };
        }
    }

    // LDR/STR (unsigned offset, SIMD&FP): size 111 V=1 01 opc imm12 Rn Rt
    if (insn >> 27) & 0x7 == 0b111 && (insn >> 26) & 1 == 1 && (insn >> 24) & 0x3 == 0b01 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let imm12 = ((insn >> 10) & 0xFFF) as i64;
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        let bytes = match (size, opc) {
            (0, 2) | (0, 3) => 16,
            (1, 0) | (1, 1) => 2,
            (2, 0) | (2, 1) => 4,
            (3, 0) | (3, 1) => 8,
            _ => 0,
        };
        if bytes != 0 {
            let is_load = opc & 1 != 0;
            let offset = imm12 * i64::from(bytes);
            return if is_load {
                Instruction::FpLdr {
                    bytes,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb: WriteBack::None,
                }
            } else {
                Instruction::FpStr {
                    bytes,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb: WriteBack::None,
                }
            };
        }
    }

    // LDR/STR (unsigned offset): size 111 V=0 01 opc imm12 Rn Rt
    // bits[29:27]=111, bit[26]=0, bits[25:24]=01
    if (insn >> 27) & 0x7 == 0b111 && (insn >> 26) & 1 == 0 && (insn >> 24) & 0x3 == 0b01 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let imm12 = ((insn >> 10) & 0xFFF) as i64;
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        match (size, opc) {
            (3, 0) => {
                return Instruction::StrImm {
                    sf: true,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 8,
                    wb: WriteBack::None,
                }
            }
            (3, 1) => {
                return Instruction::LdrImm {
                    sf: true,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 8,
                    wb: WriteBack::None,
                }
            }
            (2, 0) => {
                return Instruction::StrImm {
                    sf: false,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 4,
                    wb: WriteBack::None,
                }
            }
            (2, 1) => {
                return Instruction::LdrImm {
                    sf: false,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 4,
                    wb: WriteBack::None,
                }
            }
            (0, 0) => {
                return Instruction::StrbImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12,
                    wb: WriteBack::None,
                }
            }
            (0, 1) => {
                return Instruction::LdrbImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12,
                    wb: WriteBack::None,
                }
            }
            (1, 0) => {
                return Instruction::StrhImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 2,
                    wb: WriteBack::None,
                }
            }
            (1, 1) => {
                return Instruction::LdrhImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 2,
                    wb: WriteBack::None,
                }
            }
            (2, 2) => {
                return Instruction::LdrswImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 4,
                    wb: WriteBack::None,
                }
            }
            (0, 2) | (0, 3) => {
                return Instruction::LdrsbImm {
                    sf: opc == 2,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12,
                    wb: WriteBack::None,
                }
            }
            (1, 2) | (1, 3) => {
                return Instruction::LdrshImm {
                    sf: opc == 2,
                    rt: rt_val,
                    rn: rn_val,
                    offset: imm12 * 2,
                    wb: WriteBack::None,
                }
            }
            (3, 2) => return Instruction::Nop, // PRFM unsigned offset
            _ => {}
        }
    }

    // LDR/STR (register offset): size 111 V=0 00 opc 1 Rm option S 10 Rn Rt
    if (insn >> 27) & 0x7 == 0b111
        && (insn >> 26) & 1 == 0
        && (insn >> 24) & 0x3 == 0b00
        && (insn >> 21) & 1 == 1
        && (insn >> 10) & 0x3 == 0b10
    {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        if size == 3 && opc == 2 {
            return Instruction::Nop; // PRFM register offset
        }
        let Some(kind) = load_store_kind(size, opc) else {
            return Instruction::Unknown(insn);
        };
        let option = (insn >> 13) & 7;
        let Some(extend) = decode_extend(option) else {
            return Instruction::Unknown(insn);
        };
        let shift = if (insn >> 12) & 1 != 0 {
            load_store_scale_bits(kind)
        } else {
            0
        };
        return Instruction::LoadStoreReg {
            kind,
            rt: rd(insn),
            rn: rn(insn),
            rm: rm(insn),
            extend,
            shift,
        };
    }

    // LDR/STR (pre/post-index, SIMD&FP): size 111 V=1 00 opc imm9 wb Rn Rt
    if (insn >> 27) & 0x7 == 0b111 && (insn >> 26) & 1 == 1 && (insn >> 24) & 0x3 == 0b00 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let imm9 = (insn >> 12) & 0x1FF;
        let wb_type = (insn >> 10) & 3;
        let wb = match wb_type {
            0b00 | 0b10 => WriteBack::None,
            0b01 => WriteBack::Post,
            0b11 => WriteBack::Pre,
            _ => return Instruction::Unknown(insn),
        };
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        let offset = sign_extend(imm9, 9);
        let bytes = match (size, opc) {
            (0, 2) | (0, 3) => 16,
            (1, 0) | (1, 1) => 2,
            (2, 0) | (2, 1) => 4,
            (3, 0) | (3, 1) => 8,
            _ => 0,
        };
        if bytes != 0 {
            return if opc & 1 != 0 {
                Instruction::FpLdr {
                    bytes,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            } else {
                Instruction::FpStr {
                    bytes,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            };
        }
    }

    // LDR/STR (pre/post-index): size 111 V=0 00 opc imm9 wb Rn Rt
    // bits[29:27]=111, bit[26]=0, bits[25:24]=00
    if (insn >> 27) & 0x7 == 0b111 && (insn >> 26) & 1 == 0 && (insn >> 24) & 0x3 == 0b00 {
        let size = (insn >> 30) & 3;
        let opc = (insn >> 22) & 3;
        let imm9 = (insn >> 12) & 0x1FF;
        let wb_type = (insn >> 10) & 3;
        let rn_val = rn(insn);
        let rt_val = rd(insn);
        let offset = sign_extend(imm9, 9);
        let wb = match wb_type {
            0b00 | 0b10 => WriteBack::None,
            0b01 => WriteBack::Post,
            0b11 => WriteBack::Pre,
            _ => return Instruction::Unknown(insn),
        };
        match (size, opc) {
            (3, 0) => {
                return Instruction::StrImm {
                    sf: true,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (3, 1) => {
                return Instruction::LdrImm {
                    sf: true,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (2, 0) => {
                return Instruction::StrImm {
                    sf: false,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (2, 1) => {
                return Instruction::LdrImm {
                    sf: false,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (0, 0) => {
                return Instruction::StrbImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (0, 1) => {
                return Instruction::LdrbImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (1, 0) => {
                return Instruction::StrhImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (1, 1) => {
                return Instruction::LdrhImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (2, 2) => {
                return Instruction::LdrswImm {
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (0, 2) | (0, 3) => {
                return Instruction::LdrsbImm {
                    sf: opc == 2,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (1, 2) | (1, 3) => {
                return Instruction::LdrshImm {
                    sf: opc == 2,
                    rt: rt_val,
                    rn: rn_val,
                    offset,
                    wb,
                }
            }
            (3, 2) => return Instruction::Nop, // PRFUM
            _ => {}
        }
    }

    // ═══ Advanced SIMD ═════════════════════════════════════════

    // Vector three-same: 0 Q U 01110 size 1 Rm opcode 1 Rn Rd
    if (insn >> 31) == 0
        && (insn >> 24) & 0x1F == 0b01110
        && (insn >> 21) & 1 == 1
        && (insn >> 10) & 1 == 1
    {
        let q = (insn >> 30) & 1 != 0;
        let u = (insn >> 29) & 1 != 0;
        let size = ((insn >> 22) & 0x3) as u8;
        let rm_val = rm(insn);
        let rn_val = rn(insn);
        let rd_val = rd(insn);
        let opcode = (insn >> 11) & 0x1F;
        let (op, size_field) = match (opcode, u) {
            (0x10, false) => (Some(VecOp::Add), size),
            (0x10, true) => (Some(VecOp::Sub), size),
            (0x13, false) => (Some(VecOp::Mul), size),
            (0x12, false) => (Some(VecOp::Mla), size),
            (0x12, true) => (Some(VecOp::Mls), size),
            (0x19, false) => (
                Some(if size & 2 != 0 {
                    VecOp::Fmls
                } else {
                    VecOp::Fmla
                }),
                size & 1,
            ),
            (0x03, false) if size == 0 => (Some(VecOp::And), size),
            (0x03, false) if size == 2 => (Some(VecOp::Orr), size),
            (0x03, true) if size == 0 => (Some(VecOp::Eor), size),
            (0x1A, false) => (
                Some(if size & 2 != 0 {
                    VecOp::FSub
                } else {
                    VecOp::FAdd
                }),
                size & 1,
            ),
            (0x1B, true) if size & 2 == 0 => (Some(VecOp::FMul), size & 1),
            (0x1F, true) if size & 2 == 0 => (Some(VecOp::FDiv), size & 1),
            (0x1E, false) => (
                Some(if size & 2 != 0 {
                    VecOp::FMin
                } else {
                    VecOp::FMax
                }),
                size & 1,
            ),
            (0x18, false) => (
                Some(if size & 2 != 0 {
                    VecOp::FMinNm
                } else {
                    VecOp::FMaxNm
                }),
                size & 1,
            ),
            _ => (None, 0),
        };
        if let Some(op) = op {
            return Instruction::VecBin {
                op,
                size: size_field,
                q,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            };
        }
    }

    // MOVI (modified immediate): 0 Q op 011110 000 imm8hi cmode 0 1 imm8lo Rd
    if (insn & 0x9FF8_0C00) == 0x0F00_0400 {
        let imm8 = ((((insn >> 16) & 0x7) << 5) | ((insn >> 5) & 0x1F)) as u8;
        return Instruction::VecMovi {
            q: (insn >> 30) & 1 != 0,
            rd: rd(insn),
            imm8,
            cmode: ((insn >> 12) & 0xF) as u8,
            op: (insn >> 29) & 1 != 0,
        };
    }

    // DUP (element): copy from vector lane; DUP (general): copy from GPR.
    let dup_mask = insn & 0xBFE0_FC00;
    if dup_mask == 0x0E00_0400 || dup_mask == 0x0E00_0C00 {
        let imm5 = ((insn >> 16) & 0x1F) as u8;
        let to_gpr = dup_mask == 0x0E00_0C00;
        let q = (insn >> 30) & 1 != 0;
        if to_gpr {
            if imm5.count_ones() == 1 {
                let size = imm5.trailing_zeros() as u8;
                if size <= 3 {
                    return Instruction::VecDupGeneral {
                        q,
                        rd: rd(insn),
                        rn: rn(insn),
                        size,
                    };
                }
            }
        } else if imm5 != 0 {
            let size = imm5.trailing_zeros() as u8;
            if size <= 3 {
                let lane = imm5 >> (size + 1);
                if lane < (16 >> size) {
                    return Instruction::VecDupElement {
                        q,
                        rd: rd(insn),
                        rn: rn(insn),
                        size,
                        lane,
                    };
                }
            }
        }
    }

    // LD1/ST1 (single structure, no offset or post-index)
    if (insn & 0xBF20_F000) == 0x0C00_7000 {
        let q = (insn >> 30) & 1 != 0;
        let post = (insn >> 23) & 1 != 0;
        let load = (insn >> 22) & 1 != 0;
        let rm_val = ((insn >> 16) & 0x1F) as u8;
        let size = ((insn >> 10) & 3) as u8;
        let rt_val = rd(insn);
        let rn_val = rn(insn);
        return if load {
            Instruction::NeonLd1 {
                q,
                rt: rt_val,
                size,
                rn: rn_val,
                post,
                post_rm: rm_val,
            }
        } else {
            Instruction::NeonSt1 {
                q,
                rt: rt_val,
                size,
                rn: rn_val,
                post,
                post_rm: rm_val,
            }
        };
    }

    // ═══ Data processing — register ═══════════════════════════

    // Logical shifted register: sf opc 01010 shift N Rm imm6 Rn Rd
    if (insn >> 24) & 0x1F == 0b01010 {
        let is_sf = sf(insn);
        let opc = (insn >> 29) & 0x3;
        let sh = decode_shift((insn >> 22) & 3);
        let n = (insn >> 21) & 1;
        let rm_val = rm(insn);
        let amount = ((insn >> 10) & 0x3F) as u8;
        let rn_val = rn(insn);
        let rd_val = rd(insn);
        return match (opc, n) {
            (0, 0) => Instruction::AndReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (1, 0) => Instruction::OrrReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (2, 0) => Instruction::EorReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (3, 0) => Instruction::AndsReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (0, 1) => Instruction::BicReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (1, 1) => Instruction::OrnReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (2, 1) => Instruction::EonReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (3, 1) => Instruction::BicsReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            _ => Instruction::Unknown(insn),
        };
    }

    // Add/Sub shifted register: sf op S 01011 shift 0 Rm imm6 Rn Rd
    // Add/Sub extended register: sf op S 01011 0 01 Rm option imm3 Rn Rd
    if (insn >> 24) & 0x1F == 0b01011 {
        let is_sf = sf(insn);
        let op = (insn >> 30) & 1;
        let s = (insn >> 29) & 1;
        let rm_val = rm(insn);
        let rn_val = rn(insn);
        let rd_val = rd(insn);
        if (insn >> 21) & 1 != 0 {
            let option = (insn >> 13) & 7;
            let Some(extend) = decode_extend(option) else {
                return Instruction::Unknown(insn);
            };
            let amount = ((insn >> 10) & 7) as u8;
            return match (op, s) {
                (0, 0) => Instruction::AddExt {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    rm: rm_val,
                    extend,
                    amount,
                },
                (0, 1) => Instruction::AddsExt {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    rm: rm_val,
                    extend,
                    amount,
                },
                (1, 0) => Instruction::SubExt {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    rm: rm_val,
                    extend,
                    amount,
                },
                (1, 1) => Instruction::SubsExt {
                    sf: is_sf,
                    rd: rd_val,
                    rn: rn_val,
                    rm: rm_val,
                    extend,
                    amount,
                },
                _ => Instruction::Unknown(insn),
            };
        }
        let sh = decode_shift((insn >> 22) & 3);
        let amount = ((insn >> 10) & 0x3F) as u8;
        return match (op, s) {
            (0, 0) => Instruction::AddReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (0, 1) => Instruction::AddsReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (1, 0) => Instruction::SubReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            (1, 1) => Instruction::SubsReg {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                shift: sh,
                amount,
            },
            _ => Instruction::Unknown(insn),
        };
    }

    // One-source data processing: sf 10 11010110 opcode 000000 Rn Rd
    if (insn >> 16) & 0x7FFF == 0x5AC0 {
        let opcode = (insn >> 10) & 0x3F;
        let op = match opcode {
            0 => Some(OneSourceOp::Rbit),
            1 => Some(OneSourceOp::Rev16),
            2 => Some(OneSourceOp::Rev32),
            3 => Some(OneSourceOp::Rev),
            4 => Some(OneSourceOp::Clz),
            5 => Some(OneSourceOp::Cls),
            _ => None,
        };
        if let Some(op) = op {
            return Instruction::OneSource {
                op,
                sf: sf(insn),
                rd: rd(insn),
                rn: rn(insn),
            };
        }
    }

    // Conditional select: sf op 11010100 Rm cond 0 op2 Rn Rd
    if (insn & 0x1FE0_0000) == 0x1A80_0000 {
        return Instruction::CondSelect {
            sf: sf(insn),
            op: (insn >> 30) & 1 != 0,
            op2: (insn >> 10) & 1 != 0,
            cond: decode_cond((insn >> 12) & 0xF),
            rd: rd(insn),
            rn: rn(insn),
            rm: rm(insn),
        };
    }

    // Conditional compare: sf op 1 11010010 Rm/imm5 cond 0 imm1 Rn 0 nzcv
    if (insn & 0x3FE0_0410) == 0x3A40_0000 {
        let immediate = (insn >> 11) & 1 != 0;
        return Instruction::CondCompare {
            sf: sf(insn),
            op: (insn >> 30) & 1 != 0,
            immediate,
            cond: decode_cond((insn >> 12) & 0xF),
            rn: rn(insn),
            operand: ((insn >> 16) & 0x1F) as u8,
            nzcv: (insn & 0xF) as u8,
        };
    }

    // Data processing 2-source: sf 0 S 11010110 Rm opcode Rn Rd
    if (insn >> 21) & 0xFF == 0b11010110 {
        let is_sf = sf(insn);
        let rm_val = rm(insn);
        let opcode2 = (insn >> 10) & 0x3F;
        let rn_val = rn(insn);
        let rd_val = rd(insn);
        return match opcode2 {
            0b000010 => Instruction::Udiv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            0b000011 => Instruction::Sdiv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            0b001000 => Instruction::Lslv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            0b001001 => Instruction::Lsrv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            0b001010 => Instruction::Asrv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            0b001011 => Instruction::Rorv {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            _ => Instruction::Unknown(insn),
        };
    }

    // Data processing 3-source: sf op54 11011 op31 Rm o0 Ra Rn Rd
    if (insn >> 24) & 0x1F == 0b11011 && (insn >> 29) & 0x3 == 0 {
        let is_sf = sf(insn);
        let op31 = (insn >> 21) & 0x7;
        let o0 = (insn >> 15) & 1;
        let ra = ((insn >> 10) & 0x1F) as u8;
        let rm_val = rm(insn);
        let rn_val = rn(insn);
        let rd_val = rd(insn);
        return match (op31, o0, is_sf) {
            (0, 0, _) => Instruction::Madd {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (0, 1, _) => Instruction::Msub {
                sf: is_sf,
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (1, 0, true) => Instruction::Smaddl {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (1, 1, true) => Instruction::Smsubl {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (2, 0, true) => Instruction::Smulh {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            (5, 0, true) => Instruction::Umaddl {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (5, 1, true) => Instruction::Umsubl {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
                ra,
            },
            (6, 0, true) => Instruction::Umulh {
                rd: rd_val,
                rn: rn_val,
                rm: rm_val,
            },
            _ => Instruction::Unknown(insn),
        };
    }

    Instruction::Unknown(insn)
}

impl Instruction {
    /// Whether this instruction accesses the FP/SIMD register file (subject
    /// to CPACR_EL1.FPEN trapping at EL0).
    pub fn is_fp_simd(&self) -> bool {
        matches!(
            self,
            Instruction::Fp3 { .. }
                | Instruction::FpFma { .. }
                | Instruction::Fp1 { .. }
                | Instruction::FpMovReg { .. }
                | Instruction::FpMovImm { .. }
                | Instruction::FpMovGpr { .. }
                | Instruction::FpCvtPrecision { .. }
                | Instruction::FpCvtInt { .. }
                | Instruction::FpCvtFp { .. }
                | Instruction::FpCompare { .. }
                | Instruction::FpCsel { .. }
                | Instruction::FpLdr { .. }
                | Instruction::FpStr { .. }
                | Instruction::FpLdp { .. }
                | Instruction::FpStp { .. }
                | Instruction::VecBin { .. }
                | Instruction::VecMovi { .. }
                | Instruction::VecDupElement { .. }
                | Instruction::VecDupGeneral { .. }
                | Instruction::NeonLd1 { .. }
                | Instruction::NeonSt1 { .. }
        )
    }
}
