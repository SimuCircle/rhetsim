//! AArch64 DTB generation (reserved).

use super::DtbError;
use rhetsim_cpu_profile::CpuArch;

/// Error returned for CPU architectures whose DTB builder is not implemented.
pub(crate) fn unsupported(arch: CpuArch) -> DtbError {
    DtbError::invalid(format!(
        "DTB generation for CPU architecture '{}' is not implemented yet",
        arch.name()
    ))
}
