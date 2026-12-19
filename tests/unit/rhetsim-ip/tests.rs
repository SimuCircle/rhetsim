use rhetsim_ip::*;

fn manifest() -> IpManifest {
    IpManifest {
        schema_version: 1,
        name: "demo-ip".to_string(),
        version: "1.2.3".to_string(),
        abi: "1.0".to_string(),
        license: "MIT".to_string(),
        source: None,
        description: None,
        classes: vec![IpClassSpec {
            kind: "demo-ip".to_string(),
            config: Some("conformance/default.json".to_string()),
        }],
        libraries: vec![IpLibrarySpec {
            platform: host_platform(),
            path: "lib/libdemo.so".to_string(),
        }],
    }
}

#[test]
fn parses_specs_and_manifest_versions() {
    assert_eq!(
        parse_spec("demo-ip").unwrap(),
        ("demo-ip".to_string(), None)
    );
    assert_eq!(
        parse_spec("demo-ip@1.2.3").unwrap(),
        ("demo-ip".to_string(), Some("1.2.3".to_string()))
    );
    assert!(parse_spec("").is_err());
    assert!(parse_spec("@1.0").is_err());
    assert!(parse_spec("demo@1@2").is_err());
    let manifest = manifest();
    validate_manifest(&manifest).unwrap();
    assert_eq!(manifest.abi_version().unwrap(), (1, 0));
    assert_eq!(manifest.source_label(), "local");
    assert_eq!(manifest.host_library().unwrap().path, "lib/libdemo.so");
}

#[test]
fn rejects_invalid_manifest_fields_and_paths() {
    let mut bad = manifest();
    bad.schema_version = 2;
    assert!(validate_manifest(&bad).is_err());

    let mut bad = manifest();
    bad.classes.push(bad.classes[0].clone());
    assert!(validate_manifest(&bad).is_err());

    let mut bad = manifest();
    bad.name = "../escape".to_string();
    assert!(validate_manifest(&bad).is_err());

    let mut bad = manifest();
    bad.libraries[0].path = "lib/../escape.so".to_string();
    assert!(validate_manifest(&bad).is_err());

    let mut bad = manifest();
    bad.abi = "1".to_string();
    assert!(validate_manifest(&bad).is_err());
    assert!(validate_rel_path("lib/demo.so", "library path").is_ok());
    assert!(validate_rel_path("/abs/lib.so", "library path").is_err());
    assert!(validate_rel_path("./lib.so", "library path").is_err());
}
