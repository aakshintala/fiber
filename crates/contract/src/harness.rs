//! The harness contract exposed from extensions to delegate consumers.

use crate::provider::Cost;
use crate::shapes::Failure;

/// One model a harness can run.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct HarnessModel {
    /// The harness-specific model reference.
    pub reference: String,
    /// Whether the harness declares this model safe for automatic use.
    pub auto: bool,
    /// The model's optional provider-shaped price.
    #[serde(default)]
    pub price: Option<Cost>,
}

/// A registered external-program harness.
pub trait Harness: Send + Sync {
    /// The executable used by this harness.
    fn program(&self) -> &str;

    /// Flags that enable the harness's automatic mode.
    fn auto_flags(&self) -> &[String];

    /// Whether the process accepts messages while it runs.
    fn takes_messages(&self) -> bool;

    /// Whether SIGTERM stops the process cleanly.
    fn sigterm(&self) -> bool;

    /// Models this harness offers.
    fn models(&self) -> Result<Vec<HarnessModel>, Failure>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture;

    impl Harness for Fixture {
        fn program(&self) -> &str {
            "claude"
        }
        fn auto_flags(&self) -> &[String] {
            &[]
        }
        fn takes_messages(&self) -> bool {
            true
        }
        fn sigterm(&self) -> bool {
            true
        }
        fn models(&self) -> Result<Vec<HarnessModel>, Failure> {
            Ok(vec![HarnessModel {
                reference: "sonnet:high".into(),
                auto: true,
                price: None,
            }])
        }
    }

    #[test]
    fn harness_contract_exposes_declared_model_and_process_properties() {
        let harness: &dyn Harness = &Fixture;
        assert_eq!(harness.program(), "claude");
        assert!(harness.takes_messages());
        assert!(harness.sigterm());
        let model = &harness.models().unwrap()[0];
        assert_eq!(model.reference, "sonnet:high");
        assert!(model.auto);
        assert!(model.price.is_none());
    }
}
