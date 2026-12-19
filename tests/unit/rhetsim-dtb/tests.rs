use rhetsim_dtb::*;
use rhetsim_fdt::Fdt;
use rhetsim_manifest::load_from_file;
use rhetsim_manifest::manifest::Manifest;
use std::path::{Path, PathBuf};

fn reference(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../platforms/reference")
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
