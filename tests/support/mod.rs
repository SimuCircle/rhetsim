//! Shared helpers for the workspace integration tests.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Repository root (the workspace containing this test package).
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("tests package is inside the workspace")
        .to_path_buf()
}

/// Path to the `rhetsim` binary, building it on demand when needed.
///
/// `CARGO_BIN_EXE_<name>` is only defined for integration tests of the
/// package that owns the binary. The root test package spans the workspace,
/// so it builds the binary itself. This also avoids running a stale binary
/// from a shared `CARGO_TARGET_DIR`. Set `RHETSIM_CLI_BIN` to take ownership
/// of the binary and skip the build.
#[allow(dead_code)]
pub fn cli_bin() -> PathBuf {
    if let Ok(path) = std::env::var("RHETSIM_CLI_BIN") {
        return PathBuf::from(path);
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"));
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args(["build", "-p", "rhetsim-cli", "--bins"])
        .current_dir(repo_root())
        .status()
        .expect("invoke cargo to build rhetsim");
    assert!(status.success(), "cargo build -p rhetsim-cli --bins failed");
    let candidate = target_dir.join("debug").join("rhetsim");
    assert!(
        candidate.is_file(),
        "rhetsim was not produced at {}",
        candidate.display()
    );
    candidate
}

/// Path to the `rhetsim-test` binary, building it on demand when needed.
#[allow(dead_code)]
pub fn test_bin() -> PathBuf {
    if let Ok(path) = std::env::var("RHETSIM_TEST_BIN") {
        return PathBuf::from(path);
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"));
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args(["build", "-p", "rhetsim-test", "--bin", "rhetsim-test"])
        .current_dir(repo_root())
        .status()
        .expect("invoke cargo to build rhetsim-test");
    assert!(status.success(), "cargo build -p rhetsim-test failed");
    let candidate = target_dir.join("debug").join("rhetsim-test");
    assert!(
        candidate.is_file(),
        "rhetsim-test was not produced at {}",
        candidate.display()
    );
    candidate
}

/// Build a workspace package's binary target and return its path.
#[allow(dead_code)]
pub fn build_workspace_bin(package: &str, bin_stem: &str) -> PathBuf {
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"));
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args(["build", "-p", package, "--bin", bin_stem])
        .current_dir(repo_root())
        .status()
        .expect("invoke cargo to build workspace binary");
    assert!(
        status.success(),
        "cargo build -p {package} --bin {bin_stem} failed"
    );
    let candidate = target_dir.join("debug").join(bin_stem);
    assert!(
        candidate.is_file(),
        "binary was not produced at {}",
        candidate.display()
    );
    candidate
}

/// CLI fixture frontend with the hotplug virtio-pci class registered.
#[allow(dead_code)]
pub fn hotplug_fixture_cli_bin() -> PathBuf {
    build_workspace_bin("rhetsim-hotplug-fixture-cli", "rhetsim-hotplug-fixture-cli")
}

/// CLI fixture frontend with the multi-fidelity cross-model class registered.
#[allow(dead_code)]
pub fn cross_model_fixture_cli_bin() -> PathBuf {
    build_workspace_bin(
        "rhetsim-fixture-cross-model",
        "rhetsim-cross-model-fixture-cli",
    )
}

/// Path to the unified `rhetsim` binary (alias of `cli_bin`).
#[allow(dead_code)]
pub fn rhetsim_bin() -> PathBuf {
    cli_bin()
}

/// Build a workspace library package and return the produced `.so` path.
#[allow(dead_code)]
pub fn build_workspace_cdylib(package: &str, lib_stem: &str) -> PathBuf {
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"));
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args(["build", "-p", package])
        .current_dir(repo_root())
        .status()
        .expect("invoke cargo to build fixture cdylib");
    assert!(status.success(), "cargo build -p {package} failed");
    let name = if cfg!(target_os = "macos") {
        format!("lib{lib_stem}.dylib")
    } else {
        format!("lib{lib_stem}.so")
    };
    let candidate = target_dir.join("debug").join(name);
    assert!(
        candidate.is_file(),
        "fixture cdylib was not produced at {}",
        candidate.display()
    );
    candidate
}

/// Record a test skip in the unified skip report.
///
/// Prints the stable `RHETSIM_SKIP <label>: <reason>` line (grep-able in CI
/// logs) and, when `RHETSIM_SKIP_REPORT` names a file, appends a TSV record
/// (`<label>\t<reason>`) so CI and evidence gates can aggregate skipped
/// suites.
pub fn skip(label: &str, reason: &str) {
    eprintln!("RHETSIM_SKIP {label}: {reason}");
    if let Ok(path) = std::env::var("RHETSIM_SKIP_REPORT") {
        use std::io::Write;
        let result = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut file| writeln!(file, "{label}\t{reason}"));
        if let Err(error) = result {
            panic!("failed to write RHETSIM_SKIP_REPORT '{path}': {error}");
        }
    }
}

/// Parse a boolean environment flag (`1`/`true`/`yes`/`on` enable;
/// empty/`0`/`false`/`no`/`off` disable).
#[allow(dead_code)]
pub fn parse_env_flag(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off"
    )
}

/// Read a boolean environment flag using [`parse_env_flag`].
#[allow(dead_code)]
pub fn env_flag_enabled(name: &str) -> bool {
    match std::env::var(name) {
        Ok(value) => parse_env_flag(&value),
        Err(_) => false,
    }
}

/// Record a missing ARM64 asset skip, or fail the test when assets are
/// mandatory (`RHETSIM_REQUIRE_ARM64=1`).
#[allow(dead_code)]
pub fn skip_missing_arm64_asset(test: &str, reason: &str) {
    if env_flag_enabled("RHETSIM_REQUIRE_ARM64") {
        panic!("{test}: {reason} (RHETSIM_REQUIRE_ARM64 is set)");
    }
    skip(test, reason);
}

/// Whether the KVM-backed test should run.
///
/// When `/dev/kvm` is unavailable the test skips on ordinary hosts. On a KVM
/// runner (`RHETSIM_REQUIRE_KVM=1`) the same condition fails the test so a
/// missing or inaccessible device can never turn a mandatory KVM gate into a
/// silent pass.
#[allow(dead_code)]
pub fn require_kvm(test: &str) -> bool {
    if rhetsim_cpu_x86::KvmCpu::available() {
        return true;
    }
    if env_flag_enabled("RHETSIM_REQUIRE_KVM") {
        panic!("{test}: /dev/kvm is required (RHETSIM_REQUIRE_KVM is set) but unavailable");
    }
    skip(test, "/dev/kvm is unavailable");
    false
}
