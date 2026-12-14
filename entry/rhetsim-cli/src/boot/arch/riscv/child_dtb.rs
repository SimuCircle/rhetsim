//! RISC-V child-domain DTB preparation.

use rhetsim_dtb::{DtbBuilder, DtbOptions, RiscvProfileSource};
use rhetsim_fdt::{patch_chosen_bytes, ChosenPatch, Fdt};
use rhetsim_manifest::DomainView;

/// Prepare the RISC-V child DTB: patch an explicit blob or generate one from
/// the child `DomainView`.
pub(crate) fn prepare_child_dtb(
    view: &DomainView<'_>,
    explicit: Option<&[u8]>,
    bootargs: &str,
    initrd: Option<(u64, u64)>,
    dtb_addr: u64,
) -> Result<Vec<u8>, String> {
    let cpus = view.units_of_kind("rhetsim-cpu-riscv").count();
    if let Some(data) = explicit {
        let nodes = rhetsim_manifest::dtb::count_cpu_nodes_bytes(data)
            .map_err(|error| format!("child DTB: {error}"))?;
        if nodes != cpus {
            return Err(format!(
                "child DTB has {nodes} CPU node(s) but the domain has {cpus}"
            ));
        }
        return patch_chosen_bytes(
            data,
            &ChosenPatch {
                bootargs: Some(bootargs.to_string()),
                initrd: Some(initrd.unwrap_or((0, 0))),
            },
        )
        .map_err(|error| format!("child DTB: {error}"));
    }

    let mut manifest = view.to_manifest();
    for unit in &mut manifest.units {
        if unit.kind != "rhetsim-cpu-riscv" {
            continue;
        }
        if !unit.config.is_object() {
            unit.config = serde_json::json!({});
        }
        let config = unit
            .config
            .as_object_mut()
            .expect("config was normalized above");
        if !config.contains_key("cpu_type") && !config.contains_key("isa") {
            config.insert(
                "cpu_type".to_string(),
                serde_json::Value::String("rhetsim-rv64imac".to_string()),
            );
        }
    }
    let uart = view
        .first_of_kind("rhetsim-io-uart")
        .ok_or_else(|| "child DTB generation requires a UART".to_string())?;
    let options = DtbOptions {
        model: "rhetsim,riscv-virt".to_string(),
        compatible: "riscv-virtio".to_string(),
        bootargs: Some(bootargs.to_string()),
        initrd,
        uart_irq: view.irq_number(&uart.id).unwrap_or(10),
        include_test: false,
        dtb_addr: Some(dtb_addr),
        ..DtbOptions::default()
    };
    let bytes = DtbBuilder::new(&manifest, &RiscvProfileSource)
        .map_err(|error| format!("child DTB: {error}"))?
        .options(options)
        .build()
        .map_err(|error| format!("child DTB: {error}"))?;
    Fdt::parse(&bytes).map_err(|error| format!("child DTB: {error}"))?;
    Ok(bytes)
}
