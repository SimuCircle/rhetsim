//! Architecture contract between AArch64 CPU cores and an ARM GIC.

/// CPU-facing GICv3 interface used by the AArch64 core.
pub trait ArmGic: Send + Sync {
    /// Highest-priority pending interrupt for `cpu`, if any.
    fn pending_irq(&self, cpu: usize) -> Option<u32>;
    /// Read an ICC_* system register for `cpu`.
    fn read_icc_reg(&self, cpu: usize, reg: u16) -> u64;
    /// Write an ICC_* system register for `cpu`.
    fn write_icc_reg(&self, cpu: usize, reg: u16, val: u64);
}
