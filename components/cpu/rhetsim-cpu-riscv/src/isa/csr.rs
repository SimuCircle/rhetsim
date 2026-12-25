//! RISC-V CSR file — M-mode and S-mode

use crate::pmp;
use crate::profile::{IsaExtensions, RiscvCpuType};

// ── CSR addresses ─────────────────────────────────────────────

// Vector extension (RVV 1.0)
pub const VSTART: u16 = 0x008;
pub const VXSAT: u16 = 0x009;
pub const VXRM: u16 = 0x00A;
pub const VCSR: u16 = 0x00F;
pub const VL: u16 = 0xC20;
pub const VTYPE: u16 = 0xC21;
pub const VLENB: u16 = 0xC22;
/// VLEN of the vector unit in bits (K230 C908: 128-bit).
pub const VLEN_BITS: u64 = 128;
/// `VLENB` = VLEN / 8 bytes.
pub const VLENB_VALUE: u64 = VLEN_BITS / 8;

// S-mode
pub const SSTATUS: u16 = 0x100;
pub const SIE: u16 = 0x104;
pub const STVEC: u16 = 0x105;
pub const SSCRATCH: u16 = 0x140;
pub const SEPC: u16 = 0x141;
pub const SCAUSE: u16 = 0x142;
pub const STVAL: u16 = 0x143;
pub const SIP: u16 = 0x144;
pub const SATP: u16 = 0x180;
/// Sstc supervisor timer compare (RV64: 64-bit CSR).
pub const STIMECMP: u16 = 0x14D;

// AIA CSRs. We do not implement AIA; these reads must trap so OpenSBI's
// feature probe does not enable the AIA interrupt path (which would read
// MTOPI and silently skip MSIP processing).
pub const STOPI: u16 = 0xDB0;
pub const MTOPI: u16 = 0xFB0;

// Sdtrig debug trigger CSRs. The trigger module is not implemented, so per
// the privileged spec these must be read-only zero (reads return 0, writes
// are ignored). Guests such as riscv-tests rv64mi-p-breakpoint probe the
// readback and take their no-trigger path; trapping here would be wrong.
pub const TSELECT: u16 = 0x7A0;
pub const TDATA1: u16 = 0x7A1;
pub const TDATA2: u16 = 0x7A2;
pub const TDATA3: u16 = 0x7A3;
pub const TINFO: u16 = 0x7A4;
pub const TCONTROL: u16 = 0x7A5;

// M-mode
pub const MSTATUS: u16 = 0x300;
pub const MISA: u16 = 0x301;
pub const MEDELEG: u16 = 0x302;
pub const MIDELEG: u16 = 0x303;
pub const MIE: u16 = 0x304;
pub const MTVEC: u16 = 0x305;
pub const MCOUNTEREN: u16 = 0x306;
pub const MSCRATCH: u16 = 0x340;
pub const MEPC: u16 = 0x341;
pub const MCAUSE: u16 = 0x342;
pub const MTVAL: u16 = 0x343;
pub const MIP: u16 = 0x344;
pub const MCOUNTINHIBIT: u16 = 0x320;
pub const MHPMEVENT3: u16 = 0x323;
pub const MHPMCOUNTER3: u16 = 0xB03;

// PMP / Smepmp
pub const PMPCFG0: u16 = 0x3A0;
pub const PMPCFG1: u16 = 0x3A1;
pub const PMPCFG2: u16 = 0x3A2;
pub const PMPCFG3: u16 = 0x3A3;
pub const PMPADDR0: u16 = 0x3B0;
pub const MSECCFG: u16 = 0x747;
pub const MSECCFGH: u16 = 0x757;
/// Sstc machine environment configuration (`menvcfg.STCE` gates S-mode
/// access to `STIMECMP`).
pub const MENVCFG: u16 = 0x30A;
pub const MENVCFGH: u16 = 0x31A;
pub const MENVCFG_STCE: u64 = 1 << 63;

// Counters (M-mode)
pub const MCYCLE: u16 = 0xB00;
pub const MINSTRET: u16 = 0xB02;

// Counters (S/U-mode readable)
pub const CYCLE: u16 = 0xC00;
pub const TIME: u16 = 0xC01;
pub const INSTRET: u16 = 0xC02;

// Machine info (read-only)
pub const MVENDORID: u16 = 0xF11;
pub const MARCHID: u16 = 0xF12;
pub const MIMPID: u16 = 0xF13;
pub const MHARTID: u16 = 0xF14;

// S-mode counter enable
pub const SCOUNTEREN: u16 = 0x106;
/// Sscofpmf: supervisor counter-overflow view.
pub const SCOUNTOVF: u16 = 0xDA0;

// Floating-point CSRs
pub const FFLAGS: u16 = 0x001;
pub const FRM: u16 = 0x002;
pub const FCSR: u16 = 0x003;

// ── mstatus bit positions ─────────────────────────────────────

pub const MSTATUS_SIE: u64 = 1 << 1;
pub const MSTATUS_MIE: u64 = 1 << 3;
pub const MSTATUS_SPIE: u64 = 1 << 5;
pub const MSTATUS_MPIE: u64 = 1 << 7;
pub const MSTATUS_SPP: u64 = 1 << 8;
pub const MSTATUS_MPP_MASK: u64 = 3 << 11;
pub const MSTATUS_MPP_M: u64 = 3 << 11;
pub const MSTATUS_FS_MASK: u64 = 3 << 13;
pub const MSTATUS_FS_INITIAL: u64 = 1 << 13;
pub const MSTATUS_FS_DIRTY: u64 = 3 << 13;
/// Vector state status (Off/Initial/Clean/Dirty).
pub const MSTATUS_VS_MASK: u64 = 3 << 9;
pub const MSTATUS_VS_INITIAL: u64 = 1 << 9;
pub const MSTATUS_VS_CLEAN: u64 = 2 << 9;
pub const MSTATUS_VS_DIRTY: u64 = 3 << 9;
pub const MSTATUS_MPRV: u64 = 1 << 17;
pub const MSTATUS_SUM: u64 = 1 << 18;
pub const MSTATUS_MXR: u64 = 1 << 19;
pub const MSTATUS_TVM: u64 = 1 << 20;
pub const MSTATUS_TW: u64 = 1 << 21;
pub const MSTATUS_TSR: u64 = 1 << 22;
/// mstatus.UXL (RV64): 2 = 64-bit user XLEN.
pub const MSTATUS_UXL_MASK: u64 = 3 << 32;
pub const MSTATUS_UXL_64: u64 = 2 << 32;
/// mstatus.SXL (RV64): 2 = 64-bit supervisor XLEN (read-only).
pub const MSTATUS_SXL_MASK: u64 = 3 << 34;
pub const MSTATUS_SXL_64: u64 = 2 << 34;

/// Derived read-only summary bit: set when FS, VS or XS is Dirty.
const MSTATUS_SD: u64 = 1 << 63;

/// Exceptions that can be delegated through `medeleg` on this hart.
const MEDELEG_BASE: u64 = (1 << 1) // instruction access fault
    | (1 << 2) // illegal instruction
    | (1 << 3) // breakpoint
    | (1 << 4) // load address misaligned
    | (1 << 5) // load access fault
    | (1 << 6) // store/AMO address misaligned
    | (1 << 7) // store/AMO access fault
    | (1 << 8) // environment call from U-mode
    | (1 << 9) // environment call from S-mode
    | (1 << 12) // instruction page fault
    | (1 << 13) // load page fault
    | (1 << 15); // store/AMO page fault

const MSTATUS_WRITABLE: u64 = MSTATUS_SIE
    | MSTATUS_MIE
    | MSTATUS_SPIE
    | MSTATUS_MPIE
    | MSTATUS_SPP
    | MSTATUS_MPP_MASK
    | MSTATUS_VS_MASK
    | MSTATUS_FS_MASK
    | MSTATUS_MPRV
    | MSTATUS_SUM
    | MSTATUS_MXR
    | MSTATUS_TVM
    | MSTATUS_TW
    | MSTATUS_TSR;

const SSTATUS_MASK: u64 = MSTATUS_SIE
    | MSTATUS_SPIE
    | MSTATUS_SPP
    | MSTATUS_VS_MASK
    | (3 << 13)
    | (3 << 15)
    | MSTATUS_SUM
    | MSTATUS_MXR
    | MSTATUS_UXL_MASK
    | (1u64 << 63);

const SSTATUS_WRITABLE: u64 = MSTATUS_SIE
    | MSTATUS_SPIE
    | MSTATUS_SPP
    | MSTATUS_VS_MASK
    | MSTATUS_FS_MASK
    | MSTATUS_SUM
    | MSTATUS_MXR;

/// Vector CSRs are only accessible while the vector unit is on
/// (`mstatus.VS != Off`); a disabled access raises an illegal instruction
/// that the RT-Smart trap handler recovers by enabling VS and retrying.
pub fn is_vector_csr(addr: u16) -> bool {
    matches!(addr, VSTART | VXSAT | VXRM | VCSR | VL | VTYPE | VLENB)
}

// ── mie/mip bit positions ─────────────────────────────────────

pub const MIP_SSIP: u64 = 1 << 1;
pub const MIP_MSIP: u64 = 1 << 3;
pub const MIP_STIP: u64 = 1 << 5;
pub const MIP_MTIP: u64 = 1 << 7;
pub const MIP_SEIP: u64 = 1 << 9;
pub const MIP_MEIP: u64 = 1 << 11;
/// Sscofpmf local counter overflow interrupt.
pub const MIP_LCOFI: u64 = 1 << 13;

const SIE_MASK: u64 = MIP_SSIP | MIP_STIP | MIP_SEIP | MIP_LCOFI;
/// Supervisor interrupt bits are delegatable; machine interrupts are not.
const MIDELEG_MASK: u64 = SIE_MASK;
const MIE_ALL: u64 = MIP_SSIP | MIP_MSIP | MIP_STIP | MIP_MTIP | MIP_SEIP | MIP_MEIP | MIP_LCOFI;

/// M-mode can write software-injected interrupt bits:
/// - MSIP: software interrupt (CLINT/rv-virt)
/// - SSIP/STIP/SEIP: needed by OpenSBI to inject S-mode IPI/timer/external
///
/// MEIP/MTIP are driven by the interrupt controllers (PLIC/CLINT) and stay
/// read-only; the CPU syncs them from IrqLineSource.
const MIP_WRITABLE: u64 = MIP_MSIP | MIP_SSIP | MIP_STIP | MIP_SEIP | MIP_LCOFI;

// ── mcause ────────────────────────────────────────────────────

pub const MCAUSE_INTERRUPT: u64 = 1u64 << 63;

// ── Privilege modes ───────────────────────────────────────────

pub const PRV_U: u8 = 0;
pub const PRV_S: u8 = 1;
pub const PRV_M: u8 = 3;

/// Single-letter extension bits in `misa` (bits 25:0).
pub const MISA_EXT_MASK: u64 = (1 << 26) - 1;
/// RV64 MXL=2 in bits 63:62.
pub const MISA_MXL_RV64: u64 = 2 << 62;

// ── CsrFile ───────────────────────────────────────────────────

pub struct CsrFile {
    // Floating-point control and status
    pub fcsr: u32,
    // Vector configuration and status (RVV)
    pub vstart: u64,
    pub vl: u64,
    pub vtype: u64,
    pub vcsr: u64,
    // M-mode
    pub mstatus: u64,
    pub mie: u64,
    pub mip: u64,
    pub mtvec: u64,
    pub mscratch: u64,
    pub mepc: u64,
    pub mcause: u64,
    pub mtval: u64,
    pub mhartid: u64,
    pub mcycle: u64,
    pub minstret: u64,
    pub mcountinhibit: u64,
    /// Sscofpmf event selectors and counters (only 3..31 are meaningful).
    pub mhpmevent: [u64; 32],
    pub mhpmcounter: [u64; 32],
    /// `misa` derived from the CPU profile's implemented extensions, with
    /// WARL writes restricted to extension bits this profile implements.
    pub misa: u64,
    /// Extension bits this profile supports (bits 25:0 of the initial misa).
    misa_supported: u64,
    /// True when the CPU profile implements the vector extension; controls
    /// `mstatus.VS` WARL and the vector instruction/CSR gate.
    pub has_vector: bool,
    pub mvendorid: u64,
    pub marchid: u64,
    pub mimpid: u64,
    pub medeleg: u64,
    pub mideleg: u64,
    pub mcounteren: u64,
    // S-mode
    pub stvec: u64,
    pub sscratch: u64,
    pub sepc: u64,
    pub scause: u64,
    pub stval: u64,
    pub satp: u64,
    /// Sstc timer compare; when active, STIP is derived from
    /// `insn_count >= stimecmp` (see RiscvCpu::sync_irq_lines).
    pub stimecmp: u64,
    pub sstc_active: bool,
    pub scounteren: u64,
    // PMP / Smepmp
    pub pmpcfg: [u64; 2],
    pub pmpaddr: [u64; 16],
    /// Smepmp machine security configuration (`MML`/`MMWP`/`RLB`).
    pub mseccfg: u64,
    /// Sstc machine environment configuration; only `STCE` is implemented.
    pub menvcfg: u64,
}

impl CsrFile {
    pub fn new(hart_id: u64) -> Self {
        Self::new_with_type(hart_id, RiscvCpuType::default())
    }

    pub fn new_with_type(hart_id: u64, cpu_type: RiscvCpuType) -> Self {
        let profile = cpu_type.profile();
        Self {
            fcsr: 0,
            vstart: 0,
            vl: 0,
            vtype: 0,
            vcsr: 0,
            mstatus: MSTATUS_UXL_64 | MSTATUS_SXL_64,
            mie: 0,
            mip: 0,
            mtvec: 0,
            mscratch: 0,
            mepc: 0,
            mcause: 0,
            mtval: 0,
            mhartid: hart_id,
            mcycle: 0,
            minstret: 0,
            mcountinhibit: 0,
            mhpmevent: [0; 32],
            mhpmcounter: [0; 32],
            misa: profile.misa(),
            misa_supported: profile.misa() & MISA_EXT_MASK,
            has_vector: profile.implemented.contains(IsaExtensions::V)
                || profile.partial.contains(IsaExtensions::V),
            mvendorid: profile.mvendorid,
            marchid: profile.marchid,
            mimpid: profile.mimpid,
            medeleg: 0,
            mideleg: 0,
            mcounteren: 0,
            stvec: 0,
            sscratch: 0,
            sepc: 0,
            scause: 0,
            stval: 0,
            satp: 0,
            stimecmp: u64::MAX,
            sstc_active: false,
            scounteren: 0,
            pmpcfg: [0; 2],
            pmpaddr: [0; 16],
            mseccfg: 0,
            menvcfg: 0,
        }
    }

    /// mstatus as read by the guest, including the derived SD bit.
    fn mstatus_value(&self) -> u64 {
        let dirty = self.mstatus & MSTATUS_FS_MASK == MSTATUS_FS_DIRTY
            || self.mstatus & MSTATUS_VS_MASK == MSTATUS_VS_DIRTY
            || self.mstatus & (3 << 15) == 3 << 15;
        if dirty {
            self.mstatus | MSTATUS_SD
        } else {
            self.mstatus & !MSTATUS_SD
        }
    }

    /// EPC reads mask bit 1 when IALIGN=32 (C extension disabled).
    fn epc_read(&self, epc: u64) -> u64 {
        if self.has_compressed() {
            epc & !1
        } else {
            epc & !3
        }
    }

    fn medeleg_mask(&self) -> u64 {
        let misaligned_fetch = if self.has_compressed() { 0 } else { 1 };
        MEDELEG_BASE | misaligned_fetch
    }

    pub fn read(&self, addr: u16, insn_count: u64) -> Option<u64> {
        match addr {
            VSTART => Some(self.vstart),
            VXSAT => Some(self.vcsr & 1),
            VXRM => Some((self.vcsr >> 1) & 3),
            VCSR => Some(self.vcsr),
            VL => Some(self.vl),
            VTYPE => Some(self.vtype),
            VLENB => Some(VLENB_VALUE),
            FFLAGS => Some((self.fcsr & 0x1F) as u64),
            FRM => Some(((self.fcsr >> 5) & 0x7) as u64),
            FCSR => Some((self.fcsr & 0xFF) as u64),
            MSTATUS => Some(self.mstatus_value()),
            MISA => Some(self.misa),
            MEDELEG => Some(self.medeleg),
            MIDELEG => Some(self.mideleg),
            MIE => Some(self.mie),
            MTVEC => Some(self.mtvec),
            MCOUNTEREN => Some(self.mcounteren),
            MSCRATCH => Some(self.mscratch),
            MEPC => Some(self.epc_read(self.mepc)),
            MCAUSE => Some(self.mcause),
            MTVAL => Some(self.mtval),
            MIP => Some(self.mip),
            MCOUNTINHIBIT => Some(self.mcountinhibit),
            MCYCLE => Some(self.mcycle),
            MINSTRET => Some(self.minstret),
            a @ MHPMEVENT3..=0x33F => Some(self.mhpmevent[(a - MHPMEVENT3 + 3) as usize]),
            a @ MHPMCOUNTER3..=0xB1F => Some(self.mhpmcounter[(a - MHPMCOUNTER3 + 3) as usize]),
            SCOUNTOVF => {
                let mut overflow = 0u64;
                for (i, event) in self.mhpmevent.iter().enumerate().skip(3) {
                    if event & (1 << 63) != 0 {
                        overflow |= 1 << i;
                    }
                }
                Some(overflow)
            }
            MVENDORID => Some(self.mvendorid),
            MARCHID => Some(self.marchid),
            MIMPID => Some(self.mimpid),
            MHARTID => Some(self.mhartid),
            PMPCFG0 => Some(self.pmpcfg[0]),
            PMPCFG2 => Some(self.pmpcfg[1]),
            // On RV64 the odd-numbered pmpcfg registers do not exist.
            PMPCFG1 | PMPCFG3 => None,
            a @ 0x3B0..=0x3BF => Some(self.pmpaddr[(a - PMPADDR0) as usize] & pmp::PMPADDR_MASK),
            MSECCFG => Some(self.mseccfg),
            MSECCFGH => Some(self.mseccfg >> 32),
            MENVCFG => Some(self.menvcfg),
            MENVCFGH => Some(self.menvcfg >> 32),
            SSTATUS => Some(self.mstatus_value() & SSTATUS_MASK),
            SIE => Some(self.mie & (self.mideleg & SIE_MASK)),
            STVEC => Some(self.stvec),
            SCOUNTEREN => Some(self.scounteren),
            SSCRATCH => Some(self.sscratch),
            SEPC => Some(self.epc_read(self.sepc)),
            SCAUSE => Some(self.scause),
            STVAL => Some(self.stval),
            SIP => Some(self.mip & (self.mideleg & SIE_MASK)),
            SATP => Some(self.satp),
            STIMECMP => Some(self.stimecmp),
            // Unsupported AIA CSRs must trap (illegal instruction) so
            // OpenSBI does not detect SMAIA/SSAIA.
            MTOPI | STOPI => None,
            TSELECT | TDATA1 | TDATA2 | TDATA3 | TINFO | TCONTROL => Some(0),
            CYCLE => Some(self.mcycle),
            TIME => Some(insn_count),
            INSTRET => Some(self.minstret),
            // Any CSR outside the implemented set traps (illegal instruction).
            _ => None,
        }
    }

    pub fn write(&mut self, addr: u16, val: u64) {
        match addr {
            VSTART => self.vstart = val,
            VXSAT => self.vcsr = (self.vcsr & !1u64) | (val & 1),
            VXRM => self.vcsr = (self.vcsr & !0x6u64) | ((val & 3) << 1),
            VCSR => self.vcsr = val & 0x7,
            FFLAGS => self.fcsr = (self.fcsr & !0x1F) | (val as u32 & 0x1F),
            FRM => self.fcsr = (self.fcsr & !(0x7 << 5)) | ((val as u32 & 0x7) << 5),
            FCSR => self.fcsr = val as u32 & 0xFF,
            MSTATUS => {
                let mut val = val;
                if !self.has_vector {
                    val &= !MSTATUS_VS_MASK;
                }
                if !self.has_fp() {
                    val &= !MSTATUS_FS_MASK;
                }
                // MPP is WARL: mode 2 is reserved. Preserve the previous legal
                // value (or fall back to U when the old value is also bad).
                let old_mpp = self.mstatus & MSTATUS_MPP_MASK;
                let requested_mpp = val & MSTATUS_MPP_MASK;
                let mpp = if requested_mpp == (2 << 11) {
                    if old_mpp == (2 << 11) {
                        0
                    } else {
                        old_mpp
                    }
                } else {
                    requested_mpp
                };
                let mut next = (self.mstatus & !MSTATUS_WRITABLE) | (val & MSTATUS_WRITABLE);
                next = (next & !MSTATUS_MPP_MASK) | mpp;
                self.mstatus = next;
                if !self.has_vector {
                    self.mstatus &= !MSTATUS_VS_MASK;
                }
                if !self.has_fp() {
                    self.mstatus &= !MSTATUS_FS_MASK;
                }
            }
            MEDELEG => self.medeleg = val & self.medeleg_mask(),
            MIDELEG => self.mideleg = val & MIDELEG_MASK,
            MIE => self.mie = val & MIE_ALL,
            MTVEC => self.mtvec = val & !0x2,
            MCOUNTEREN => self.mcounteren = val & 0x7,
            MSCRATCH => self.mscratch = val,
            MEPC => self.mepc = val & !1,
            MCAUSE => self.mcause = val,
            MTVAL => self.mtval = val,
            MIP => self.mip = (self.mip & !MIP_WRITABLE) | (val & MIP_WRITABLE),
            MCOUNTINHIBIT => self.mcountinhibit = val & 0xFFFF_FFFF,
            MCYCLE => self.mcycle = val,
            MINSTRET => self.minstret = val,
            a @ MHPMEVENT3..=0x33F => self.mhpmevent[(a - MHPMEVENT3 + 3) as usize] = val,
            a @ MHPMCOUNTER3..=0xB1F => self.mhpmcounter[(a - MHPMCOUNTER3 + 3) as usize] = val,
            PMPCFG0 => {
                for i in 0..8 {
                    let byte = (val >> (i * 8)) as u8;
                    pmp::write_cfg(self.mseccfg, &mut self.pmpcfg, i, byte);
                }
            }
            PMPCFG2 => {
                for i in 0..8 {
                    let byte = (val >> (i * 8)) as u8;
                    pmp::write_cfg(self.mseccfg, &mut self.pmpcfg, i + 8, byte);
                }
            }
            a @ 0x3B0..=0x3BF => {
                let index = (a - PMPADDR0) as usize;
                pmp::write_addr(self.mseccfg, &self.pmpcfg, &mut self.pmpaddr, index, val);
            }
            MSECCFG => {
                pmp::write_mseccfg(&mut self.mseccfg, &self.pmpcfg, val);
            }
            MSECCFGH => {}
            MENVCFG => self.menvcfg = val & MENVCFG_STCE,
            // RV32-only high half; on RV64 menvcfg is a single 64-bit CSR.
            MENVCFGH => {}
            PMPCFG1 | PMPCFG3 => {}
            // Sdtrig CSRs are read-only zero without the trigger module.
            TSELECT | TDATA1 | TDATA2 | TDATA3 | TINFO | TCONTROL => {}
            SSTATUS => {
                let mut val = val;
                if !self.has_vector {
                    val &= !MSTATUS_VS_MASK;
                }
                if !self.has_fp() {
                    val &= !MSTATUS_FS_MASK;
                }
                self.mstatus = (self.mstatus & !SSTATUS_WRITABLE) | (val & SSTATUS_WRITABLE);
                if !self.has_vector {
                    self.mstatus &= !MSTATUS_VS_MASK;
                }
                if !self.has_fp() {
                    self.mstatus &= !MSTATUS_FS_MASK;
                }
            }
            SIE => {
                let mask = self.mideleg & SIE_MASK;
                self.mie = (self.mie & !mask) | (val & mask);
            }
            STVEC => self.stvec = val & !0x2,
            SCOUNTEREN => self.scounteren = val & 0x7,
            SSCRATCH => self.sscratch = val,
            SEPC => self.sepc = val & !1,
            SCAUSE => self.scause = val,
            STVAL => self.stval = val,
            SIP => {
                let mask = self.mideleg & SIE_MASK & (MIP_SSIP | MIP_LCOFI);
                self.mip = (self.mip & !mask) | (val & mask);
            }
            SATP => {
                let mode = (val >> 60) & 0xF;
                if mode == 0 || mode == 8 {
                    self.satp = val;
                }
            }
            STIMECMP => {
                self.stimecmp = val;
                self.sstc_active = true;
            }
            MISA => {
                // WARL: MXL stays RV64; only implemented extension bits may
                // be enabled/disabled, unknown bits are ignored.
                self.misa = MISA_MXL_RV64 | (val & self.misa_supported);
                self.has_vector = self.misa & (1 << 21) != 0;
                if !self.has_vector {
                    self.mstatus &= !MSTATUS_VS_MASK;
                }
                if !self.has_fp() {
                    self.mstatus &= !MSTATUS_FS_MASK;
                }
            }
            MVENDORID | MARCHID | MIMPID | MHARTID | SCOUNTOVF => {}
            _ => {}
        }
    }

    /// True when the CPU profile implements the vector extension.
    pub fn vector_present(&self) -> bool {
        self.has_vector
    }

    /// Current `misa` extension bit.
    pub fn has_extension_bit(&self, bit: u32) -> bool {
        bit < 26 && self.misa & (1u64 << bit) != 0
    }

    /// Current M extension enable.
    pub fn has_m(&self) -> bool {
        self.has_extension_bit(12)
    }

    /// Current A extension enable.
    pub fn has_a(&self) -> bool {
        self.has_extension_bit(0)
    }

    /// Current C extension enable.
    pub fn has_compressed(&self) -> bool {
        self.has_extension_bit(2)
    }

    /// Current F extension enable.
    pub fn has_fp(&self) -> bool {
        self.has_extension_bit(5)
    }

    /// Current D extension enable.
    pub fn has_double(&self) -> bool {
        self.has_extension_bit(3)
    }

    /// Whether `csr` (CYCLE/TIME/INSTRET) is accessible at `priv_mode`,
    /// respecting `mcounteren` and `scounteren`.
    pub fn counter_access_allowed(&self, csr: u16, priv_mode: u8) -> bool {
        let bit = match csr {
            CYCLE => 1u64 << 0,
            TIME => 1u64 << 1,
            INSTRET => 1u64 << 2,
            _ => return true,
        };
        if priv_mode >= PRV_M {
            return true;
        }
        if self.mcounteren & bit == 0 {
            return false;
        }
        if priv_mode == PRV_U && self.scounteren & bit == 0 {
            return false;
        }
        true
    }

    pub fn reset(&mut self) {
        self.misa = MISA_MXL_RV64 | self.misa_supported;
        self.has_vector = self.misa_supported & (1 << 21) != 0;
        self.fcsr = 0;
        self.vstart = 0;
        self.vl = 0;
        self.vtype = 0;
        self.vcsr = 0;
        self.mstatus = MSTATUS_UXL_64 | MSTATUS_SXL_64;
        self.mie = 0;
        self.mip = 0;
        self.mtvec = 0;
        self.mscratch = 0;
        self.mepc = 0;
        self.mcause = 0;
        self.mtval = 0;
        self.medeleg = 0;
        self.mideleg = 0;
        self.mcounteren = 0;
        self.stvec = 0;
        self.sscratch = 0;
        self.sepc = 0;
        self.scause = 0;
        self.stval = 0;
        self.satp = 0;
        self.stimecmp = u64::MAX;
        self.sstc_active = false;
        self.scounteren = 0;
        self.mcycle = 0;
        self.minstret = 0;
        self.mcountinhibit = 0;
        self.mhpmevent = [0; 32];
        self.mhpmcounter = [0; 32];
        self.pmpcfg = [0; 2];
        self.pmpaddr = [0; 16];
        self.mseccfg = 0;
        self.menvcfg = 0;
    }

    /// Advance cycle/instruction/HPM counters by `steps` retired instructions.
    pub fn advance_counters(&mut self, steps: u64) {
        self.advance_counters_split(steps, steps);
    }

    /// Like `advance_counters`, but `minstret` advances by `minstret_steps`.
    /// A write to `minstret` suppresses that instruction's own increment.
    pub fn advance_counters_split(&mut self, steps: u64, minstret_steps: u64) {
        if steps == 0 && minstret_steps == 0 {
            return;
        }
        if self.mcountinhibit & 1 == 0 {
            self.mcycle = self.mcycle.wrapping_add(steps);
        }
        if self.mcountinhibit & 4 == 0 {
            self.minstret = self.minstret.wrapping_add(minstret_steps);
        }
        for i in 3..32 {
            if self.mcountinhibit & (1 << i) != 0 {
                continue;
            }
            let old = self.mhpmcounter[i];
            let new = old.wrapping_add(steps);
            if new < old && self.mhpmevent[i] & (1 << 63) == 0 {
                self.mhpmevent[i] |= 1 << 63;
                self.mip |= MIP_LCOFI;
            }
            self.mhpmcounter[i] = new;
        }
    }

    pub fn pending_interrupt(&self, priv_mode: u8) -> Option<u64> {
        let pending = self.mip & self.mie;
        if pending == 0 {
            return None;
        }

        let delegated = self.mideleg & MIDELEG_MASK;
        let m_pending = pending & !delegated;
        let s_pending = pending & delegated;

        let m_global = priv_mode < PRV_M || (self.mstatus & MSTATUS_MIE != 0);
        let s_global = priv_mode < PRV_S || (priv_mode == PRV_S && self.mstatus & MSTATUS_SIE != 0);

        if m_global && m_pending != 0 {
            if m_pending & MIP_MEIP != 0 {
                return Some(11);
            }
            if m_pending & MIP_MSIP != 0 {
                return Some(3);
            }
            if m_pending & MIP_MTIP != 0 {
                return Some(7);
            }
            // Undelegated supervisor-level sources are taken in M-mode too.
            if m_pending & MIP_SEIP != 0 {
                return Some(9);
            }
            if m_pending & MIP_SSIP != 0 {
                return Some(1);
            }
            if m_pending & MIP_STIP != 0 {
                return Some(5);
            }
            if m_pending & MIP_LCOFI != 0 {
                return Some(13);
            }
        }
        if s_global && s_pending != 0 {
            if s_pending & MIP_SEIP != 0 {
                return Some(9);
            }
            if s_pending & MIP_SSIP != 0 {
                return Some(1);
            }
            if s_pending & MIP_STIP != 0 {
                return Some(5);
            }
            if s_pending & MIP_LCOFI != 0 {
                return Some(13);
            }
        }
        None
    }

    pub fn is_delegated(&self, cause: u64) -> bool {
        let is_int = cause & MCAUSE_INTERRUPT != 0;
        let num = cause & !MCAUSE_INTERRUPT;
        if is_int {
            num < 64 && ((self.mideleg & MIDELEG_MASK) >> num) & 1 != 0
        } else {
            (self.medeleg >> num) & 1 != 0
        }
    }

    pub fn trap_enter_m(&mut self, pc: u64, cause: u64, tval: u64, prev_mode: u8) -> u64 {
        self.mepc = pc;
        self.mcause = cause;
        self.mtval = tval;
        let prev_mode = if matches!(prev_mode, PRV_U | PRV_S | PRV_M) {
            prev_mode
        } else {
            PRV_U
        };
        let mie_bit = self.mstatus & MSTATUS_MIE;
        // Per the privileged spec, MPRV is cleared by MRET/SRET returning to
        // a mode less privileged than M, not by trap entry into M-mode.
        self.mstatus = (self.mstatus & !(MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP_MASK))
            | (if mie_bit != 0 { MSTATUS_MPIE } else { 0 })
            | ((prev_mode as u64) << 11);
        let mode = self.mtvec & 0x3;
        let base = self.mtvec & !0x3;
        if mode == 1 && cause & MCAUSE_INTERRUPT != 0 {
            base.wrapping_add((cause & !MCAUSE_INTERRUPT).wrapping_mul(4))
        } else {
            base
        }
    }

    pub fn trap_enter_s(&mut self, pc: u64, cause: u64, tval: u64, prev_mode: u8) -> u64 {
        self.sepc = pc;
        self.scause = cause;
        self.stval = tval;
        let sie_bit = self.mstatus & MSTATUS_SIE;
        self.mstatus = (self.mstatus & !(MSTATUS_SIE | MSTATUS_SPIE | MSTATUS_SPP))
            | (if sie_bit != 0 { MSTATUS_SPIE } else { 0 })
            | (if prev_mode >= PRV_S { MSTATUS_SPP } else { 0 });
        let mode = self.stvec & 0x3;
        let base = self.stvec & !0x3;
        if mode == 1 && cause & MCAUSE_INTERRUPT != 0 {
            base.wrapping_add((cause & !MCAUSE_INTERRUPT).wrapping_mul(4))
        } else {
            base
        }
    }

    pub fn mret(&mut self) -> (u64, u8) {
        let mpie = self.mstatus & MSTATUS_MPIE;
        let mpp = match ((self.mstatus & MSTATUS_MPP_MASK) >> 11) as u8 {
            PRV_U => PRV_U,
            PRV_S => PRV_S,
            PRV_M => PRV_M,
            _ => PRV_U,
        };
        let mut next = (self.mstatus & !(MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP_MASK))
            | (if mpie != 0 { MSTATUS_MIE } else { 0 })
            | MSTATUS_MPIE;
        if mpp != PRV_M {
            next &= !MSTATUS_MPRV;
        }
        self.mstatus = next;
        (self.epc_read(self.mepc), mpp)
    }

    pub fn sret(&mut self) -> (u64, u8) {
        let spie = self.mstatus & MSTATUS_SPIE;
        let spp = if self.mstatus & MSTATUS_SPP != 0 {
            PRV_S
        } else {
            PRV_U
        };
        let mut next = (self.mstatus & !(MSTATUS_SIE | MSTATUS_SPIE | MSTATUS_SPP))
            | (if spie != 0 { MSTATUS_SIE } else { 0 })
            | MSTATUS_SPIE;
        if spp != PRV_M {
            next &= !MSTATUS_MPRV;
        }
        self.mstatus = next;
        (self.epc_read(self.sepc), spp)
    }

    pub fn state_size() -> usize {
        110 * 8
    }

    pub fn save(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(Self::state_size());
        for &v in &[
            self.mstatus,
            self.mie,
            self.mip,
            self.mtvec,
            self.mscratch,
            self.mepc,
            self.mcause,
            self.mtval,
            self.medeleg,
            self.mideleg,
            self.stvec,
            self.sscratch,
            self.sepc,
            self.scause,
            self.stval,
            self.satp,
            self.mhartid,
            self.stimecmp,
            self.sstc_active as u64,
            self.fcsr as u64,
            self.mcycle,
            self.minstret,
            self.mcountinhibit,
        ] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for value in self.mhpmevent.iter().chain(self.mhpmcounter.iter()) {
            buf.extend_from_slice(&value.to_le_bytes());
        }
        for &v in &[self.mseccfg, self.pmpcfg[0], self.pmpcfg[1]] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for value in &self.pmpaddr {
            buf.extend_from_slice(&value.to_le_bytes());
        }
        for &v in &[self.misa, self.mcounteren, self.scounteren, self.menvcfg] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf
    }

    pub fn load(&mut self, data: &[u8]) {
        // Snapshot layout history:
        //   8 fields  (64 B)  — original M-mode-only format
        //   17 fields (136 B) — M+S CSRs, before Sstc
        //   19 fields (152 B) — adds stimecmp + sstc_active
        //   20 fields (160 B) — adds fcsr
        //   23 fields (184 B) — adds mcycle/minstret/mcountinhibit
        //   87 fields (696 B) — adds mhpmevent/mhpmcounter
        //   106 fields (848 B) — adds mseccfg/pmpcfg/pmpaddr
        //   109 fields (872 B) — adds misa/mcounteren/scounteren
        //   110 fields (880 B) — adds menvcfg
        if data.len() < 8 * 8 {
            return;
        }
        let r = |off: usize| -> u64 {
            let mut buf = [0u8; 8];
            buf.copy_from_slice(&data[off..off + 8]);
            u64::from_le_bytes(buf)
        };

        // Clear fields absent from historical layouts so restoring an older
        // snapshot cannot leak residual CSR/FP state from the live hart.
        self.vstart = 0;
        self.vl = 0;
        self.vtype = 0;
        self.vcsr = 0;
        self.fcsr = 0;
        self.medeleg = 0;
        self.mideleg = 0;
        self.stvec = 0;
        self.sscratch = 0;
        self.sepc = 0;
        self.scause = 0;
        self.stval = 0;
        self.satp = 0;
        self.stimecmp = u64::MAX;
        self.sstc_active = false;
        self.mcycle = 0;
        self.minstret = 0;
        self.mcountinhibit = 0;
        self.mhpmevent = [0; 32];
        self.mhpmcounter = [0; 32];
        self.mseccfg = 0;
        self.pmpcfg = [0; 2];
        self.pmpaddr = [0; 16];
        self.menvcfg = 0;
        // Layouts before `misa` did not record a profile selection; reset to
        // this CsrFile's supported-extension default.
        self.misa = MISA_MXL_RV64 | self.misa_supported;
        self.has_vector = self.misa_supported & (1 << 21) != 0;
        self.mcounteren = 0;
        self.scounteren = 0;

        self.mstatus = r(0);
        if self.mstatus & MSTATUS_MPP_MASK == (2 << 11) {
            self.mstatus &= !MSTATUS_MPP_MASK;
        }
        self.mie = r(8);
        self.mip = r(16);
        self.mtvec = r(24);
        self.mscratch = r(32);
        self.mepc = r(40);
        self.mcause = r(48);
        self.mtval = r(56);

        if data.len() >= 17 * 8 {
            self.medeleg = r(64);
            self.mideleg = r(72) & MIDELEG_MASK;
            self.stvec = r(80);
            self.sscratch = r(88);
            self.sepc = r(96);
            self.scause = r(104);
            self.stval = r(112);
            self.satp = r(120);
            self.mhartid = r(128);
        }

        if data.len() >= 19 * 8 {
            self.stimecmp = r(136);
            self.sstc_active = r(144) != 0;
        }
        if data.len() >= 20 * 8 {
            self.fcsr = r(152) as u32;
        }
        if data.len() >= 23 * 8 {
            self.mcycle = r(160);
            self.minstret = r(168);
            self.mcountinhibit = r(176);
        }
        if data.len() >= 87 * 8 {
            for i in 0..32 {
                self.mhpmevent[i] = r(184 + i * 8);
                self.mhpmcounter[i] = r(440 + i * 8);
            }
        }
        if data.len() >= 106 * 8 {
            self.mseccfg = r(696);
            self.pmpcfg[0] = r(704);
            self.pmpcfg[1] = r(712);
            for (i, addr) in self.pmpaddr.iter_mut().enumerate() {
                *addr = r(720 + i * 8);
            }
        }
        if data.len() >= 109 * 8 {
            self.misa = MISA_MXL_RV64 | (r(848) & self.misa_supported);
            self.has_vector = self.misa & (1 << 21) != 0;
            self.mcounteren = r(856) & 0x7;
            self.scounteren = r(864) & 0x7;
        }
        if data.len() >= 110 * 8 {
            self.menvcfg = r(872) & MENVCFG_STCE;
        }
        if !self.has_vector {
            self.mstatus &= !MSTATUS_VS_MASK;
        }
        if !self.has_fp() {
            self.mstatus &= !MSTATUS_FS_MASK;
        }
    }
}
