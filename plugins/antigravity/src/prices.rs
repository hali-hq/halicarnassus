//! What Antigravity charges per model, for the app to price turns that report no
//! cost (`ProviderInfo::prices`).
//! It runs Gemini and Claude models.
//! Only rates checked against the vendor's price list: a model not here is
//! priced from models.dev (`ProviderInfo::models_dev`), or shows no cost.

use hal_sdk::{agent::ModelPrice, usage::ModelRate};

/// Antigravity's prices, retired models included so old turns keep theirs.
pub fn all() -> Vec<ModelPrice> {
    vec![
        ModelPrice::new(
            "gemini-2.5-pro",
            &[],
            ModelRate::new(1.25, 10.0, Some(0.125), Some(1.25), None),
        ),
        ModelPrice::new(
            "gemini-2.5-flash",
            &[],
            ModelRate::new(0.3, 2.5, Some(0.03), Some(0.3), None),
        ),
        ModelPrice::new(
            "claude-opus-4-6",
            &[],
            ModelRate::new(5.0, 25.0, Some(0.5), Some(6.25), Some(10.0)),
        ),
        ModelPrice::new(
            "claude-sonnet-4-6",
            &[],
            ModelRate::new(3.0, 15.0, Some(0.3), Some(3.75), Some(6.0)),
        ),
        ModelPrice::new(
            "claude-opus-4-5",
            &[],
            ModelRate::new(5.0, 25.0, Some(0.5), Some(6.25), Some(10.0)),
        ),
        ModelPrice::new(
            "claude-sonnet-4-5",
            &[],
            ModelRate::new(3.0, 15.0, Some(0.3), Some(3.75), Some(6.0)),
        ),
        ModelPrice::new(
            "claude-haiku-4-5",
            &[],
            ModelRate::new(1.0, 5.0, Some(0.1), Some(1.25), Some(2.0)),
        ),
    ]
}
