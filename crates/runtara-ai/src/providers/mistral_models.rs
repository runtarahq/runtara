// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mistral model metadata for AI Agent configuration: the models the server
//! offers model pickers, and the catalog the default model in
//! [`crate::defaults`] is held to.
//!
//! The JSON is generated from Mistral's own model list, each model asked a
//! chat call as runtara makes it (`scripts/update-ai-model-catalogs.py`): do
//! not edit it by hand. Builds and runs need no Mistral credentials.

use serde_json::Value;

pub const MISTRAL_MODELS_JSON: &str = include_str!("mistral_models.generated.json");

pub fn catalog_json() -> Value {
    serde_json::from_str(MISTRAL_MODELS_JSON).unwrap_or_else(|_| {
        serde_json::json!({
            "generatedAt": null,
            "source": "invalid embedded Mistral model registry",
            "models": []
        })
    })
}
