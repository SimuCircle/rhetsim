//! AArch64 decoded instruction types.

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
