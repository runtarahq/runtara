// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Static Mistral model metadata for AI Agent configuration.
//!
//! A `mistral_api_key` connection is served by the OpenAI-compatible
//! implementation; this is its model registry, and the catalog
//! [`crate::defaults::DEFAULT_MISTRAL_MODEL`] is validated against.

use serde_json::{Value, json};

pub fn catalog_json() -> Value {
    json!({
        "generatedAt": null,
        "source": "static Mistral AI Agent defaults",
        "models": [
            {"provider": "Mistral", "modelName": "Mistral Large", "modelId": "mistral-large-latest", "recommendedForAiAgent": true},
            {"provider": "Mistral", "modelName": "Mistral Medium", "modelId": "mistral-medium-latest", "recommendedForAiAgent": true},
            {"provider": "Mistral", "modelName": "Mistral Small", "modelId": "mistral-small-latest", "recommendedForAiAgent": true},
            {"provider": "Mistral", "modelName": "Pixtral Large", "modelId": "pixtral-large-latest", "recommendedForAiAgent": false}
        ]
    })
}
