//! Real ARM64 Linux boot through the generic platform manifest/DTB path.
//!
//! Requires the cached ARM64 Linux `Image` and minimal initramfs built by the
//! dev-platform (`scripts/build-arm64-kernel.sh` and
//! `scripts/build-arm64-initramfs.sh`). Asset paths can be overridden with
//! `RHETSIM_ARM64_KERNEL` / `RHETSIM_ARM64_INITRD`; otherwise the newest
//! cached artifacts under the platform workspace are used. Missing assets are
//! skipped through `support::skip`, or fail when `RHETSIM_REQUIRE_ARM64=1`.

#[path = "../support/mod.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

fn temp_dir(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-arm64-linux-{name}-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn platform_root() -> Option<PathBuf> {
    let mut cursor: Option<&Path> = Some(&support::repo_root());
    while let Some(path) = cursor {
        if path.join("env/versions.toml").is_file() && path.join("scripts/lib/common.sh").is_file()
        {
            return Some(path.to_path_buf());
        }
        cursor = path.parent();
    }
    None
}

fn newest_named(root: &Path, file_name: &str, depth: usize) -> Option<PathBuf> {
    if depth > 4 || !root.is_dir() {
        return None;
    }
    let mut best: Option<(SystemTime, PathBuf)> = None;
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let candidate = if metadata.is_dir() {
            newest_named(&path, file_name, depth + 1)
        } else if path.file_name().and_then(|name| name.to_str()) == Some(file_name) {
            Some(path)
        } else {
            None
        };
        if let Some(candidate) = candidate {
            let modified = std::fs::metadata(&candidate)
                .and_then(|meta| meta.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if best
                .as_ref()
                .is_none_or(|(best_time, _)| modified > *best_time)
            {
                best = Some((modified, candidate));
            }
        }
    }
    best.map(|(_, path)| path)
}

fn resolve_asset(
    env_name: &str,
    file_name: &str,
    build_script: &str,
    platform_root: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(value) = std::env::var_os(env_name).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(value);
        if path.is_file() {
            return path
                .canonicalize()
                .map_err(|error| format!("{env_name} cannot be resolved: {error}"));
        }
        return Err(format!("{env_name}={} is not a file", path.display()));
    }
    if let Some(root) = platform_root {
        let build_root = root.join("workspace/shared/build/linux-arm64");
        if let Some(path) = newest_named(&build_root, file_name, 0) {
            return path
                .canonicalize()
                .map_err(|error| format!("cached ARM64 asset cannot be resolved: {error}"));
        }
        return Err(format!(
            "no {file_name} found under {}; run scripts/{build_script} or set {env_name}",
            build_root.display()
        ));
    }
    Err(format!(
        "no platform workspace discovered; set {env_name} or run scripts/{build_script}"
    ))
}

fn write_manifest(dir: &Path, kernel: &Path, initrd: &Path, name: &str, cpus: usize) {
    let cpu_units: String = (0..cpus)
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
        .collect();
    let initiators = (0..cpus)
        .map(|index| format!("\"cpu{index}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let gic_size = 0x10000 + cpus * 0x20000;
    let manifest = format!(
        r#"name = "{name}"

[boot]
kernel = "{}"
initrd = "{}"
initrd_addr = 0x84000000
append = "console=ttyS0 earlycon=uart8250,mmio,0x10000000"

[[units]]
id = "dram0"
kind = "rhetsim-mem-dram"
[units.config]
base = 0x80000000
size_mb = 128

[[units]]
id = "gic0"
kind = "rhetsim-intc-gicv3"
[units.config]
base = 0x08000000
num_cpus = {cpus}
num_irqs = 64
{cpu_units}
[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
[units.config]
base = 0x10000000
irq_cells = 3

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
  {{ unit = "dram0", base = 0x80000000, size = 134217728 }},
  {{ unit = "gic0", base = 0x08000000, size = {gic_size} }},
  {{ unit = "uart0", base = 0x10000000, size = 4096 }},
  {{ unit = "test0", base = 0x00100000, size = 4096 }},
]

[[buses]]
kind = "irq"
id = "gic-irq"

[[buses.connections]]
from = "uart0"
to = "gic0"
port = "irq"
irq = 42
"#,
        kernel.display(),
        initrd.display()
    );
    std::fs::write(dir.join("manifest.toml"), manifest).expect("write manifest");
}

fn resolve_assets(test: &str) -> Option<(PathBuf, PathBuf)> {
    let root = platform_root();
    let kernel = match resolve_asset(
        "RHETSIM_ARM64_KERNEL",
        "Image",
        "build-arm64-kernel.sh",
        root.as_deref(),
    ) {
        Ok(path) => path,
        Err(reason) => {
            support::skip_missing_arm64_asset(test, &reason);
            return None;
        }
    };
    let initrd = match resolve_asset(
        "RHETSIM_ARM64_INITRD",
        "initramfs.cpio",
        "build-arm64-initramfs.sh",
        root.as_deref(),
    ) {
        Ok(path) => path,
        Err(reason) => {
            support::skip_missing_arm64_asset(test, &reason);
            return None;
        }
    };
    Some((kernel, initrd))
}

fn assert_clean_arm64_boot(output: &std::process::Output, markers: &[&str]) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "ARM64 Linux boot failed (status {:?})\nstderr:\n{stderr}\nstdout:\n{stdout}",
        output.status
    );
    assert!(
        stderr.contains("guest poweroff requested")
            && stderr.contains("Boot SUCCESS: guest powered off"),
        "guest did not finish through the ShutdownSink poweroff path:\n{stderr}"
    );
    assert!(
        stderr.contains("generated"),
        "platform did not generate a DTB:\n{stderr}"
    );
    for marker in markers {
        assert!(
            stdout.contains(marker),
            "missing boot marker {marker:?} in UART output:\n{stdout}"
        );
    }
    assert!(
        !stdout.contains("RHETSIM_ARM64_INIT_REBOOT_FAILED"),
        "init reboot syscall failed:\n{stdout}"
    );
    assert!(
        !stdout.contains("Kernel panic"),
        "kernel panicked:\n{stdout}"
    );
}

#[test]
fn arm64_linux_boots_to_init_and_powers_off() {
    const TEST: &str = "arm64_linux_boot";
    let Some((kernel, initrd)) = resolve_assets(TEST) else {
        return;
    };

    let dir = temp_dir("boot");
    write_manifest(&dir, &kernel, &initrd, "arm64-linux-test", 1);
    let manifest = dir.join("manifest.toml");
    let output = Command::new(support::cli_bin())
        .arg(&manifest)
        .args(["--batch", "--no-jit", "--steps", "40000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert_clean_arm64_boot(
        &output,
        &[
            "Linux version",
            "Machine model: rhetsim,arm64-linux-test",
            "CPU: All CPU(s) started at EL1",
            "smp: Brought up 1 node, 1 CPU",
            "arch_timer: cp15 timer(s) running at 62.50MHz (virt).",
            "GICv3: 64 SPIs implemented",
            "GICv3: CPU0: found redistributor 0 region 0:0x0000000008010000",
            "10000000.serial: ttyS0 at MMIO 0x10000000",
            "Run /init as init process",
            "RHETSIM_ARM64_INIT_BEGIN",
            "RHETSIM_ARM64_INIT_OK",
            "reboot: Power down",
        ],
    );
}

#[test]
fn arm64_linux_smp_boots_two_harts_to_init_and_powers_off() {
    const TEST: &str = "arm64_linux_smp_boot";
    let Some((kernel, initrd)) = resolve_assets(TEST) else {
        return;
    };

    let dir = temp_dir("smp");
    write_manifest(&dir, &kernel, &initrd, "arm64-linux-smp-test", 2);
    let manifest = dir.join("manifest.toml");
    let output = Command::new(support::cli_bin())
        .arg(&manifest)
        .args(["--batch", "--no-jit", "--steps", "70000000"])
        .output()
        .expect("run rhetsim");
    let _ = std::fs::remove_dir_all(&dir);

    assert_clean_arm64_boot(
        &output,
        &[
            "Linux version",
            "Machine model: rhetsim,arm64-linux-smp-test",
            "CPU: All CPU(s) started at EL1",
            "arch_timer: cp15 timer(s) running at 62.50MHz (virt).",
            "GICv3: 64 SPIs implemented",
            "GICv3: CPU0: found redistributor 0 region 0:0x0000000008010000",
            "smp: Bringing up secondary CPUs ...",
            "Detected PIPT I-cache on CPU1",
            "GICv3: CPU1: found redistributor 1 region 0:0x0000000008030000",
            "CPU1: Booted secondary processor 0x0000000001 [0x410fd030]",
            "smp: Brought up 1 node, 2 CPUs",
            "SMP: Total of 2 processors activated.",
            "alternatives: applying system-wide alternatives",
            "10000000.serial: ttyS0 at MMIO 0x10000000",
            "Run /init as init process",
            "RHETSIM_ARM64_INIT_BEGIN",
            "RHETSIM_ARM64_INIT_OK",
            "reboot: Power down",
        ],
    );
}
