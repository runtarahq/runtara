// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed guest client for `POST /v1/connections/{id}/sftp` via `runtara-workflow-sdk`.

use runtara_sftp_contract::{SftpError, SftpErrorCode, SftpRequest, SftpResponse};

#[allow(async_fn_in_trait)]
pub trait SftpClient {
    async fn call(
        &self,
        connection_id: &str,
        request: SftpRequest,
    ) -> Result<SftpResponse, SftpError>;
}

pub struct HostSftpClient;

impl SftpClient for HostSftpClient {
    async fn call(
        &self,
        connection_id: &str,
        request: SftpRequest,
    ) -> Result<SftpResponse, SftpError> {
        #[cfg(target_family = "wasm")]
        {
            let body = serde_json::to_vec(&request)
                .map_err(|e| SftpError::invalid(format!("Cannot encode SFTP request: {e}")))?;
            let bytes = runtara_workflow_sdk::sftp_bytes(connection_id, body)
                .await
                .map_err(|error| match error {
                    runtara_workflow_sdk::Error::Api(api_err)
                        if api_err.code.as_str() == "sftp-error" =>
                    {
                        api_err
                            .details
                            .and_then(|details| serde_json::from_value::<SftpError>(details).ok())
                            .unwrap_or_else(|| {
                                SftpError::new(SftpErrorCode::IoError, api_err.message)
                            })
                    }
                    other => SftpError::new(
                        SftpErrorCode::IoError,
                        format!("SFTP host call failed: {other}"),
                    ),
                })?;
            serde_json::from_slice(&bytes).map_err(|e| {
                SftpError::new(
                    SftpErrorCode::IoError,
                    format!("Invalid response from native SFTP service: {e}"),
                )
            })
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let _ = (connection_id, request);
            Err(SftpError::new(
                SftpErrorCode::InvalidRequest,
                "Native SFTP requires the workflow API",
            ))
        }
    }
}
