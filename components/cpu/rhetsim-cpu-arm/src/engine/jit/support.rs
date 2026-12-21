//! Instruction support filters for the AArch64 JIT frontend.

use crate::isa::decode::{Instruction, ShiftType};
use crate::isa::sysreg::{
    SYSREG_DAIF, SYSREG_ELR_EL1, SYSREG_NZCV, SYSREG_SPSR_EL1, SYSREG_VBAR_EL1,
};

pub(super) fn is_supported(insn: Instruction) -> bool {
    match insn {
        Instruction::AddImm { .. }
        | Instruction::SubImm { .. }
        | Instruction::AddsImm { .. }
        | Instruction::SubsImm { .. }
        | Instruction::MovZ { .. }
        | Instruction::MovK { .. }
        | Instruction::MovN { .. }
        | Instruction::AndImm { .. }
        | Instruction::OrrImm { .. }
        | Instruction::EorImm { .. }
        | Instruction::AndsImm { .. }
        | Instruction::Madd { .. }
        | Instruction::Msub { .. }
        | Instruction::Sdiv { .. }
        | Instruction::Udiv { .. }
        | Instruction::Lslv { .. }
        | Instruction::Lsrv { .. }
        | Instruction::Asrv { .. }
        | Instruction::LdrImm { .. }
        | Instruction::StrImm { .. }
        | Instruction::LdrLit { .. }
        | Instruction::Ldp { .. }
        | Instruction::Stp { .. }
        | Instruction::LdrbImm { .. }
        | Instruction::StrbImm { .. }
        | Instruction::LdrhImm { .. }
        | Instruction::StrhImm { .. }
        | Instruction::LdrswImm { .. }
        | Instruction::B { .. }
        | Instruction::Bl { .. }
        | Instruction::Br { .. }
        | Instruction::Blr { .. }
        | Instruction::Ret { .. }
        | Instruction::BCond { .. }
        | Instruction::Cbz { .. }
        | Instruction::Cbnz { .. }
        | Instruction::Svc { .. }
        | Instruction::Nop
        | Instruction::Wfi
        | Instruction::Eret
        | Instruction::Adr { .. }
        | Instruction::Adrp { .. } => true,
        Instruction::Mrs { sysreg, .. } | Instruction::Msr { sysreg, .. } => {
            supported_sysreg(sysreg)
        }
        Instruction::AddReg { shift, .. }
        | Instruction::SubReg { shift, .. }
        | Instruction::AddsReg { shift, .. }
        | Instruction::SubsReg { shift, .. }
        | Instruction::AndReg { shift, .. }
        | Instruction::OrrReg { shift, .. }
        | Instruction::EorReg { shift, .. } => shift != ShiftType::Ror,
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
        | Instruction::Atomic { .. }
        | Instruction::Cas { .. }
        | Instruction::Ldapr { .. } => true,
        Instruction::CacheOp { crm, .. } => crm != 5 && crm != 1,
        _ => false,
    }
}

fn supported_sysreg(sysreg: u16) -> bool {
    matches!(
        sysreg,
        SYSREG_NZCV | SYSREG_DAIF | SYSREG_VBAR_EL1 | SYSREG_ELR_EL1 | SYSREG_SPSR_EL1
    )
}

pub(super) fn is_block_end(insn: Instruction) -> bool {
    matches!(
        insn,
        Instruction::B { .. }
            | Instruction::Bl { .. }
            | Instruction::Br { .. }
            | Instruction::Blr { .. }
            | Instruction::Ret { .. }
            | Instruction::BCond { .. }
            | Instruction::Cbz { .. }
            | Instruction::Cbnz { .. }
            | Instruction::Svc { .. }
            | Instruction::Eret
            | Instruction::Wfi
    )
}
