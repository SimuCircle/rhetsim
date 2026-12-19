use rhetsim_kit::config::*;

#[derive(Debug, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[allow(dead_code)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
#[config(validate = "validate_test_config")]
struct TestConfig {
    /// Maximum queue depth.
    max_depth: u32,
    #[serde(default, rename = "burst_len")]
    burst: Option<u32>,
    flags: Vec<String>,
}

fn validate_test_config(config: &TestConfig) -> Result<(), String> {
    if config.max_depth == 0 {
        return Err("max_depth must be positive".to_string());
    }
    Ok(())
}

#[test]
fn derive_builds_a_draft07_schema() {
    let text = TestConfig::schema_json().expect("schema");
    let schema: serde_json::Value = serde_json::from_str(&text).expect("valid json");
    assert_eq!(
        schema["$schema"],
        serde_json::json!("http://json-schema.org/draft-07/schema#")
    );
    assert_eq!(schema["title"], serde_json::json!("TestConfig"));
    assert_eq!(schema["type"], serde_json::json!("object"));
    assert_eq!(schema["additionalProperties"], serde_json::json!(false));
    assert_eq!(
        schema["properties"]["maxDepth"],
        serde_json::json!({
            "type": "integer",
            "description": "Maximum queue depth."
        })
    );
    assert_eq!(
        schema["properties"]["burst_len"]["type"],
        serde_json::json!("integer")
    );
    assert_eq!(
        schema["properties"]["flags"],
        serde_json::json!({"type": "array", "items": {"type": "string"}})
    );
    let required = schema["required"].as_array().expect("required");
    assert!(required.contains(&serde_json::json!("maxDepth")));
    assert!(required.contains(&serde_json::json!("flags")));
    assert!(!required.contains(&serde_json::json!("burst_len")));
}

#[test]
fn derive_calls_the_configured_validator() {
    let error = validate_config_impl::<TestConfig>(&serde_json::json!({
        "maxDepth": 0,
        "flags": []
    }))
    .expect_err("zero depth");
    assert!(error.contains("max_depth must be positive"), "{error}");
    validate_config_impl::<TestConfig>(&serde_json::json!({
        "maxDepth": 8,
        "flags": ["a"]
    }))
    .expect("valid config");
}
