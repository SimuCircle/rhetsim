//! AArch64 system-register encodings and EL1 register file.

use crate::isa::arch::ExceptionLevel;

pub const SYSREG_NZCV: u16 = 0xDA10;
pub const SYSREG_DAIF: u16 = 0xDA11;
pub const SYSREG_SPSEL: u16 = 0xC210;
pub const SYSREG_CURRENTEL: u16 = 0xC212;
pub const SYSREG_VBAR_EL1: u16 = 0xC600;
pub const SYSREG_ELR_EL1: u16 = 0xC201;
pub const SYSREG_SPSR_EL1: u16 = 0xC200;
pub const SYSREG_ESR_EL1: u16 = 0xC290;
pub const SYSREG_FAR_EL1: u16 = 0xC300;
pub const SYSREG_SCTLR_EL1: u16 = 0xC080;
pub const SYSREG_CPACR_EL1: u16 = 0xC082;
pub const SYSREG_TTBR0_EL1: u16 = 0xC100;
pub const SYSREG_TTBR1_EL1: u16 = 0xC101;
pub const SYSREG_TCR_EL1: u16 = 0xC102;
pub const SYSREG_MAIR_EL1: u16 = 0xC510;
pub const SYSREG_CONTEXTIDR_EL1: u16 = 0xC681;
pub const SYSREG_TPIDR_EL1: u16 = 0xC684;
pub const SYSREG_TPIDR_EL0: u16 = 0xDE82;
pub const SYSREG_TPIDRRO_EL0: u16 = 0xDE83;
pub const SYSREG_MIDR_EL1: u16 = 0xC000;
pub const SYSREG_MPIDR_EL1: u16 = 0xC005;
pub const SYSREG_REVIDR_EL1: u16 = 0xC006;
pub const SYSREG_CTR_EL0: u16 = 0xD801;
pub const SYSREG_CNTFRQ_EL0: u16 = 0xDF00;
pub const SYSREG_CNTPCT_EL0: u16 = 0xDF01;
pub const SYSREG_CNTVCT_EL0: u16 = 0xDF02;
pub const SYSREG_CNTP_TVAL_EL0: u16 = 0xDF10;
pub const SYSREG_CNTP_CTL_EL0: u16 = 0xDF11;
pub const SYSREG_CNTP_CVAL_EL0: u16 = 0xDF12;
pub const SYSREG_CNTV_TVAL_EL0: u16 = 0xDF18;
pub const SYSREG_CNTV_CTL_EL0: u16 = 0xDF19;
pub const SYSREG_CNTV_CVAL_EL0: u16 = 0xDF1A;
pub const SYSREG_CNTKCTL_EL1: u16 = 0xC708;
pub const SYSREG_SP_EL0: u16 = 0xC208;
pub const SYSREG_SP_EL1: u16 = 0xE208;
pub const SYSREG_MDSCR_EL1: u16 = 0x8012;
pub const SYSREG_OSLAR_EL1: u16 = 0x8084;
pub const SYSREG_OSLSR_EL1: u16 = 0x808C;
pub const SYSREG_OSDLR_EL1: u16 = 0x809C;
pub const SYSREG_PAR_EL1: u16 = 0xC3A0;
pub const SYSREG_CLIDR_EL1: u16 = 0xC801;
pub const SYSREG_DCZID_EL0: u16 = 0xD807;
pub const SYSREG_CNTPCTSS_EL0: u16 = 0xDF05;
pub const SYSREG_CNTVCTSS_EL0: u16 = 0xDF06;
// Armv8 identification registers (read-only).
pub const SYSREG_ID_PFR0_EL1: u16 = 0xC008;
pub const SYSREG_ID_PFR1_EL1: u16 = 0xC009;
pub const SYSREG_ID_DFR0_EL1: u16 = 0xC00A;
pub const SYSREG_ID_MMFR0_EL1: u16 = 0xC00C;
pub const SYSREG_ID_MMFR1_EL1: u16 = 0xC00D;
pub const SYSREG_ID_MMFR2_EL1: u16 = 0xC00E;
pub const SYSREG_ID_MMFR3_EL1: u16 = 0xC00F;
pub const SYSREG_ID_ISAR0_EL1: u16 = 0xC010;
pub const SYSREG_ID_ISAR1_EL1: u16 = 0xC011;
pub const SYSREG_ID_ISAR2_EL1: u16 = 0xC012;
pub const SYSREG_ID_ISAR3_EL1: u16 = 0xC013;
pub const SYSREG_ID_ISAR4_EL1: u16 = 0xC014;
pub const SYSREG_ID_ISAR5_EL1: u16 = 0xC015;
pub const SYSREG_ID_MMFR4_EL1: u16 = 0xC016;
pub const SYSREG_ID_ISAR6_EL1: u16 = 0xC017;
pub const SYSREG_MVFR0_EL1: u16 = 0xC018;
pub const SYSREG_MVFR1_EL1: u16 = 0xC019;
pub const SYSREG_MVFR2_EL1: u16 = 0xC01A;
pub const SYSREG_ID_PFR2_EL1: u16 = 0xC01C;
pub const SYSREG_ID_DFR1_EL1: u16 = 0xC01D;
pub const SYSREG_ID_MMFR5_EL1: u16 = 0xC01E;
pub const SYSREG_ID_AA64PFR0_EL1: u16 = 0xC020;
pub const SYSREG_ID_AA64PFR1_EL1: u16 = 0xC021;
pub const SYSREG_ID_AA64ZFR0_EL1: u16 = 0xC024;
pub const SYSREG_ID_AA64SMFR0_EL1: u16 = 0xC025;
pub const SYSREG_ID_AA64DFR0_EL1: u16 = 0xC028;
pub const SYSREG_ID_AA64DFR1_EL1: u16 = 0xC029;
pub const SYSREG_ID_AA64ISAR0_EL1: u16 = 0xC030;
pub const SYSREG_ID_AA64ISAR1_EL1: u16 = 0xC031;
pub const SYSREG_ID_AA64ISAR2_EL1: u16 = 0xC032;
pub const SYSREG_ID_AA64MMFR0_EL1: u16 = 0xC038;
pub const SYSREG_ID_AA64MMFR1_EL1: u16 = 0xC039;
pub const SYSREG_ID_AA64MMFR2_EL1: u16 = 0xC03A;
pub const SYSREG_GMID_EL1: u16 = 0xC804;
pub const SYSREG_SMIDR_EL1: u16 = 0xC806;
pub const SYSREG_FPSR: u16 = 0xDA20;
pub const SYSREG_FPCR: u16 = 0xDA21;
pub const SYSREG_ICC_IAR1: u16 = 0xC660;
pub const SYSREG_ICC_PMR: u16 = 0xC230;
pub const SYSREG_ICC_EOIR1: u16 = 0xC661;
pub const SYSREG_ICC_BPR1: u16 = 0xC663;
pub const SYSREG_ICC_IGRPEN1: u16 = 0xC667;
pub const SYSREG_ICC_CTLR_EL1: u16 = 0xC664;
pub const SYSREG_ICC_SRE_EL1: u16 = 0xC665;
pub const SYSREG_ICC_AP1R0_EL1: u16 = 0xC648;
pub const SYSREG_ICC_DIR_EL1: u16 = 0xC659;
pub const SYSREG_ICC_RPR_EL1: u16 = 0xC65B;
pub const SYSREG_ICC_SGI1R_EL1: u16 = 0xC65D;

pub const DEFAULT_CNTFRQ: u64 = 62_500_000;

/// Decoded MSR/MRS system-register identifier fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SysRegFields {
    pub op0: u8,
    pub op1: u8,
    pub crn: u8,
    pub crm: u8,
    pub op2: u8,
}

pub fn fields(encoding: u16) -> SysRegFields {
    SysRegFields {
        op0: ((encoding >> 14) & 0x3) as u8,
        op1: ((encoding >> 11) & 0x7) as u8,
        crn: ((encoding >> 7) & 0xF) as u8,
        crm: ((encoding >> 3) & 0xF) as u8,
        op2: (encoding & 0x7) as u8,
    }
}

/// ESR_EL1 ISS for EC=0x18 (trapped MSR/MRS/system instruction).
pub fn trapped_sysreg_iss(encoding: u16, rt: u8, is_read: bool) -> u64 {
    let f = fields(encoding);
    ((f.op0 as u64) << 20)
        | ((f.op1 as u64) << 14)
        | ((f.crn as u64) << 10)
        | ((rt as u64) << 5)
        | ((f.crm as u64) << 1)
        | u64::from(is_read)
}

/// EL1/EL0 system register storage.
#[derive(Debug, Clone)]
pub struct SysRegFile {
    pub sctlr_el1: u64,
    pub ttbr0_el1: u64,
    pub ttbr1_el1: u64,
    pub tcr_el1: u64,
    pub mair_el1: u64,
    pub vbar_el1: u64,
    pub esr_el1: u64,
    pub far_el1: u64,
    pub elr_el1: u64,
    pub spsr_el1: u64,
    pub cpacr_el1: u64,
    pub contextidr_el1: u64,
    pub tpidr_el0: u64,
    pub tpidr_el1: u64,
    pub tpidrro_el0: u64,
    pub cntfrq_el0: u64,
    /// Raw ENABLE/IMASK bits; ISTATUS is generated on read.
    pub cntp_ctl_el0: u64,
    pub cntp_cval_el0: u64,
    pub cntv_ctl_el0: u64,
    pub cntv_cval_el0: u64,
    pub cntkctl_el1: u64,
    pub midr_el1: u64,
    pub mpidr_el1: u64,
    pub revidr_el1: u64,
    pub ctr_el0: u64,
    pub mdscr_el1: u64,
    pub par_el1: u64,
}

impl Default for SysRegFile {
    fn default() -> Self {
        Self::new()
    }
}

impl SysRegFile {
    pub fn new() -> Self {
        Self {
            sctlr_el1: 0,
            ttbr0_el1: 0,
            ttbr1_el1: 0,
            tcr_el1: 0,
            mair_el1: 0,
            vbar_el1: 0,
            esr_el1: 0,
            far_el1: 0,
            elr_el1: 0,
            spsr_el1: 0,
            cpacr_el1: 0,
            contextidr_el1: 0,
            tpidr_el0: 0,
            tpidr_el1: 0,
            tpidrro_el0: 0,
            cntfrq_el0: DEFAULT_CNTFRQ,
            cntp_ctl_el0: 0,
            cntp_cval_el0: 0,
            cntv_ctl_el0: 0,
            cntv_cval_el0: 0,
            cntkctl_el1: 0,
            midr_el1: 0x410F_D030,
            mpidr_el1: 0x8000_0000,
            revidr_el1: 0,
            ctr_el0: 0x8444_C004,
            mdscr_el1: 0,
            par_el1: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn set_mpidr_hart(&mut self, hart: u32) {
        self.mpidr_el1 = 0x8000_0000 | (hart as u64);
    }

    pub fn is_known(&self, encoding: u16) -> bool {
        self.read_plain(encoding).is_some()
            || Self::is_timer(encoding)
            || Self::is_icc(encoding)
            || encoding == SYSREG_FPCR
            || encoding == SYSREG_FPSR
    }

    pub fn is_timer(encoding: u16) -> bool {
        matches!(
            encoding,
            SYSREG_CNTFRQ_EL0
                | SYSREG_CNTPCT_EL0
                | SYSREG_CNTVCT_EL0
                | SYSREG_CNTP_TVAL_EL0
                | SYSREG_CNTP_CTL_EL0
                | SYSREG_CNTP_CVAL_EL0
                | SYSREG_CNTV_TVAL_EL0
                | SYSREG_CNTV_CTL_EL0
                | SYSREG_CNTV_CVAL_EL0
                | SYSREG_CNTKCTL_EL1
                | SYSREG_CNTPCTSS_EL0
                | SYSREG_CNTVCTSS_EL0
        )
    }

    pub fn is_icc(encoding: u16) -> bool {
        matches!(
            encoding,
            SYSREG_ICC_IAR1
                | SYSREG_ICC_PMR
                | SYSREG_ICC_EOIR1
                | SYSREG_ICC_BPR1
                | SYSREG_ICC_IGRPEN1
                | SYSREG_ICC_CTLR_EL1
                | SYSREG_ICC_SRE_EL1
                | SYSREG_ICC_AP1R0_EL1
                | SYSREG_ICC_DIR_EL1
                | SYSREG_ICC_RPR_EL1
                | SYSREG_ICC_SGI1R_EL1
        )
    }

    /// Whether an implemented system register can be accessed at `el`.
    pub fn access_allowed(&self, encoding: u16, el: ExceptionLevel, is_write: bool) -> bool {
        if el == ExceptionLevel::El1 {
            return true;
        }
        match encoding {
            SYSREG_NZCV | SYSREG_DAIF | SYSREG_TPIDR_EL0 | SYSREG_CURRENTEL | SYSREG_SP_EL0 => {
                !(encoding == SYSREG_CURRENTEL && is_write)
            }
            SYSREG_FPSR | SYSREG_FPCR => (self.cpacr_el1 >> 20) & 3 == 3,
            SYSREG_TPIDRRO_EL0 => !is_write,
            SYSREG_CNTFRQ_EL0 => !is_write,
            SYSREG_CNTPCT_EL0 => !is_write && self.cntkctl_el1 & (1 << 0) != 0,
            SYSREG_CNTVCT_EL0 => !is_write && self.cntkctl_el1 & (1 << 1) != 0,
            SYSREG_CNTP_TVAL_EL0 | SYSREG_CNTP_CTL_EL0 | SYSREG_CNTP_CVAL_EL0 => {
                self.cntkctl_el1 & (1 << 9) != 0
            }
            SYSREG_CNTV_TVAL_EL0 | SYSREG_CNTV_CTL_EL0 | SYSREG_CNTV_CVAL_EL0 => {
                self.cntkctl_el1 & (1 << 8) != 0
            }
            _ => false,
        }
    }

    pub fn read_plain(&self, encoding: u16) -> Option<u64> {
        Some(match encoding {
            SYSREG_SCTLR_EL1 => self.sctlr_el1,
            SYSREG_TTBR0_EL1 => self.ttbr0_el1,
            SYSREG_TTBR1_EL1 => self.ttbr1_el1,
            SYSREG_TCR_EL1 => self.tcr_el1,
            SYSREG_MAIR_EL1 => self.mair_el1,
            SYSREG_VBAR_EL1 => self.vbar_el1,
            SYSREG_ESR_EL1 => self.esr_el1,
            SYSREG_FAR_EL1 => self.far_el1,
            SYSREG_ELR_EL1 => self.elr_el1,
            SYSREG_SPSR_EL1 => self.spsr_el1,
            SYSREG_CPACR_EL1 => self.cpacr_el1,
            SYSREG_CONTEXTIDR_EL1 => self.contextidr_el1,
            SYSREG_TPIDR_EL0 => self.tpidr_el0,
            SYSREG_TPIDR_EL1 => self.tpidr_el1,
            SYSREG_TPIDRRO_EL0 => self.tpidrro_el0,
            SYSREG_CNTFRQ_EL0 => self.cntfrq_el0,
            SYSREG_CNTKCTL_EL1 => self.cntkctl_el1,
            SYSREG_MIDR_EL1 => self.midr_el1,
            SYSREG_MPIDR_EL1 => self.mpidr_el1,
            SYSREG_REVIDR_EL1 => self.revidr_el1,
            SYSREG_CTR_EL0 => self.ctr_el0,
            SYSREG_MDSCR_EL1 => self.mdscr_el1,
            SYSREG_PAR_EL1 => self.par_el1,
            SYSREG_CLIDR_EL1 => 0,
            SYSREG_OSLAR_EL1 | SYSREG_OSLSR_EL1 | SYSREG_OSDLR_EL1 => 0,
            SYSREG_DCZID_EL0 => 4,
            SYSREG_ID_AA64PFR0_EL1 => 0x0000_0000_0000_0011,
            SYSREG_ID_AA64PFR1_EL1 => 0,
            SYSREG_ID_AA64ZFR0_EL1 => 0,
            SYSREG_ID_AA64SMFR0_EL1 => 0,
            SYSREG_ID_AA64DFR0_EL1 => 0x0000_0000_0000_0060,
            SYSREG_ID_AA64DFR1_EL1 => 0,
            SYSREG_ID_AA64ISAR0_EL1 => 0,
            SYSREG_ID_AA64ISAR1_EL1 => 0,
            SYSREG_ID_AA64ISAR2_EL1 => 0,
            SYSREG_ID_AA64MMFR0_EL1 => 0x0000_0000_0000_0025,
            SYSREG_ID_AA64MMFR1_EL1 => 0,
            SYSREG_ID_AA64MMFR2_EL1 => 0,
            SYSREG_ID_PFR0_EL1 | SYSREG_ID_PFR1_EL1 | SYSREG_ID_DFR0_EL1 | SYSREG_ID_DFR1_EL1
            | SYSREG_ID_PFR2_EL1 | SYSREG_ID_MMFR0_EL1 | SYSREG_ID_MMFR1_EL1
            | SYSREG_ID_MMFR2_EL1 | SYSREG_ID_MMFR3_EL1 | SYSREG_ID_MMFR4_EL1
            | SYSREG_ID_MMFR5_EL1 | SYSREG_ID_ISAR0_EL1 | SYSREG_ID_ISAR1_EL1
            | SYSREG_ID_ISAR2_EL1 | SYSREG_ID_ISAR3_EL1 | SYSREG_ID_ISAR4_EL1
            | SYSREG_ID_ISAR5_EL1 | SYSREG_ID_ISAR6_EL1 | SYSREG_MVFR0_EL1 | SYSREG_MVFR1_EL1
            | SYSREG_MVFR2_EL1 | SYSREG_GMID_EL1 | SYSREG_SMIDR_EL1 => 0,
            _ => return None,
        })
    }

    pub fn write_plain(&mut self, encoding: u16, value: u64) -> bool {
        match encoding {
            SYSREG_SCTLR_EL1 => self.sctlr_el1 = value,
            SYSREG_TTBR0_EL1 => self.ttbr0_el1 = value,
            SYSREG_TTBR1_EL1 => self.ttbr1_el1 = value,
            SYSREG_TCR_EL1 => self.tcr_el1 = value,
            SYSREG_MAIR_EL1 => self.mair_el1 = value,
            SYSREG_VBAR_EL1 => self.vbar_el1 = value & !0x7FF,
            SYSREG_ESR_EL1 => self.esr_el1 = value & 0xFFFF_FFFF,
            SYSREG_FAR_EL1 => self.far_el1 = value,
            SYSREG_ELR_EL1 => self.elr_el1 = value,
            SYSREG_SPSR_EL1 => self.spsr_el1 = value,
            SYSREG_CPACR_EL1 => self.cpacr_el1 = value,
            SYSREG_CONTEXTIDR_EL1 => self.contextidr_el1 = value,
            SYSREG_TPIDR_EL0 => self.tpidr_el0 = value,
            SYSREG_TPIDR_EL1 => self.tpidr_el1 = value,
            SYSREG_TPIDRRO_EL0 => self.tpidrro_el0 = value,
            SYSREG_CNTFRQ_EL0 => self.cntfrq_el0 = value & 0xFFFF_FFFF,
            SYSREG_CNTKCTL_EL1 => self.cntkctl_el1 = value,
            SYSREG_CNTP_CTL_EL0 => self.cntp_ctl_el0 = value & 0x3,
            SYSREG_CNTP_CVAL_EL0 => self.cntp_cval_el0 = value,
            SYSREG_CNTV_CTL_EL0 => self.cntv_ctl_el0 = value & 0x3,
            SYSREG_CNTV_CVAL_EL0 => self.cntv_cval_el0 = value,
            SYSREG_MDSCR_EL1 => self.mdscr_el1 = value,
            SYSREG_OSLAR_EL1 | SYSREG_OSDLR_EL1 => {}
            SYSREG_PAR_EL1 => self.par_el1 = value,
            _ => return false,
        }
        true
    }
}
