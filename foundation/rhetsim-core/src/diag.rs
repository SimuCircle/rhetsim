//! Diagnostic output categories shared by the simulator.
//!
//! RhetSim keeps three output channels apart:
//!
//! * guest console (UART) — plain data, never routed through `tracing`;
//! * simulator log — leveled messages (`error`/`warn`/`info`/`debug`/`trace`);
//! * execution trace — opt-in, category-filtered events that can be written
//!   to a separate file.
//!
//! This module defines the stable target names and the category list. The
//! actual subscriber is installed by the host binary (see `rhetsim-cli`).

/// Stable `tracing` targets for execution trace categories.
///
/// Device code should emit events with these targets; the log layer filters
/// the `rhetsim::trace` prefix out, and the trace layer enables only the
/// categories requested on the command line.
pub mod trace {
    /// 指令退休事件
    pub const EXEC: &str = "rhetsim::trace::exec";
    /// CPU 架构状态事件
    pub const CPU: &str = "rhetsim::trace::cpu";
    /// JIT 基本块事件
    pub const JIT: &str = "rhetsim::trace::jit";
    /// 中断/异常事件
    pub const INT: &str = "rhetsim::trace::int";
    /// PLIC 事件
    pub const PLIC: &str = "rhetsim::trace::plic";
    /// CLINT 事件
    pub const CLINT: &str = "rhetsim::trace::clint";
    /// UART 事件
    pub const UART: &str = "rhetsim::trace::uart";
    /// MMIO 设备寄存器事件
    pub const MMIO: &str = "rhetsim::trace::mmio";
    /// 镜像加载事件
    pub const LOADER: &str = "rhetsim::trace::loader";
}

/// Central registry of `RHETSIM_*` environment variables.
///
/// Runtime code should not scatter raw environment lookups or `eprintln!`
/// debug gates across hot paths. Component diagnostics emit `tracing` events
/// with the targets in [`super::trace`] or the stable component targets
/// (`rhetsim::virtio::*`, `rhetsim::pci`, `rhetsim::x86`, `rhetsim::slirp`,
/// `rhetsim::jit`); `rhetsim-cli` maps the legacy debug variables below to
/// those tracing targets once at startup. Variables that affect execution,
/// timing or diagnostic output are recorded in evidence metadata when set.
pub mod env {
    use std::collections::BTreeMap;

    /// Enable legacy virtio/virtio-net debug traces.
    pub const VIRTIO_DEBUG: &str = "RHETSIM_VIRTIO_DEBUG";
    /// Enable legacy x86 KVM/PCI debug traces.
    pub const X86_DEBUG: &str = "RHETSIM_X86_DEBUG";
    /// Enable legacy virtio INTx debug traces.
    pub const INTX_DEBUG: &str = "RHETSIM_INTX_DEBUG";
    /// Enable legacy virtio-IOMMU debug traces.
    pub const IOMMU_DEBUG: &str = "RHETSIM_IOMMU_DEBUG";
    /// Enable legacy slirp debug traces.
    pub const SLIRP_DEBUG: &str = "RHETSIM_SLIRP_DEBUG";
    /// Legacy JIT tiering threshold override (prefer `--jit-hot-threshold`).
    pub const JIT_HOT: &str = "RHETSIM_JIT_HOT";
    /// Legacy JIT statistics-on-drop switch.
    pub const JIT_STATS: &str = "RHETSIM_JIT_STATS";
    /// RVV encoding census output path (diagnostic file).
    pub const RVV_CENSUS: &str = "RHETSIM_RVV_CENSUS";

    /// Legacy MTTCG enable flag (prefer `--mttcg`).
    pub const MTTCG: &str = "RHETSIM_MTTCG";
    /// Legacy MTTCG mode flag (prefer `--mttcg-mode`).
    pub const MTTCG_MODE: &str = "RHETSIM_MTTCG_MODE";
    /// Legacy MTTCG slice flag (prefer `--mttcg-slice`).
    pub const MTTCG_SLICE: &str = "RHETSIM_MTTCG_SLICE";
    /// Legacy MTTCG clock flag (prefer `--mttcg-clock`).
    pub const MTTCG_CLOCK: &str = "RHETSIM_MTTCG_CLOCK";

    /// Scenario search path list.
    pub const SCENARIOS: &str = "RHETSIM_SCENARIOS";
    /// Local IP library directory.
    pub const IP_DIR: &str = "RHETSIM_IP_DIR";
    /// Bare-metal inner SoC firmware path.
    pub const RISCV_SOC_FIRMWARE: &str = "RHETSIM_RISCV_SOC_FIRMWARE";
    /// Conformance evidence output directory.
    pub const CONFORMANCE_DIR: &str = "RHETSIM_CONFORMANCE_DIR";
    /// Source-tree locator used by authoring and the test frontend.
    pub const SRC: &str = "RHETSIM_SRC";
    /// Legacy builder/pin provenance variables.
    pub const BUILD_VERSION: &str = "RHETSIM_BUILD_VERSION";
    /// Legacy builder commit provenance.
    pub const BUILD_COMMIT: &str = "RHETSIM_BUILD_COMMIT";
    /// Legacy simulator pin provenance.
    pub const SIMULATOR_PIN: &str = "RHETSIM_SIMULATOR_PIN";

    /// Test skip report path.
    pub const SKIP_REPORT: &str = "RHETSIM_SKIP_REPORT";
    /// Test skip allowlist.
    pub const SKIP_ALLOW: &str = "RHETSIM_SKIP_ALLOW";
    /// Require `/dev/kvm` in mandatory test gates.
    pub const REQUIRE_KVM: &str = "RHETSIM_REQUIRE_KVM";
    /// Require ARM64 boot assets in mandatory test gates.
    pub const REQUIRE_ARM64: &str = "RHETSIM_REQUIRE_ARM64";
    /// Forbid every test skip in mandatory gates.
    pub const REQUIRE_ALL: &str = "RHETSIM_REQUIRE_ALL";

    /// Legacy debug switches mapped to tracing targets at CLI startup.
    pub const DEBUG_VARIABLES: &[&str] = &[
        VIRTIO_DEBUG,
        X86_DEBUG,
        INTX_DEBUG,
        IOMMU_DEBUG,
        SLIRP_DEBUG,
    ];

    /// Legacy debug switches mapped to stable tracing targets at CLI startup.
    pub const DEBUG_TRACING_TARGETS: &[(&str, &[&str])] = &[
        (
            VIRTIO_DEBUG,
            &["rhetsim::virtio::net", "rhetsim::virtio::mmio"],
        ),
        (X86_DEBUG, &["rhetsim::x86", "rhetsim::pci"]),
        (INTX_DEBUG, &["rhetsim::virtio::pci"]),
        (IOMMU_DEBUG, &["rhetsim::virtio::iommu"]),
        (SLIRP_DEBUG, &["rhetsim::slirp"]),
        (JIT_STATS, &["rhetsim::jit"]),
    ];

    /// Environment variables that affect execution, timing or diagnostics.
    ///
    /// Path-valued variables are normalized to `"set"` in evidence so absolute
    /// host paths are not embedded in canonical evidence.
    pub const EVIDENCE_VARIABLES: &[&str] = &[
        VIRTIO_DEBUG,
        X86_DEBUG,
        INTX_DEBUG,
        IOMMU_DEBUG,
        SLIRP_DEBUG,
        JIT_HOT,
        JIT_STATS,
        RVV_CENSUS,
        MTTCG,
        MTTCG_MODE,
        MTTCG_SLICE,
        MTTCG_CLOCK,
        SCENARIOS,
        IP_DIR,
        RISCV_SOC_FIRMWARE,
    ];

    const PATH_VARIABLES: &[&str] = &[RVV_CENSUS, SCENARIOS, IP_DIR, RISCV_SOC_FIRMWARE];

    /// Whether `name` is present in the process environment.
    pub fn is_set(name: &str) -> bool {
        std::env::var_os(name).is_some()
    }

    /// Collect set execution/timing/diagnostic switches for evidence metadata.
    pub fn evidence_vars_from<F>(mut get: F) -> BTreeMap<String, String>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut out = BTreeMap::new();
        for &name in EVIDENCE_VARIABLES {
            let Some(value) = get(name) else {
                continue;
            };
            let recorded = if PATH_VARIABLES.contains(&name) || value.is_empty() {
                "set".to_string()
            } else {
                value
            };
            out.insert(name.to_string(), recorded);
        }
        out
    }

    /// Collect set execution/timing/diagnostic switches from the process env.
    pub fn evidence_vars() -> BTreeMap<String, String> {
        evidence_vars_from(|name| std::env::var(name).ok())
    }
}

/// One selectable execution-trace category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TraceCategory {
    /// Retired instructions: hart, PC, privilege, encoding.
    Exec,
    /// Architectural register state after each traced instruction.
    Cpu,
    /// JIT basic-block execution.
    Jit,
    /// Traps, interrupts and trap returns.
    Int,
    /// PLIC claims, completions and configuration writes.
    Plic,
    /// CLINT `mtimecmp` / MSIP writes.
    Clint,
    /// UART device state and interrupt-line transitions.
    Uart,
    /// Accelerator MMIO register writes and completions.
    Mmio,
    /// Image loading.
    Loader,
}

impl TraceCategory {
    /// 所有可选的跟踪类别
    pub const ALL: &'static [TraceCategory] = &[
        Self::Exec,
        Self::Cpu,
        Self::Jit,
        Self::Int,
        Self::Plic,
        Self::Clint,
        Self::Uart,
        Self::Mmio,
        Self::Loader,
    ];

    /// 类别的命令行名称
    pub const fn name(self) -> &'static str {
        match self {
            Self::Exec => "exec",
            Self::Cpu => "cpu",
            Self::Jit => "jit",
            Self::Int => "int",
            Self::Plic => "plic",
            Self::Clint => "clint",
            Self::Uart => "uart",
            Self::Mmio => "mmio",
            Self::Loader => "loader",
        }
    }

    /// 对应的 `tracing` target
    pub const fn target(self) -> &'static str {
        match self {
            Self::Exec => trace::EXEC,
            Self::Cpu => trace::CPU,
            Self::Jit => trace::JIT,
            Self::Int => trace::INT,
            Self::Plic => trace::PLIC,
            Self::Clint => trace::CLINT,
            Self::Uart => trace::UART,
            Self::Mmio => trace::MMIO,
            Self::Loader => trace::LOADER,
        }
    }

    /// 按命令行名称查找类别（不区分大小写）
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|c| c.name().eq_ignore_ascii_case(name))
    }

    /// Parse a comma-separated category list such as `exec,cpu,int`.
    /// The special name `all` expands to every category.
    pub fn parse_list(spec: &str) -> Result<Vec<Self>, String> {
        let mut out = Vec::new();
        for item in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if item.eq_ignore_ascii_case("all") {
                for c in Self::ALL {
                    if !out.contains(c) {
                        out.push(*c);
                    }
                }
                continue;
            }
            let Some(category) = Self::from_name(item) else {
                let known = Self::ALL
                    .iter()
                    .map(|c| c.name())
                    .collect::<Vec<_>>()
                    .join(",");
                return Err(format!(
                    "unknown trace category '{item}' (known: all,{known})"
                ));
            };
            if !out.contains(&category) {
                out.push(category);
            }
        }
        if out.is_empty() {
            return Err("empty trace category list".to_string());
        }
        Ok(out)
    }
}

/// Simulator log level (`--log-level`). Ordered from least to most verbose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// 仅错误
    Error,
    /// 警告及以上
    Warn,
    /// 信息及以上
    Info,
    /// 调试及以上
    Debug,
    /// 全部日志
    Trace,
}

impl LogLevel {
    /// 解析日志级别名称（不区分大小写）
    pub fn parse(level: &str) -> Option<Self> {
        match level.to_ascii_lowercase().as_str() {
            "error" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            "trace" => Some(Self::Trace),
            _ => None,
        }
    }

    /// 日志级别的命令行名称
    pub const fn name(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}
