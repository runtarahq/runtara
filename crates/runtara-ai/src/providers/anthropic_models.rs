// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Static Anthropic model metadata for AI Agent configuration.
//!
//! Counterpart of [`super::gemini_models`] and [`super::openai_models`]: the
//! registry the server exposes for model pickers, and the catalog the
//! per-provider defaults in [`crate::defaults`] are validated against.

use serde_json::{Value, json};

pub fn catalog_json() -> Value {
    json!({
        "generatedAt": null,
        "source": "static Anthropic AI Agent defaults",
        "models": [
            {"provider": "Anthropic", "modelName": "Claude Sonnet 4.6", "modelId": "claude-sonnet-4-6", "recommendedForAiAgent": true},
            {"provider": "Anthropic", "modelName": "Claude Haiku 4.5", "modelId": "claude-haiku-4-5", "recommendedForAiAgent": true},
            {"provider": "Anthropic", "modelName": "Claude Opus 4.6", "modelId": "claude-opus-4-6", "recommendedForAiAgent": false}
        ]
    })
}
