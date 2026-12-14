//! What Claude Code charges per model, for the app to price turns that report no
//! cost (`ProviderInfo::prices`).
//! Claude Code reports each turn's cost; Usage still needs rates for what
//! the prompt cache saved.
//! Only rates checked against the vendor's price list: a model not here is
//! priced from models.dev (`ProviderInfo::models_dev`), or shows no cost.

use hal_sdk::{agent::ModelPrice, usage::ModelRate};

/// Claude's prices, retired models included so old turns keep theirs.
pub fn all() -> Vec<ModelPrice> {
    vec![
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
