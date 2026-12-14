//! Host-side presigned URL generation via seal for sealed storage connections.

use async_trait::async_trait;
use runtara_component_host::{PresignError, PresignHost};
use runtara_connections::ConnectionsFacade;
use runtara_workflow_api::{PresignRequest, PresignResponse};
use std::collections::HashMap;
use std::sync::Arc;

/// The longest a presigned URL lasts (7 days, matching S3 SigV4 / seal policy).
const MAX_PRESIGN_SECONDS: u64 = 604_800;

/// Host implementation of [`PresignHost`] backed by [`ConnectionsFacade`] and seal.
pub struct PresignService(pub Arc<ConnectionsFacade>);

/// Pin `path` to the configured endpoint `base` and base path before signing.
pub fn object_url(base: &str, path: &str) -> Result<url::Url, String> {
    let invalid = || "Object path must stay within the connection endpoint".to_string();
    if !path.starts_with('/') || path.starts_with("//") || path.contains('?') || path.contains('#')
    {
        return Err(invalid());
    }
    let base = url::Url::parse(base).map_err(|_| invalid())?;
    let absolute = url::Url::parse(&format!("{}{path}", base.as_str().trim_end_matches('/')))
        .map_err(|_| invalid())?;
    if !matches!(base.scheme(), "http" | "https")
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(invalid());
    }
    fn normalized(path: &str) -> String {
        let decoded = urlencoding::decode(path).unwrap_or_else(|_| path.into());
        let mut segments = Vec::new();
        for segment in decoded.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    segments.pop();
                }
                value => segments.push(value),
            }
        }
        format!("/{}", segments.join("/"))
    }
    let base_path = normalized(base.path());
    let final_path = normalized(absolute.path());
    let prefix = base_path.trim_end_matches('/');
    if absolute.origin() != base.origin()
        || !(final_path == prefix || final_path.starts_with(&format!("{prefix}/")))
    {
        return Err(invalid());
    }
    Ok(absolute)
}

#[async_trait]
impl PresignHost for PresignService {
    async fn presign(
        &self,
        tenant_id: &str,
        connection_id: &str,
        request: PresignRequest,
    ) -> Result<PresignResponse, PresignError> {
        let conn = self
            .0
            .get_with_parameters(connection_id, tenant_id)
            .await
            .map_err(|_| PresignError::unavailable("Cannot resolve connection"))?
            .ok_or_else(|| PresignError::denied("Connection is unavailable or incompatible"))?;
        let integration = conn.integration_id.as_deref().unwrap_or_default();
        let params = conn
            .connection_parameters
            .as_ref()
            .ok_or_else(|| PresignError::unavailable("Missing connection parameters"))?;
        // Only a connection whose sealed key may presign: what its policy
        // says, which seal holds it to as well.
        let presigning = runtara_connections::sealed::policy::presigning(integration, params)
            .ok_or_else(|| PresignError::denied("Connection is unavailable or incompatible"))?;
        if !conn.sealed
            || runtara_connections::sealed::request_fields(integration, params).is_empty()
        {
            return Err(PresignError::unavailable(
                "Connection credentials are not sealed for presigning",
            ));
        }

        let method = match request.method.to_ascii_uppercase().as_str() {
            "GET" => "GET",
            "PUT" => "PUT",
            "DELETE" => "DELETE",
            other => {
                return Err(PresignError::invalid(format!(
                    "Unsupported presign method `{other}` (expected GET, PUT, or DELETE)"
                )));
            }
        };

        let mut headers = HashMap::new();
        let base = self
            .0
            .resolve_connection_auth(connection_id, tenant_id, integration, params, &mut headers)
            .await
            .ok()
            .and_then(|resolved| resolved.base_url)
            .ok_or_else(|| PresignError::unavailable("Missing connection endpoint"))?;
        let mut url = object_url(&base, &request.path).map_err(PresignError::invalid)?;

        let expires = request.expires_in_seconds.clamp(1, MAX_PRESIGN_SECONDS);
        // A shared access signature can specify the response content type,
        // which is included in the signed query string.
        if presigning == runtara_connections::sealed::policy::Presigning::AzureSharedKey
            && let Some(content_type) = request
                .content_type
                .as_deref()
                .filter(|value| !value.is_empty())
        {
            url.query_pairs_mut().append_pair("rsct", content_type);
        }

        let presigned = self
            .0
            .sealed()
            .presign(
                tenant_id,
                connection_id,
                integration,
                params,
                method,
                url.as_str(),
                expires as u32,
            )
            .await
            .map_err(|refusal| {
                // seal's detail has identifiers and static text only.
                PresignError::unavailable(format!(
                    "The URL was not presigned: {}: {}",
                    refusal.code.as_str(),
                    refusal.detail
                ))
            })?;

        Ok(PresignResponse {
            url: presigned.as_str().to_owned(),
            expires_in_seconds: expires,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_paths_remain_under_authorized_endpoint() {
        let base = "https://storage.example.test/tenant";
        for path in [
            "/../other/key",
            "/%2e%2e%2fother/key",
            "/%2e%2e/other/key",
            "//evil.test/key",
            "https://evil.test/key",
            "/key?override=1",
            "/key#fragment",
        ] {
            assert!(object_url(base, path).is_err(), "{path}");
        }
        assert_eq!(
            object_url(base, "/bucket/key").unwrap().as_str(),
            "https://storage.example.test/tenant/bucket/key"
        );
        assert!(object_url("https://user:password@storage.example.test", "/key").is_err());
    }
}
