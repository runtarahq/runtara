// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::path::PathBuf;

/// Get the base data directory path from environment variable or default.
///
/// The data directory can be configured via the `DATA_DIR` environment variable.
/// If not set, defaults to `./.data` for local development.
pub fn get_data_dir() -> PathBuf {
    std::env::var("DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(".data"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_data_dir_default() {
        let data_dir = get_data_dir();
        assert!(
            data_dir == std::path::Path::new(".data") || data_dir.is_absolute(),
            "Data dir should be either .data or an absolute path, got: {:?}",
            data_dir
        );
    }
}
