//! Generic-platform AArch64 manifest/DTB integration checks.
//!
//! D2-A (2026-12-25) deliberately removed ARM `mttcg_hart` exposure until the
//! shared-monitor/fence-epoch/icache/memory-order backlog is complete, so the
//! generic CLI boot platform (which drives free-running scopes) no longer
//! executes ARM boot documents. These tests therefore keep the CLI manifest,
//! boot-plan and generated-DTB integration coverage; executable bare-metal,
//! ARM64 Image/initrd, FP/NEON/LSE and spin-table semantics are covered by the
//! deterministic component tests in `tests/components/cpu-arm/arm_boot.rs`,
//! `tests/unit/rhetsim-cpu-arm/{boot,fp_lse}/tests.rs` and
//! `tests/manifest/boot_plan.rs`. CLI ARM boot execution is deferred with the
//! D2-A backlog item.

#[path = "../support/mod.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn temp_dir(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-arm-boot-{name}-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run(args: &[&str]) -> Output {
    Command::new(support::cli_bin())
        .args(args)
        .output()
        .expect("run rhetsim")
}

fn minimal_arm64_image(text_offset: u64) -> Vec<u8> {
    let mut image = vec![0u8; 64];
    image[0..4].copy_from_slice(&0x1400_0000u32.to_le_bytes()); // B .
    image[8..16].copy_from_slice(&text_offset.to_le_bytes());
    image[16..24].copy_from_slice(&64u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    image
}

fn write_manifest(dir: &Path, cpus: u32, kernel_name: &str, extra_boot: &str) {
    let cpu_units = (0..cpus)
        .map(|index| {
            format!(
                r#"
[[units]]
id = "cpu{index}"
kind = "rhetsim-cpu-arm"
[units.config]
mem_base = 0x80000000
"#
            )
        })
        .collect::<String>();
    let initiators = (0..cpus)
        .map(|index| format!("\"cpu{index}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let gic_irqs = cpus as u64 * 0x20000 + 0x10000;
    let manifest = format!(
        r#"name = "arm-baremetal-platform"

[boot]
kernel = "{kernel_name}"
{extra_boot}

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 0x80000000
size_mb = 16

[[units]]
id = "gic0"
kind = "rhetsim-intc-gicv3"
[units.config]
base = 0x08000000
num_cpus = {cpus}

{cpu_units}

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
[units.config]
base = 0x10000000

[[units]]
id = "test0"
kind = "rhetsim-misc-sifive-test"
[units.config]
base = 0x00100000

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = [{initiators}]
targets = [
  {{ unit = "dram0", base = 0x80000000, size = 16777216 }},
  {{ unit = "gic0", base = 0x08000000, size = {gic_irqs} }},
  {{ unit = "uart0", base = 0x10000000, size = 4096 }},
  {{ unit = "test0", base = 0x00100000, size = 4096 }},
]
"#
    );
    std::fs::write(dir.join("manifest.toml"), manifest).expect("write manifest");
}

#[test]
fn arm_manifest_only_soc_validates_and_dry_runs() {
    let dir = temp_dir("manifest-only");
    std::fs::write(dir.join("kernel.bin"), minimal_arm64_image(0)).expect("write kernel");
    write_manifest(&dir, 1, "kernel.bin", "");
    let manifest = dir.join("manifest.toml");
    let path = manifest.to_str().expect("manifest path");

    let validated = run(&["validate", path]);
    let stderr = String::from_utf8_lossy(&validated.stderr);
    assert!(validated.status.success(), "{stderr}");
    assert!(
        String::from_utf8_lossy(&validated.stdout).contains("valid: arm-baremetal-platform"),
        "{}",
        String::from_utf8_lossy(&validated.stdout)
    );

    let dry = run(&["run", path, "--dry-run"]);
    let stderr = String::from_utf8_lossy(&dry.stderr);
    assert!(dry.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(
        stdout.contains("Boot asset plan for 'arm-baremetal-platform':"),
        "{stdout}"
    );
    assert!(
        stdout.contains("kernel  manifest=\"kernel.bin\""),
        "{stdout}"
    );
    assert!(
        stdout.contains("dtb  generated from the domain view"),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn arm64_image_with_initrd_validates_and_plans_assets() {
    let dir = temp_dir("image");
    std::fs::write(dir.join("Image"), minimal_arm64_image(0x1000)).expect("write Image");
    std::fs::write(dir.join("initrd.cpio"), b"070701INITRD").expect("write initrd");
    write_manifest(
        &dir,
        1,
        "Image",
        "initrd = \"initrd.cpio\"\ninitrd_addr = 0x80C00000\nappend = \"console=ttyAMA0\"",
    );
    let manifest = dir.join("manifest.toml");
    let path = manifest.to_str().expect("manifest path");

    let validated = run(&["validate", path]);
    let stderr = String::from_utf8_lossy(&validated.stderr);
    assert!(validated.status.success(), "{stderr}");

    let dry = run(&["run", path, "--dry-run"]);
    let stderr = String::from_utf8_lossy(&dry.stderr);
    assert!(dry.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(
        stdout.contains("Boot asset plan for 'arm-baremetal-platform':"),
        "{stdout}"
    );
    assert!(stdout.contains("kernel  manifest=\"Image\""), "{stdout}");
    assert!(
        stdout.contains("initrd  manifest=\"initrd.cpio\""),
        "{stdout}"
    );
    assert!(
        stdout.contains("dtb  generated from the domain view"),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
