//! Aggregate/link anchor for built-in component crates.
//!
//! `linkme` registrations only survive if their component crate is linked into
//! the final binary. The `pub use` lines below are intentional anchors; the
//! CLI depends on this crate and therefore sees every built-in class.

pub use rhetsim_ai2d_k230_perf;
pub use rhetsim_bus_pci;
pub use rhetsim_cpu_arm;
pub use rhetsim_cpu_riscv;
pub use rhetsim_cpu_x86;
pub use rhetsim_dpu_sapphire;
pub use rhetsim_gpgpu_hetero;
pub use rhetsim_intc_clint;
pub use rhetsim_intc_gicv3;
pub use rhetsim_intc_plic;
pub use rhetsim_io_dma;
pub use rhetsim_io_i2c_dw;
pub use rhetsim_io_k230_media;
pub use rhetsim_io_mailbox;
pub use rhetsim_io_rng;
pub use rhetsim_io_sdhci;
pub use rhetsim_io_uart;
pub use rhetsim_k230_ai2d;
pub use rhetsim_k230_pipeline_perf;
pub use rhetsim_kit;
pub use rhetsim_kpu_k230;
pub use rhetsim_kpu_k230_perf;
pub use rhetsim_mem_dram;
pub use rhetsim_mem_gddr;
pub use rhetsim_mem_sram;
pub use rhetsim_misc_composite_npu;
pub use rhetsim_misc_hotplug_endpoint;
pub use rhetsim_misc_k230;
pub use rhetsim_misc_sifive_test;
pub use rhetsim_npu_selfdef;
pub use rhetsim_virtio;
pub use rhetsim_virtio_blk;
pub use rhetsim_virtio_console;
pub use rhetsim_virtio_net;
pub use rhetsim_virtio_rng;

pub mod boot;
pub use rhetsim_k230_pipeline_perf::pipeline;
pub mod profile;
pub use profile::profile_composers;

use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_kit::class::ComponentError;

/// Build the catalog from all linked component registrations.
///
/// The `pub use` anchors above link each component crate into this binary so
/// its `linkme` `register_component!`/`register_model_provider!` entries
/// survive section garbage collection; no per-crate `register()` function is
/// required.
pub fn builtin_catalog() -> Result<ComponentCatalog, ComponentError> {
    ComponentCatalog::builtin()
}
