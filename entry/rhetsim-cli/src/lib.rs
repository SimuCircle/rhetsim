//! rhetsim — load manifest, instantiate platform, run simulation

mod authoring;
pub mod boot;
mod boot_support;
mod checker;
pub mod cli;
mod completion;
pub mod composition;
pub(crate) mod cross_model;
mod dev_monitor;
pub mod frontend;
pub mod inspect;
mod ip;
mod jit;
mod launcher;
mod memory_dump;
pub mod monitor;
mod mttcg;
pub mod options_generated {
    include!(concat!(env!("OUT_DIR"), "/options_generated.rs"));
}
mod overrides;
pub mod profiles;
mod qmp_monitor;
pub mod quick;
pub mod replay;
pub mod report;
mod run_document;
mod signals;
mod subcommands;
pub use rhetsim_control::timebase;

pub use boot::console::{parse_child_stop_markers, parse_child_uart_inputs, ChildUartInputSpec};
pub use boot::plan::boot_plan;
pub(crate) use boot_support::{
    UnitTimingModel, IDLE_BATCH_JUMP, IDLE_HORIZON_TICKS, INIT_OK_MARKER, TIMEBASE_HZ,
};
pub use checker::parse_checker;
pub(crate) use checker::report_checker;
pub use composition::catalog::catalog;
pub use launcher::{
    dispatch, interactive_enabled, raw_args_request_error_json, register_extra_component_class,
    report_cli_error, reset_composition_state, run_cli, run_cli_with_args,
};
pub(crate) use memory_dump::{
    dump_guest_memory, dump_guest_memory_bin, parse_mem_bin_dumps, parse_mem_dumps,
};
pub(crate) use overrides::{
    apply_fidelity_for, apply_fidelity_override, apply_model_family_override,
    boot_overrides_from_args, cfg_bool, expand_document, flat_manifest, model_guarantees_text,
    parse_fidelity, parse_fidelity_for,
};
pub(crate) use report::listing::{
    print_boot_plan, print_boundaries, print_domains, print_power, print_scopes,
};
pub(crate) use run_document::run_document;
pub use run_document::{
    default_time_budget, resolve_time_budget, source_kind, with_run_summary_observer, RunContext,
    RunSummary, RunSummaryObserver, TimeBudget,
};
