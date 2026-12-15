// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native SFTP service behind `POST /v1/connections/{connection_id}/sftp`.

use std::sync::Arc;

use runtara_sftp_contract::{SftpError, SftpRequest, SftpResponse};

#[async_trait::async_trait]
pub trait SftpHost: Send + Sync {
    async fn call(
        &self,
        tenant: &str,
        connection_id: &str,
        request: SftpRequest,
    ) -> Result<SftpResponse, SftpError>;
}

/// One run's SFTP access: the host backend and the run's authoritative tenant.
pub struct RunSftp {
    backend: Arc<dyn SftpHost>,
    tenant: String,
}

/// SFTP access for a run of `tenant`, both host-supplied.
pub fn sftp_for_run(
    backend: Option<&Arc<dyn SftpHost>>,
    tenant: Option<&str>,
) -> Result<Arc<RunSftp>, String> {
    Ok(Arc::new(RunSftp {
        backend: Arc::clone(backend.ok_or("native SFTP service is not configured")?),
        tenant: tenant
            .filter(|t| !t.trim().is_empty())
            .ok_or("authoritative tenant is not configured")?
            .to_owned(),
    }))
}

fn error_wire(error: SftpError) -> String {
    serde_json::to_string(&error).expect("SftpError contains only serializable fields")
}

impl RunSftp {
    /// Execute a pre-decoded `SftpRequest` on `connection`, returning the JSON
    /// `SftpResponse` bytes or the serialized `SftpError`.
    pub async fn call(&self, connection: &str, request: SftpRequest) -> Result<Vec<u8>, String> {
        if connection.trim().is_empty() {
            return Err(error_wire(SftpError::invalid("Missing connection ID")));
        }
        let response = self
            .backend
            .call(&self.tenant, connection, request)
            .await
            .map_err(error_wire)?;
        serde_json::to_vec(&response)
            .map_err(|_| error_wire(SftpError::invalid("Cannot encode SFTP response")))
    }
}
