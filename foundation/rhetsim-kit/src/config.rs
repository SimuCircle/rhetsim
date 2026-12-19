//! Component configuration: typed Serde decoding plus optional validation.

use serde::de::DeserializeOwned;

/// A component's typed configuration.
///
/// Configuration is decoded from the manifest's `config` object. Components
/// should derive `serde::Deserialize` with `deny_unknown_fields` so typos are
/// rejected instead of silently ignored. `#[derive(ComponentConfig)]` adds
/// the optional validation hook and a draft-07 JSON schema.
pub trait ComponentConfig: DeserializeOwned + Send + Sync + 'static {
    /// Validate semantic constraints after deserialization.
    fn validate(&self) -> Result<(), String> {
        Ok(())
    }

    /// JSON schema for tooling and the descriptor façade, when available.
    fn schema_json() -> Option<String> {
        None
    }
}

/// Decode and validate a component config value for `C`.
pub fn validate_config_impl<C: ComponentConfig>(value: &serde_json::Value) -> Result<(), String> {
    let empty = serde_json::Value::Object(serde_json::Map::new());
    let value = if value.is_null() { &empty } else { value };
    let config: C = serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
    config.validate()
}
