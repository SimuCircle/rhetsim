use rhetsim_control::scenario::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-scenario-{label}-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn scenario_text(extra: &str) -> String {
    format!(
        r#"name = "scenario-test"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

{extra}
"#
    )
}

#[test]
fn parses_metadata_and_defaults() {
    let meta = ScenarioProvider::parse_meta(&scenario_text(
        r#"[scenario]
schema_version = 1
description = "demo scenario"
markers = ["RHETSIM_INIT_OK", "DEMO_DONE"]
ips = ["acme-timer@1.2.0", "acme-uart@2.0.1"]

[scenario.run]
run_time_ns = 123456
quantum_ns = 1000
max_reboots = 2
"#,
    ))
    .unwrap();
    assert_eq!(meta.schema_version, SCENARIO_SCHEMA_VERSION);
    assert_eq!(meta.description.as_deref(), Some("demo scenario"));
    assert_eq!(meta.markers, vec!["RHETSIM_INIT_OK", "DEMO_DONE"]);
    assert_eq!(meta.ips, vec!["acme-timer@1.2.0", "acme-uart@2.0.1"]);
    assert_eq!(meta.run.run_time_ns, Some(123456));
    assert_eq!(meta.run.quantum_ns, Some(1000));
    assert_eq!(meta.run.max_reboots, Some(2));

    let default = ScenarioProvider::parse_meta(&scenario_text("")).unwrap();
    assert_eq!(default, ScenarioMeta::default());
    assert_eq!(default.schema_version, 1);
    assert!(default.run.run_time_ns.is_none());
}

#[test]
fn rejects_unknown_metadata_and_schema_versions() {
    let unknown = ScenarioProvider::parse_meta(&scenario_text(
        r#"[scenario]
description = "demo"
unexpected = true
"#,
    ))
    .expect_err("unknown field");
    assert!(unknown.to_string().contains("unexpected"), "{unknown}");

    let version = ScenarioProvider::parse_meta(&scenario_text("[scenario]\nschema_version = 2\n"))
        .expect_err("schema version");
    assert!(version.to_string().contains("schema_version"), "{version}");

    for (extra, expected) in [
        ("[scenario]\nmarkers = [\"\"]\n", "marker must not be empty"),
        (
            "[scenario]\nmarkers = [\"A\", \"A\"]\n",
            "declared more than once",
        ),
        (
            "[scenario]\nmarkers = [\"A\\nB\"]\n",
            "must be a single line",
        ),
        (
            "[scenario]\nips = [\"acme-timer\"]\n",
            "must have the form name@version",
        ),
        (
            "[scenario]\nips = [\"acme-timer@\"]\n",
            "must have the form name@version",
        ),
        (
            "[scenario]\nips = [\"acme-timer@1.0@2\"]\n",
            "must have the form name@version",
        ),
        (
            "[scenario]\nips = [\"acme-timer@1.0\", \"acme-timer@1.0\"]\n",
            "declared more than once",
        ),
        (
            "[scenario.run]\nquantum_ns = 0\n",
            "quantum_ns must be greater than 0",
        ),
    ] {
        let error = ScenarioProvider::parse_meta(&scenario_text(extra))
            .expect_err("invalid scenario metadata");
        assert!(error.to_string().contains(expected), "{extra:?}: {error}");
    }
}

#[test]
fn loads_manifest_with_scenario_metadata_and_asset_dir() {
    let dir = temp_dir("load");
    let path = dir.join("demo.toml");
    std::fs::write(&path, scenario_text("[scenario]\ndescription = \"demo\"\n")).unwrap();
    let resolved = ScenarioProvider::load(&path).unwrap();
    assert_eq!(resolved.document.name(), "scenario-test");
    assert_eq!(resolved.manifest_dir, dir);
    let meta = resolved.scenario.expect("scenario metadata");
    assert_eq!(meta.description.as_deref(), Some("demo"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn loads_layered_and_expanded_documents_with_metadata() {
    let dir = temp_dir("layered");
    std::fs::write(
        dir.join("machine.toml"),
        "name = \"layered-demo\"\nboard = \"board.toml\"\n[scenario]\ndescription = \"layered\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("board.toml"),
        "name = \"board\"\nsoc = \"soc.toml\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("soc.toml"),
        "name = \"soc\"\n[[units]]\nid = \"dram0\"\nkind = \"rhetsim-mem-dram\"\n[units.config]\nbase = 2147483648\nsize = 1048576\n",
    )
    .unwrap();
    let layered = ScenarioProvider::load(&dir.join("machine.toml")).unwrap();
    assert_eq!(layered.document.name(), "layered-demo");
    assert_eq!(
        layered.scenario.unwrap().description.as_deref(),
        Some("layered")
    );

    let expanded_path = dir.join("expanded.toml");
    std::fs::write(
        &expanded_path,
        "schema_version = 2\nname = \"expanded-demo\"\n[[domains]]\nid = \"root\"\n[scenario]\ndescription = \"expanded\"\n",
    )
    .unwrap();
    let expanded = ScenarioProvider::load(&expanded_path).unwrap();
    assert_eq!(expanded.document.name(), "expanded-demo");
    assert_eq!(
        expanded.scenario.unwrap().description.as_deref(),
        Some("expanded")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn resolves_explicit_paths_and_bare_names() {
    let dir = temp_dir("resolve");
    let scenario_dir = dir.join("scenarios");
    std::fs::create_dir_all(&scenario_dir).unwrap();
    let path = scenario_dir.join("demo.toml");
    std::fs::write(&path, scenario_text("")).unwrap();

    assert_eq!(
        ScenarioProvider::resolve_path(path.to_str().unwrap()).unwrap(),
        path
    );
    let missing = ScenarioProvider::resolve_path("missing-scenario").expect_err("missing");
    assert!(missing.contains("missing-scenario"), "{missing}");
    let missing_path =
        ScenarioProvider::resolve_path("missing/file.toml").expect_err("missing path");
    assert!(missing_path.contains("not found"), "{missing_path}");
    let _ = std::fs::remove_dir_all(dir);
}
