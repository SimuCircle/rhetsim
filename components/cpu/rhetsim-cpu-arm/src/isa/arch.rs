//! AArch64 architectural state separate from the machine environment.

use crate::isa::sysreg::SysRegFile;

/// Exception level implemented by the current AArch64 baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExceptionLevel {
    El0 = 0,
    El1 = 1,
}

impl ExceptionLevel {
    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Processor state and flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PState {
    pub el: ExceptionLevel,
    pub sp_sel: bool,
    pub nzcv: u32,
    pub daif: u32,
}

impl Default for PState {
    fn default() -> Self {
        Self {
            el: ExceptionLevel::El1,
            sp_sel: true,
            nzcv: 0,
            daif: 0,
        }
    }
}

impl PState {
    /// SPSR_EL1 image of the current PSTATE (AArch64 mode bits included).
    pub fn to_spsr(&self) -> u64 {
        let mode = match self.el {
            ExceptionLevel::El0 => 0u64,
            ExceptionLevel::El1 => {
                if self.sp_sel {
                    5
                } else {
                    4
                }
            }
        };
        (self.nzcv as u64) | (self.daif as u64) | mode
    }

    /// Restore EL/SP selection bits from an SPSR image.
    pub fn set_mode_from_spsr(&mut self, spsr: u64) -> bool {
        match (spsr & 0xF) as u8 {
            0 => {
                self.el = ExceptionLevel::El0;
                self.sp_sel = false;
                true
            }
            4 => {
                self.el = ExceptionLevel::El1;
                self.sp_sel = false;
                true
            }
            5 => {
                self.el = ExceptionLevel::El1;
                self.sp_sel = true;
                true
            }
            _ => false,
        }
    }
}

/// Reserved FP/SIMD register state.
#[derive(Debug, Clone, Default)]
pub struct FpSimdState {
    pub v: [[u64; 2]; 32],
    pub fpcr: u64,
    pub fpsr: u64,
}

/// Outcome of executing a hint/architectural operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    Continue,
    Trap { ec: u8, iss: u64, far: Option<u64> },
    Wfi,
    Halt,
}

/// Reservation recorded by a load-exclusive instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExclusiveAccess {
    pub addr: u64,
    pub size: u8,
    /// Value observed by the load-exclusive; used by the store-exclusive
    /// compare-and-swap step so concurrent harts cannot lose updates.
    pub value: u64,
}

/// Architectural state of one AArch64 hart.
pub struct ArchState {
    pub x: [u64; 31],
    pub sp_el0: u64,
    pub sp_el1: u64,
    pub pc: u64,
    pub pstate: PState,
    pub sysregs: SysRegFile,
    pub fp_simd: FpSimdState,
    pub halted: bool,
    /// Hart executed WFI and is waiting for an interrupt wake-up.
    pub wfi: bool,
    /// WFI executed during the current exec slice (stop at the boundary).
    pub wfi_pulse: bool,
    pub insn_count: u64,
    pub exclusive: Option<ExclusiveAccess>,
    pub cur_raw: u32,
}

impl ArchState {
    pub fn new(pc: u64) -> Self {
        Self {
            x: [0; 31],
            sp_el0: 0,
            sp_el1: 0,
            pc,
            pstate: PState::default(),
            sysregs: SysRegFile::new(),
            fp_simd: FpSimdState::default(),
            halted: false,
            wfi: false,
            wfi_pulse: false,
            insn_count: 0,
            exclusive: None,
            cur_raw: 0,
        }
    }

    pub fn reset(&mut self, pc: u64) {
        self.x = [0; 31];
        self.sp_el0 = 0;
        self.sp_el1 = 0;
        self.pc = pc;
        self.pstate = PState::default();
        self.sysregs.reset();
        self.fp_simd = FpSimdState::default();
        self.halted = false;
        self.wfi = false;
        self.wfi_pulse = false;
        self.insn_count = 0;
        self.exclusive = None;
        self.cur_raw = 0;
    }

    pub fn pc(&self) -> u64 {
        self.pc
    }

    pub fn set_pc(&mut self, pc: u64) {
        self.pc = pc;
    }

    pub fn active_sp(&self) -> u64 {
        match self.pstate.el {
            ExceptionLevel::El0 => self.sp_el0,
            ExceptionLevel::El1 => {
                if self.pstate.sp_sel {
                    self.sp_el1
                } else {
                    self.sp_el0
                }
            }
        }
    }

    pub fn set_active_sp(&mut self, value: u64) {
        match self.pstate.el {
            ExceptionLevel::El0 => self.sp_el0 = value,
            ExceptionLevel::El1 => {
                if self.pstate.sp_sel {
                    self.sp_el1 = value;
                } else {
                    self.sp_el0 = value;
                }
            }
        }
    }

    pub fn sp(&self) -> u64 {
        self.active_sp()
    }

    pub fn set_sp(&mut self, sp: u64) {
        self.set_active_sp(sp);
    }

    pub fn reg(&self, idx: usize) -> u64 {
        self.x[idx]
    }

    pub fn set_reg(&mut self, idx: usize, value: u64) {
        if idx < 31 {
            self.x[idx] = value;
        }
    }

    pub fn nzcv(&self) -> u32 {
        self.pstate.nzcv
    }

    pub fn is_halted(&self) -> bool {
        self.halted
    }

    pub fn insn_count(&self) -> u64 {
        self.insn_count
    }

    pub fn el(&self) -> ExceptionLevel {
        self.pstate.el
    }

    pub(crate) fn read_gpr(&self, r: u8) -> u64 {
        if r == 31 {
            0
        } else {
            self.x[r as usize]
        }
    }

    pub(crate) fn read_gpr_or_sp(&self, r: u8) -> u64 {
        if r == 31 {
            self.active_sp()
        } else {
            self.x[r as usize]
        }
    }

    pub(crate) fn write_gpr(&mut self, r: u8, val: u64) {
        if r < 31 {
            self.x[r as usize] = val;
        }
    }

    pub(crate) fn write_gpr_or_sp(&mut self, r: u8, val: u64) {
        if r == 31 {
            self.set_active_sp(val);
        } else {
            self.x[r as usize] = val;
        }
    }

    pub fn timer_counter(&self) -> u64 {
        self.insn_count
    }
}
