//! CLI domain, boundary, scope, power and expansion inspection tests.

use crate::fixtures::*;
use crate::helpers::*;

#[test]
fn list_domains_prints_v2_tree() {
    let path = fixture("two-domains", TWO_DOMAINS);
    let output = run(&[path.to_str().expect("path"), "--list-domains"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("Domains (3) for 'two-domains'"), "{stdout}");
    assert!(stdout.contains("root  parent=-"), "{stdout}");
    assert!(stdout.contains("boot=root"), "{stdout}");
    assert!(
        stdout.contains("dpu0  parent=root  execution=local(host_driven)"),
        "{stdout}"
    );
    assert!(stdout.contains("boot=active"), "{stdout}");
    assert!(
        stdout.contains("dpu1  parent=root  execution=passive"),
        "{stdout}"
    );
    assert!(stdout.contains("boot=passive"), "{stdout}");
}

#[test]
fn list_domains_tree_prints_hierarchy_and_requires_list_domains() {
    let path = fixture("two-domains", TWO_DOMAINS);
    let output = run(&[path.to_str().expect("path"), "--list-domains", "--tree"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("Domains (3) for 'two-domains'"), "{stdout}");
    assert!(stdout.contains("\nroot  parent=-"), "{stdout}");
    assert!(
        stdout.contains("├── dpu0  parent=root  execution=local(host_driven)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("└── dpu1  parent=root  execution=passive"),
        "{stdout}"
    );
    let root = stdout.find("\nroot  parent=-").unwrap();
    let dpu0 = stdout.find("├── dpu0").unwrap();
    let dpu1 = stdout.find("└── dpu1").unwrap();
    assert!(root < dpu0 && dpu0 < dpu1, "{stdout}");

    let flat = run(&[path.to_str().expect("path"), "--list-domains"]);
    assert!(
        !String::from_utf8_lossy(&flat.stdout).contains("├── "),
        "flat list must not draw connectors"
    );

    let invalid = run(&[path.to_str().expect("path"), "--tree"]);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("--tree requires --list-domains"),
        "{}",
        String::from_utf8_lossy(&invalid.stderr)
    );
}

#[test]
fn list_observability_prints_partial_declarations() {
    let output = run(&["--list-observability"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for needle in ["PMU", "RAS", "error_injection", "◐", "test double"] {
        assert!(stdout.contains(needle), "missing {needle}: {stdout}");
    }
    let json = run(&["--list-observability", "--json"]);
    assert!(json.status.success());
    let declarations: serde_json::Value =
        serde_json::from_slice(&json.stdout).expect("parse observability JSON");
    let entries = declarations.as_array().expect("declaration array");
    assert_eq!(entries.len(), 3);
    for entry in entries {
        assert_eq!(entry["support"], "partial");
        assert_eq!(entry["marker"], "◐");
        assert!(entry["note"].as_str().unwrap().contains("test double"));
    }
}

#[test]
fn list_domains_reports_dc1_host_and_device() {
    let path = fixture("dc1", DC1_TOPOLOGY);
    let output = run(&[path.to_str().expect("path"), "--list-domains"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("Domains (2) for 'dc1'"), "{stdout}");
    assert!(stdout.contains("root  parent=-"), "{stdout}");
    assert!(stdout.contains("execution=local(host_driven)"), "{stdout}");
    assert!(
        stdout.contains("dpu  parent=root  execution=local(free_running)"),
        "{stdout}"
    );
}

#[test]
fn list_boundaries_reports_pcie_function() {
    let path = fixture("dc1", DC1_TOPOLOGY);
    let output = run(&[path.to_str().expect("path"), "--list-boundaries"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("dpu.pf  kind=pcie_function  owner=composite"),
        "{stdout}"
    );
    assert!(stdout.contains("side a  domain=root  view=dpu"), "{stdout}");
    assert!(stdout.contains("side b  domain=dpu  view=soc0"), "{stdout}");
}

#[test]
fn list_domains_expands_author_machine() {
    let machine = repo_root().join("platforms/cpu/embedded/riscv-virt/machine.toml");
    let output = run(&[machine.to_str().expect("machine"), "--list-domains"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("Domains (1) for 'riscv-virt'"), "{stdout}");
    assert!(stdout.contains("root  parent=-"), "{stdout}");
    assert!(stdout.contains("boot=root"), "{stdout}");
}

#[test]
fn print_expanded_canonicalizes_v2_order() {
    let path = fixture("unordered", UNORDERED);
    let output = run(&[path.to_str().expect("path"), "--print-expanded"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let root = stdout.find("id = \"root\"").expect("root domain");
    let child = stdout.find("id = \"dpu0\"").expect("child domain");
    assert!(root < child, "root must print before child:\n{stdout}");
}

#[test]
fn flatten_rejects_multi_domain_v2() {
    let path = fixture("two-domains", TWO_DOMAINS);
    let output = run(&[path.to_str().expect("path"), "--flatten"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("single-domain"), "{stderr}");
}

#[test]
fn flatten_single_domain_v2() {
    let path = fixture("single-root", SINGLE_ROOT);
    let output = run(&[path.to_str().expect("path"), "--flatten"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("name = \"single-root\""), "{stdout}");
    assert!(!stdout.contains("[[domains]]"), "{stdout}");
}

#[test]
fn list_domains_rejects_conflicting_output_flags() {
    let path = fixture("two-domains", TWO_DOMAINS);
    let output = run(&[
        path.to_str().expect("path"),
        "--list-domains",
        "--print-expanded",
    ]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn list_domains_prints_scope_binding() {
    let path = fixture("two-domains", TWO_DOMAINS);
    let output = run(&[path.to_str().expect("path"), "--list-domains"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("scope=0 deterministic"), "{stdout}");
    assert!(stdout.contains("scope=1 host_driven"), "{stdout}");
    assert!(stdout.contains("scope=-"), "{stdout}");
}

#[test]
fn list_scopes_prints_domain_scopes() {
    let path = fixture("two-domains", TWO_DOMAINS);
    let output = run(&[path.to_str().expect("path"), "--list-scopes"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("Execution scopes (2) for 'two-domains'"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "[0] mode=deterministic origin=domain:root state=created domains=root units=1 buses=0"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "[1] mode=host_driven origin=domain:dpu0 state=created domains=dpu0 units=0 buses=0"
        ),
        "{stdout}"
    );
}

#[test]
fn list_scopes_prints_component_scope() {
    let path = fixture("component-scope", COMPONENT_SCOPE);
    let output = run(&[path.to_str().expect("path"), "--list-scopes"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("Execution scopes (2) for 'component-scope'"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "[1] mode=deterministic origin=component:cpu0 state=created domains=- units=1 buses=0"
        ),
        "{stdout}"
    );
}

#[test]
fn list_scopes_rejects_conflicting_flags() {
    let path = fixture("two-domains", TWO_DOMAINS);
    let output = run(&[
        path.to_str().expect("path"),
        "--list-scopes",
        "--list-domains",
    ]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn list_boundaries_prints_declared_boundary() {
    let path = fixture("boundary-domains", BOUNDARY_DOMAINS);
    let output = run(&[path.to_str().expect("path"), "--list-boundaries"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("Boundaries (1) for 'boundary-domains'"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "mbox0  kind=channel  owner=platform  sync=synchronous  state=declared  caps=address_window,irq_route,shared_state,sync,power_control"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "side a  domain=root  view=mbox0  bus=sys-bus  window=0x10000000+0x1000  irq=1->plic0"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "side b  domain=dpu0  view=mbox0  bus=dpu-bus  window=0x0+0x1000  irq=2->plic1"
        ),
        "{stdout}"
    );
}

#[test]
fn print_expanded_includes_boundaries() {
    let path = fixture("boundary-domains", BOUNDARY_DOMAINS);
    let output = run(&[path.to_str().expect("path"), "--print-expanded"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("[[boundaries]]"), "{stdout}");
    assert!(stdout.contains("kind = \"channel\""), "{stdout}");
    assert!(stdout.contains("[[boundaries.sides]]"), "{stdout}");
    assert!(stdout.contains("irq_sink = \"plic0\""), "{stdout}");
}

#[test]
fn list_boundaries_rejects_conflicting_flags() {
    let path = fixture("boundary-domains", BOUNDARY_DOMAINS);
    let output = run(&[
        path.to_str().expect("path"),
        "--list-boundaries",
        "--list-scopes",
    ]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn list_power_prints_domains_and_grants() {
    let path = fixture("power-domains", POWER_DOMAINS);
    let output = run(&[path.to_str().expect("path"), "--list-power"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("Power domains (2) for 'power-domains'"),
        "{stdout}"
    );
    assert!(
        stdout.contains("root  always_on=false  scope=0  initial=on"),
        "{stdout}"
    );
    assert!(
        stdout.contains("dpu0  always_on=true  scope=1  initial=on"),
        "{stdout}"
    );
    assert!(stdout.contains("Power grants (1):"), "{stdout}");
    assert!(
        stdout.contains("mbox0 side a -> dpu0  actions=on,reset"),
        "{stdout}"
    );
}

#[test]
fn print_expanded_includes_power_grants() {
    let path = fixture("power-domains", POWER_DOMAINS);
    let output = run(&[path.to_str().expect("path"), "--print-expanded"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("always_on = true"), "{stdout}");
    assert!(stdout.contains("[[power_grants]]"), "{stdout}");
    assert!(stdout.contains("side = \"a\""), "{stdout}");
    assert!(stdout.contains("actions = [\"on\", \"reset\"]"), "{stdout}");
}

#[test]
fn list_power_rejects_conflicting_flags() {
    let path = fixture("power-domains", POWER_DOMAINS);
    let output = run(&[
        path.to_str().expect("path"),
        "--list-power",
        "--list-scopes",
    ]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn print_expanded_expands_composites() {
    let path = fixture("composite-npu", COMPOSITE_NPU);
    let output = run(&[path.to_str().expect("path"), "--print-expanded"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("id = \"accel0\""), "{stdout}");
    assert!(stdout.contains("parent = \"root\""), "{stdout}");
    assert!(
        stdout.contains("kind = \"rhetsim-npu-selfdef\""),
        "{stdout}"
    );
    assert!(stdout.contains("kind = \"rhetsim-mem-sram\""), "{stdout}");
    assert!(stdout.contains("accel0.pf"), "{stdout}");
    assert!(stdout.contains("accel0.mbox"), "{stdout}");
}

#[test]
fn list_domains_prints_shared_devices_and_per_domain_clock() {
    let manifest = r#"
schema_version = 2
name = "shared"

[[domains]]
id = "root"

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[domains.buses]]
kind = "mem"
id = "sys-bus"
initiators = ["cpu0"]
targets = [{ unit = "uart0", base = 0x1000 }]

[[domains]]
id = "little"
parent = "root"
execution = { local = "deterministic" }
shared_devices = { domain = "root" }
clock = { ratio_num = 1, ratio_den = 2, frequency_hz = 100000000 }

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
"#;
    let path = fixture("shared-clock", manifest);
    let output = run(&[path.to_str().expect("path"), "--list-domains"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(
            "little  parent=root  execution=local(deterministic)  units=1  buses=0  boot=active  scope=1 deterministic  shared=root  clock=1/2@100000000Hz"
        ),
        "{stdout}"
    );
}
