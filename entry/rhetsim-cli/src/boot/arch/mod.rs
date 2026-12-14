//! Architecture dispatch for firmware boot.

pub(crate) mod riscv;

use crate::boot::plan::BootPlan;
use crate::cli::args::ParsedArgs;
use crate::*;
use rhetsim_cpu_profile::CpuArch;
use rhetsim_manifest::DomainView;
use std::path::Path;

/// Detect the CPU architecture of the root domain, if it declares CPU units.
pub(crate) fn detect_root_arch(view: &DomainView<'_>) -> Result<Option<CpuArch>, String> {
    let mut found: Option<CpuArch> = None;
    for unit in view.units() {
        let Some(arch) = CpuArch::from_unit_kind(&unit.kind) else {
            continue;
        };
        match found {
            None => found = Some(arch),
            Some(existing) if existing != arch => {
                return Err(format!(
                    "boot domain mixes CPU architectures '{}' and '{}'",
                    existing.name(),
                    arch.name()
                ));
            }
            Some(_) => {}
        }
    }
    Ok(found)
}

/// Validate root requirements and resolve the boot architecture.
pub(crate) fn validate_root(
    view: &DomainView<'_>,
    arch: Option<CpuArch>,
) -> Result<CpuArch, String> {
    match arch {
        Some(CpuArch::Riscv) | None => {
            riscv::validate_root(view)?;
            Ok(CpuArch::Riscv)
        }
        Some(other) => Err(format!(
            "boot for CPU architecture '{}' is not implemented yet",
            other.name()
        )),
    }
}

/// Prepare a child-domain DTB with the backend for its CPU architecture.
pub(crate) fn prepare_child_dtb(
    view: &DomainView<'_>,
    explicit: Option<&[u8]>,
    bootargs: &str,
    initrd: Option<(u64, u64)>,
    dtb_addr: u64,
) -> Result<Vec<u8>, String> {
    match detect_root_arch(view)? {
        Some(CpuArch::Riscv) | None => {
            riscv::prepare_child_dtb(view, explicit, bootargs, initrd, dtb_addr)
        }
        Some(other) => Err(format!(
            "child DTB for CPU architecture '{}' is not implemented yet",
            other.name()
        )),
    }
}

/// Run the firmware boot backend selected by the plan's CPU architecture.
#[allow(clippy::too_many_arguments)]
pub(crate) fn boot_firmware(
    plan: &mut BootPlan<'_>,
    manifest_dir: &Path,
    parsed: &ParsedArgs,
    max_steps: u64,
    interactive: bool,
    diag: &cli::logging::Options,
    timeline_output: Option<&report::timeline::TimelineOutput>,
    em1: Option<&composition::adapters::em1::Em1Binding>,
) {
    match plan.arch {
        CpuArch::Riscv => riscv::boot_firmware(
            plan,
            manifest_dir,
            parsed,
            max_steps,
            interactive,
            diag,
            timeline_output,
            em1,
        ),
        other => {
            error!(
                target: "boot",
                "boot for CPU architecture '{}' is not implemented yet",
                other.name()
            );
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_manifest::{load_document_from_str, ManifestDocument};

    fn expanded(text: &str) -> rhetsim_manifest::ExpandedManifest {
        let loaded = load_document_from_str(text).expect("manifest");
        let ManifestDocument::Expanded(expanded) = loaded.document else {
            panic!("expected expanded manifest");
        };
        expanded
    }

    #[test]
    fn detects_riscv_root_architecture() {
        let expanded = expanded(
            r#"
schema_version = 2
name = "arch-dispatch"

[[domains]]
id = "root"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
"#,
        );
        let view = DomainView::root(&expanded).expect("root view");
        assert_eq!(
            detect_root_arch(&view).expect("detect"),
            Some(CpuArch::Riscv)
        );
        assert_eq!(
            validate_root(&view, Some(CpuArch::Riscv)),
            Err("boot requires a rhetsim-mem-dram unit".to_string())
        );
    }

    #[test]
    fn rejects_mixed_root_architectures() {
        let expanded = expanded(
            r#"
schema_version = 2
name = "mixed-arch"

[[domains]]
id = "root"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"

[[domains.units]]
id = "cpu1"
kind = "rhetsim-cpu-arm"
"#,
        );
        let view = DomainView::root(&expanded).expect("root view");
        let error = detect_root_arch(&view).expect_err("mixed architectures");
        assert!(error.contains("mixes CPU architectures"), "{error}");
    }

    #[test]
    fn rejects_unimplemented_root_and_child_architecture() {
        let expanded = expanded(
            r#"
schema_version = 2
name = "arm-dispatch"

[[domains]]
id = "root"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-arm"
"#,
        );
        let view = DomainView::root(&expanded).expect("root view");
        let arch = detect_root_arch(&view).expect("detect");
        assert_eq!(arch, Some(CpuArch::Arm));
        let error = validate_root(&view, arch).expect_err("arm boot reserved");
        assert!(error.contains("not implemented yet"), "{error}");
        let error =
            prepare_child_dtb(&view, None, "", None, 0).expect_err("arm child DTB reserved");
        assert!(error.contains("child DTB"), "{error}");
    }
}
