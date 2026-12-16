//! Test-fixture CLI frontend that registers the hotplug virtio-pci fixture.

fn main() {
    let class =
        rhetsim_misc_hotplug_virtio_pci::hotplug_virtio_pci_class().expect("hotplug fixture class");
    rhetsim_cli::register_extra_component_class(class).expect("register fixture class");
    let args: Vec<String> = std::env::args().collect();
    rhetsim_cli::run_cli_with_args(args);
}
