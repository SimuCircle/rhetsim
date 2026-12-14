//! DTB construction from platform manifests.
//!
//! The generic FDT parser/serializer lives in `rhetsim-fdt`; this crate maps a
//! loaded [`rhetsim_manifest::Manifest`] to the device tree a machine boots,
//! dispatching to a per-architecture builder module.

mod aarch64;
mod riscv;

use rhetsim_cpu_profile::{lookup as lookup_cpu_profile, CpuArch};
use rhetsim_fdt::Fdt;
use rhetsim_manifest::manifest::Manifest;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DtbError {
    #[error("{0}")]
    Invalid(String),
    #[error("fdt: {0}")]
    Fdt(#[from] rhetsim_fdt::FdtError),
}

impl DtbError {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

/// Resolve an architecture profile name to the ISA string it advertises.
pub trait CpuProfileSource {
    fn dts_isa(&self, arch: CpuArch, model: &str) -> Option<&'static str>;
}

/// Profile source backed by the shared CPU profile registry.
pub struct RiscvProfileSource;

impl CpuProfileSource for RiscvProfileSource {
    fn dts_isa(&self, arch: CpuArch, model: &str) -> Option<&'static str> {
        lookup_cpu_profile(arch, model)
            .ok()
            .map(|profile| profile.dts_isa)
    }
}

#[derive(Debug, Clone)]
pub struct DtbOptions {
    pub model: String,
    pub compatible: String,
    pub bootargs: Option<String>,
    pub initrd: Option<(u64, u64)>,
    pub timebase_frequency: u32,
    pub uart_clock_frequency: u32,
    pub uart_irq: u32,
    /// Emit the SiFive test/poweroff/reboot syscon nodes (root platforms).
    pub include_test: bool,
    /// Placement hint for the caller; not encoded in the DTB.
    pub dtb_addr: Option<u64>,
}

impl Default for DtbOptions {
    fn default() -> Self {
        Self {
            model: "rhetsim,riscv-virt".to_string(),
            compatible: "riscv-virtio".to_string(),
            bootargs: None,
            initrd: None,
            timebase_frequency: 10_000_000,
            uart_clock_frequency: 3_686_400,
            uart_irq: 10,
            include_test: true,
            dtb_addr: None,
        }
    }
}

/// Architecture-dispatched DTB builder.
pub struct DtbBuilder<'a> {
    inner: ArchBuilder<'a>,
}

enum ArchBuilder<'a> {
    Riscv(riscv::DtbBuilder<'a>),
}

impl<'a> DtbBuilder<'a> {
    pub fn new(
        manifest: &'a Manifest,
        profiles: &'a dyn CpuProfileSource,
    ) -> Result<Self, DtbError> {
        let arch = detect_arch(manifest)?;
        let inner = match arch {
            CpuArch::Riscv => ArchBuilder::Riscv(riscv::DtbBuilder::new(manifest, profiles)?),
            other => return Err(aarch64::unsupported(other)),
        };
        Ok(Self { inner })
    }

    pub fn options(mut self, options: DtbOptions) -> Self {
        self.inner = match self.inner {
            ArchBuilder::Riscv(builder) => ArchBuilder::Riscv(builder.options(options)),
        };
        self
    }

    pub fn build(&self) -> Result<Vec<u8>, DtbError> {
        match &self.inner {
            ArchBuilder::Riscv(builder) => builder.build(),
        }
    }

    pub fn build_dts(&self) -> Result<String, DtbError> {
        match &self.inner {
            ArchBuilder::Riscv(builder) => builder.build_dts(),
        }
    }

    pub fn build_tree(&self) -> Result<Fdt, DtbError> {
        match &self.inner {
            ArchBuilder::Riscv(builder) => builder.build_tree(),
        }
    }
}

fn detect_arch(manifest: &Manifest) -> Result<CpuArch, DtbError> {
    let mut arch: Option<CpuArch> = None;
    for unit in &manifest.units {
        let Some(found) = CpuArch::from_unit_kind(&unit.kind) else {
            continue;
        };
        if let Some(existing) = arch {
            if existing != found {
                return Err(DtbError::invalid(format!(
                    "manifest mixes CPU architectures '{}' and '{}'",
                    existing.name(),
                    found.name()
                )));
            }
        } else {
            arch = Some(found);
        }
    }
    arch.ok_or_else(|| DtbError::invalid("manifest has no CPU units"))
}

/// Convenience for callers that have a DTB file rather than bytes.
pub fn read_dtb(path: &Path) -> Result<Fdt, DtbError> {
    let data = std::fs::read(path)
        .map_err(|error| DtbError::invalid(format!("read {}: {error}", path.display())))?;
    Ok(Fdt::parse(&data)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhetsim_manifest::load_from_file;
    use std::path::{Path, PathBuf};

    fn reference(path: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../platforms/reference")
            .join(path)
    }

    fn riscv_manifest() -> Manifest {
        load_from_file(&reference("embedded/riscv-virt/machine.toml")).expect("load manifest")
    }

    #[test]
    fn dispatches_riscv_manifest() {
        let manifest = riscv_manifest();
        let bytes = DtbBuilder::new(&manifest, &RiscvProfileSource)
            .expect("dispatched builder")
            .build()
            .expect("build DTB");
        let fdt = Fdt::parse(&bytes).expect("parse");
        assert_eq!(
            fdt.find("/cpus/cpu@0").expect("cpu0").string("riscv,isa"),
            Some("rv64imac")
        );
    }

    #[test]
    fn rejects_unimplemented_architecture() {
        let mut manifest = riscv_manifest();
        for cpu in manifest
            .units
            .iter_mut()
            .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
        {
            cpu.kind = "rhetsim-cpu-aarch64".to_string();
        }
        let error = DtbBuilder::new(&manifest, &RiscvProfileSource)
            .err()
            .expect("aarch64 DTB is reserved")
            .to_string();
        assert!(error.contains("aarch64"), "{error}");
    }

    #[test]
    fn rejects_mixed_cpu_architectures() {
        let mut manifest = riscv_manifest();
        let mut arm = manifest
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-cpu-riscv")
            .expect("riscv cpu")
            .clone();
        arm.id = "arm-core0".to_string();
        arm.kind = "rhetsim-cpu-arm".to_string();
        manifest.units.push(arm);
        let error = DtbBuilder::new(&manifest, &RiscvProfileSource)
            .err()
            .expect("mixed architecture rejected")
            .to_string();
        assert!(error.contains("mixes CPU architectures"), "{error}");
    }
}
