//! RISC-V quick-mode machine providers.
//!
//! The presets mirror the historical `quick.rs` manifest builder so the
//! control-flow extraction stays behavior-preserving.

use crate::provider::{MachineProvider, MachineRegistry};
use crate::request::Overrides;
use rhetsim_core::error::{OmniError, OmniResult};
use rhetsim_cpu_profile::RiscvCpuType;
use rhetsim_manifest::manifest::{BootDesc, BusDesc, Manifest, MemTargetDesc, UnitDesc};
use serde_json::json;
use std::sync::Arc;

const DRAM_BASE: u64 = 0x8000_0000;
const CLINT_BASE: u64 = 0x0200_0000;
const PLIC_BASE: u64 = 0x0c00_0000;
const UART_BASE: u64 = 0x1000_0000;
const CLINT_SIZE: u64 = 0x1_0000;
const PLIC_SIZE: u64 = 0x400_0000;
const UART_SIZE: u64 = 0x100;
const VIRTIO_MMIO_FIRST_BASE: u64 = 0x1000_1000;
const VIRTIO_MMIO_FIRST_IRQ: u32 = 1;
const VIRTIO_MMIO_SIZE: u64 = 0x1000;
const DEFAULT_MEMORY: u64 = 64 * 1024 * 1024;
const DEFAULT_SMP: usize = 2;

/// One of the built-in RISC-V quick machines.
#[derive(Clone, Copy)]
pub struct RiscvQuickProvider {
    name: &'static str,
    aliases: &'static [&'static str],
    default_cpu: &'static str,
}

const RISCV_VIRT: RiscvQuickProvider = RiscvQuickProvider {
    name: "riscv-virt",
    aliases: &["virt"],
    default_cpu: "rhetsim-rv64imac",
};

const RISCV_VIRT_ADVANCED: RiscvQuickProvider = RiscvQuickProvider {
    name: "riscv-virt-advanced",
    aliases: &["advanced"],
    default_cpu: "rhetsim-rv64-advanced",
};

const K230: RiscvQuickProvider = RiscvQuickProvider {
    name: "k230",
    aliases: &[],
    default_cpu: "thead-c908",
};

const VISIONFIVE2: RiscvQuickProvider = RiscvQuickProvider {
    name: "visionfive2",
    aliases: &[],
    default_cpu: "sifive-u74",
};

const RISCV_PROVIDERS: &[RiscvQuickProvider] =
    &[RISCV_VIRT, RISCV_VIRT_ADVANCED, K230, VISIONFIVE2];

impl MachineProvider for RiscvQuickProvider {
    fn name(&self) -> &'static str {
        self.name
    }

    fn aliases(&self) -> &'static [&'static str] {
        self.aliases
    }

    fn build(&self, overrides: &Overrides) -> OmniResult<Manifest> {
        build_manifest(self.name, overrides).map_err(OmniError::InvalidConfig)
    }
}

/// Registry with all built-in RISC-V quick providers.
pub fn default_registry() -> MachineRegistry {
    let mut registry = MachineRegistry::new();
    for provider in RISCV_PROVIDERS {
        registry
            .register(Arc::new(*provider))
            .expect("built-in machine providers must be unique");
    }
    registry
}

fn provider_for(machine: &str) -> Result<&'static RiscvQuickProvider, String> {
    RISCV_PROVIDERS
        .iter()
        .find(|provider| {
            provider.name == machine || provider.aliases.iter().any(|alias| *alias == machine)
        })
        .ok_or_else(|| {
            format!("unknown machine '{machine}' (expected virt, advanced, k230 or visionfive2)")
        })
}

/// Canonical provider name for a quick machine alias.
pub fn canonical_name(machine: &str) -> Result<&'static str, String> {
    Ok(provider_for(machine)?.name)
}

/// Resolve the CPU profile for a machine, applying the machine default.
pub fn default_cpu_profile(machine: &str, requested: Option<&str>) -> Result<String, String> {
    let provider = provider_for(machine)?;
    let requested = requested.unwrap_or(provider.default_cpu);
    let alias = match requested {
        "rv64imac" | "imac" => "rhetsim-rv64imac",
        "rv64-advanced" | "advanced" => "rhetsim-rv64-advanced",
        "u74" => "sifive-u74",
        "c908" => "thead-c908",
        "c908-full" => "thead-c908-full",
        "c908-v" => "thead-c908-v",
        other => other,
    };
    let cpu = RiscvCpuType::parse(alias)
        .map_err(|error| format!("unknown CPU profile '{requested}': {error}"))?;
    cpu.ensure_implemented()
        .map_err(|error| format!("CPU profile '{requested}': {error}"))?;
    Ok(cpu.name().to_string())
}

/// Build the flat author manifest for a RISC-V quick machine.
pub fn build_manifest(machine: &str, overrides: &Overrides) -> Result<Manifest, String> {
    let name = canonical_name(machine)?;
    let profile = default_cpu_profile(machine, overrides.cpu.as_deref())?;
    let memory = overrides.memory.unwrap_or(DEFAULT_MEMORY);
    let smp = overrides.smp.unwrap_or(DEFAULT_SMP);
    let plic_contexts = smp
        .checked_mul(2)
        .ok_or_else(|| "-smp is too large".to_string())?;

    let mut units = vec![
        unit(
            "dram0",
            "rhetsim-mem-dram",
            json!({ "size": memory, "base": DRAM_BASE }),
        ),
        unit(
            "clint0",
            "rhetsim-intc-clint",
            json!({ "num_harts": smp, "base": CLINT_BASE }),
        ),
        unit(
            "plic0",
            "rhetsim-intc-plic",
            json!({
                "num_sources": 64,
                "num_contexts": plic_contexts,
                "base": PLIC_BASE,
            }),
        ),
        unit("uart0", "rhetsim-io-uart", json!({})),
    ];

    let cores_per_socket = match overrides.sockets {
        Some(sockets) if sockets > 0 && smp.is_multiple_of(sockets) => Some(smp / sockets),
        Some(_) => {
            return Err("-smp sockets must be non-zero and divide the hart count".to_string())
        }
        None => None,
    };
    let mut initiators = Vec::with_capacity(smp);
    for index in 0..smp {
        let id = format!("rv-core{index}");
        let mut cpu_config = json!({ "mem_base": DRAM_BASE, "cpu_type": profile });
        if let Some(cores_per_socket) = cores_per_socket {
            cpu_config["socket"] = json!(index / cores_per_socket);
        }
        units.push(unit(&id, "rhetsim-cpu-riscv", cpu_config));
        initiators.push(id);
    }

    let mut targets = vec![
        target("dram0", DRAM_BASE, memory),
        target("clint0", CLINT_BASE, CLINT_SIZE),
        target("plic0", PLIC_BASE, PLIC_SIZE),
        target("uart0", UART_BASE, UART_SIZE),
    ];
    for (index, disk) in overrides.virtio_blk.iter().enumerate() {
        let id = format!("virtio-blk{index}");
        let base = VIRTIO_MMIO_FIRST_BASE + index as u64 * VIRTIO_MMIO_SIZE;
        units.push(unit(
            &id,
            "rhetsim-io-virtio-blk",
            json!({
                "disk": disk.to_string_lossy().into_owned(),
                "base": base,
                "irq": VIRTIO_MMIO_FIRST_IRQ + index as u32,
            }),
        ));
        targets.push(target(&id, base, VIRTIO_MMIO_SIZE));
    }

    let buses = vec![BusDesc::Mem {
        id: "sys-bus".to_string(),
        overlap: false,
        initiators,
        targets,
    }];

    Ok(Manifest {
        name: name.to_string(),
        templates: Vec::new(),
        units,
        buses,
        boot: BootDesc {
            firmware: overrides
                .firmware
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            kernel: overrides
                .kernel
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            initrd: overrides
                .initrd
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            dtb: None,
            append: overrides.append.clone(),
            ..BootDesc::default()
        },
        profile: None,
    })
}

fn unit(id: &str, kind: &str, config: serde_json::Value) -> UnitDesc {
    UnitDesc {
        id: id.to_string(),
        kind: kind.to_string(),
        template: None,
        backend: Default::default(),
        timing: Default::default(),
        fidelity: None,
        config,
        sub_units: Vec::new(),
        count: None,
        execution: None,
        depends_on: Vec::new(),
    }
}

fn target(unit: &str, base: u64, size: u64) -> MemTargetDesc {
    MemTargetDesc {
        unit: unit.to_string(),
        base,
        size: Some(size),
        visible_to: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_resolve_to_canonical_names() {
        assert_eq!(canonical_name("virt").unwrap(), "riscv-virt");
        assert_eq!(canonical_name("advanced").unwrap(), "riscv-virt-advanced");
        assert_eq!(canonical_name("k230").unwrap(), "k230");
        assert!(canonical_name("missing").is_err());
    }

    #[test]
    fn cpu_defaults_follow_the_machine() {
        assert_eq!(
            default_cpu_profile("virt", None).unwrap(),
            "rhetsim-rv64imac"
        );
        assert_eq!(default_cpu_profile("k230", None).unwrap(), "thead-c908");
        assert_eq!(
            default_cpu_profile("k230", Some("c908-full")).unwrap(),
            "thead-c908-full"
        );
    }

    #[test]
    fn quick_manifest_matches_the_preset_shape() {
        let manifest = build_manifest("virt", &Overrides::default()).unwrap();
        assert_eq!(manifest.name, "riscv-virt");
        assert_eq!(manifest.units.len(), 4 + DEFAULT_SMP);
        let cpu = manifest
            .units
            .iter()
            .find(|unit| unit.kind == "rhetsim-cpu-riscv")
            .expect("CPU unit");
        assert_eq!(cpu.config["cpu_type"].as_str(), Some("rhetsim-rv64imac"));
        assert_eq!(cpu.config["mem_base"].as_u64(), Some(DRAM_BASE));
    }

    #[test]
    fn overlay_memory_and_smp_are_applied() {
        let overrides = Overrides {
            memory: Some(128 * 1024 * 1024),
            smp: Some(4),
            ..Overrides::default()
        };
        let manifest = build_manifest("k230", &overrides).unwrap();
        assert_eq!(manifest.units.len(), 4 + 4);
        let dram = manifest
            .units
            .iter()
            .find(|unit| unit.id == "dram0")
            .expect("DRAM unit");
        assert_eq!(
            dram.config["size"].as_u64(),
            Some(128 * 1024 * 1024)
        );
    }
}
