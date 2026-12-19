//! Test-fixture CLI frontend that registers the multi-fidelity cross-model
//! fixture class.

fn main() {
    let class = rhetsim_fixture_cross_model::cross_model_fixture_class()
        .expect("cross-model fixture class");
    rhetsim_cli::register_extra_component_class(class).expect("register fixture class");
    let args: Vec<String> = std::env::args().collect();
    rhetsim_cli::run_cli_with_args(args);
}
