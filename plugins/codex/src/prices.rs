//! What Codex (OpenAI) charges per model, for the app to price turns that report no
//! cost (`ProviderInfo::prices`).
//! Only rates checked against the vendor's price list: a model not here is
//! priced from models.dev (`ProviderInfo::models_dev`), or shows no cost.

use hal_sdk::{agent::ModelPrice, usage::ModelRate};

/// Codex's prices, retired models included so old turns keep theirs.
pub fn all() -> Vec<ModelPrice> {
    vec![
        ModelPrice::new(
            "gpt-5.3-codex",
            &[],
            ModelRate::new(1.75, 14.0, Some(0.175), Some(1.75), None),
        ),
        ModelPrice::new(
            "gpt-5.2-codex",
            &[],
            ModelRate::new(1.75, 14.0, Some(0.175), Some(1.75), None),
        ),
        ModelPrice::new("gpt-5.2", &[], ModelRate::new(1.75, 14.0, Some(0.175), Some(1.75), None)),
        ModelPrice::new(
            "gpt-5.1-codex",
            &["gpt-5.1"],
            ModelRate::new(1.25, 10.0, Some(0.125), Some(1.25), None),
        ),
        ModelPrice::new(
            "gpt-5-codex",
            &["gpt-5"],
            ModelRate::new(1.25, 10.0, Some(0.125), Some(1.25), None),
        ),
        ModelPrice::new(
            "gpt-5-mini",
            &[],
            ModelRate::new(0.25, 2.0, Some(0.025), Some(0.25), None),
        ),
        ModelPrice::new("gpt-4.1", &[], ModelRate::new(2.0, 8.0, Some(0.5), Some(2.0), None)),
        ModelPrice::new("gpt-4.1-mini", &[], ModelRate::new(0.4, 1.6, Some(0.1), Some(0.4), None)),
        ModelPrice::new("o3", &[], ModelRate::new(2.0, 8.0, Some(0.5), Some(2.0), None)),
        ModelPrice::new("o4-mini", &[], ModelRate::new(1.1, 4.4, Some(0.275), Some(1.1), None)),
    ]
}
