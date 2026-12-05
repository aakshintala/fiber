//! Shared models.dev catalog fixtures for tests.

use serde_json::{Value, json};

/// The checked-in catalog copy used by `cargo xtask models-dev` tests.
const SNAPSHOT: &str = include_str!("../../../xtask/tests/models-dev.json");

/// Build the nested catalog shape read by runtime projection and xtask.
pub fn nested(source: &str, models: Value) -> Vec<u8> {
    json!({source: {"models": models}}).to_string().into_bytes()
}

/// Read one source's model rows from the checked-in catalog copy.
#[allow(
    clippy::expect_used,
    clippy::panic,
    reason = "invalid checked-in fixture data or a missing source makes this test helper unusable"
)]
pub fn snapshot_models(source: &str) -> Value {
    let snapshot: Value =
        serde_json::from_str(SNAPSHOT).expect("the checked-in models.dev snapshot is valid JSON");
    snapshot
        .get(source)
        .and_then(|provider| provider.get("models"))
        .cloned()
        .unwrap_or_else(|| panic!("models.dev snapshot has no `{source}` source models"))
}

/// Build the flat catalog shape rejected by the runtime projection.
pub fn flat(source: &str, models: Value) -> Vec<u8> {
    json!({source: models}).to_string().into_bytes()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{SNAPSHOT, flat, nested, snapshot_models};

    #[test]
    fn models_dev_catalog_snapshot_is_nested_and_snapshot_models_reads_it() {
        let snapshot: Value = serde_json::from_str(SNAPSHOT).expect("snapshot is valid JSON");
        let sources = snapshot.as_object().expect("snapshot has source objects");
        for (source, provider) in sources {
            assert!(provider.is_object(), "{source} is a provider object");
            assert!(
                provider.get("models").and_then(Value::as_object).is_some(),
                "{source} has an object under `models`"
            );
            assert_eq!(snapshot_models(source), provider["models"], "{source}");
        }
    }

    #[test]
    fn models_dev_catalog_nested_emits_the_nested_shape() {
        let bytes = nested("acme", json!({"m": {"limit": {"context": 200}}}));
        assert_eq!(
            bytes,
            br#"{"acme":{"models":{"m":{"limit":{"context":200}}}}}"#
        );
        let parsed: Value = serde_json::from_slice(&bytes).expect("nested fixture is JSON");
        assert_eq!(parsed["acme"]["models"]["m"]["limit"]["context"], 200);
    }

    #[test]
    fn models_dev_catalog_flat_emits_the_flat_shape() {
        let rows = json!({"m": {"limit": {"context": 200}}});
        let bytes = flat("acme", rows.clone());
        let parsed: Value = serde_json::from_slice(&bytes).expect("flat fixture is JSON");
        assert_eq!(parsed["acme"], rows);
        assert!(parsed["acme"].get("models").is_none());
    }
}
