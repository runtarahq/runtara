// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the surface tree and the effect declarations share: a canvas position, and how a
//! namespace's name is normalised.

use serde::{Deserialize, Serialize};

/// Position coordinates for UI elements.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

/// The canonical form of an agent id: lower case, with `-` for `_`. An id
/// written either way names the same agent.
pub fn canonical_agent_id(id: &str) -> String {
    id.to_ascii_lowercase().replace('_', "-")
}
