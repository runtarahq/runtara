//! The tenant a request names in its path.
//!
//! A process may serve several tenants, and the frontend and MCP clients name the one
//! they act for: `/api/runtime/{tenant}/…`, `/api/onboarding/{tenant}/…`,
//! `/api/live/{tenant}/…`, and `/mcp/{tenant}`. [`strip_tenant_segment`]
//! runs before routing, removes a served tenant's segment so the routes stay
//! tenant-less, and records it as [`RequestedTenant`] for the auth middleware. A segment
//! that is not a served tenant is left alone, so `/api/runtime/workflows` routes as
//! before and an unknown tenant 404s.

use axum::http::{Request, Uri};
use axum::response::IntoResponse;

/// The served tenant a request's path named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestedTenant(pub String);

/// Strip a served tenant's segment from the request path, recording it.
pub fn strip_tenant_segment<B>(request: Request<B>) -> Request<B> {
    strip_tenant_segment_with(request, crate::config::is_served_tenant)
}

pub(crate) fn strip_tenant_segment_with<B>(
    mut request: Request<B>,
    is_served: impl Fn(&str) -> bool,
) -> Request<B> {
    // Never trust a value the caller could have planted before this layer.
    request.extensions_mut().remove::<RequestedTenant>();
    if let Some((tenant, uri)) = split_tenant(request.uri(), is_served) {
        *request.uri_mut() = uri;
        request.extensions_mut().insert(RequestedTenant(tenant));
    }
    request
}

/// Runs the rest of a request that named a served tenant in its path in that
/// tenant's scope, so row level security confines its database work to the
/// tenant's rows (M7.11). This covers what the auth middleware does not:
/// webhooks, HTTP triggers, sync and channel callbacks, OAuth callbacks
/// (`/api/oauth/{tenant}/…`, whose segment stays in the path), and an API
/// key's lookup, which then finds only the named tenant's keys. A request
/// whose path names no tenant runs as before; the auth middleware scopes it
/// to its caller's tenant.
pub async fn scope_requested_tenant(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let named = request
        .extensions()
        .get::<RequestedTenant>()
        .map(|RequestedTenant(tenant)| tenant.clone())
        .or_else(|| oauth_tenant(request.uri().path(), crate::config::is_served_tenant));
    if named.is_none() && is_an_event_of_no_tenant_among_several(request.uri().path()) {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    match named {
        Some(tenant) => {
            runtara_store_postgres::tenant_scope::scoped(tenant, next.run(request)).await
        }
        None => next.run(request).await,
    }
}

/// Whether `path`, which named no tenant, is an unauthenticated webhook event
/// route in a process that serves several. A tenant-less webhook route resolves
/// its tenant from the trigger it names, and runs unscoped meanwhile: where
/// tenants share a process, only the tenant's own form is served (M7.16), as
/// the edge always sends. Authenticated routes such as
/// `/api/runtime/events/http-sync/{workflow_id}` resolve their tenant via
/// `authenticate` instead.
pub(crate) fn is_an_event_of_no_tenant_among_several(path: &str) -> bool {
    is_an_event_of_no_tenant_among_several_when(path, crate::config::requires_explicit_tenant())
}

fn is_an_event_of_no_tenant_among_several_when(path: &str, serves_several: bool) -> bool {
    path.starts_with("/api/runtime/events/http/") && serves_several
}

/// Runs `work`, which finds whose something a request names is (a trigger,
/// a workflow), where it may look: in the tenant the request is already for;
/// else in the one tenant this process serves, since what it names can be no
/// other's; and only where several are served and the request names none,
/// across them, which is the platform's own to do and is refused a process
/// whose database role may not (`runtara_system`).
pub async fn finding_the_tenant<F: std::future::Future>(work: F) -> F::Output {
    if runtara_store_postgres::tenant_scope::current().is_some() {
        return work.await;
    }
    let served = crate::config::try_get().map(|_| crate::config::served_tenants());
    match only_tenant(served.as_deref()) {
        Some(tenant) => runtara_store_postgres::tenant_scope::scoped(tenant, work).await,
        None => runtara_store_postgres::tenant_scope::locating(work).await,
    }
}

/// The one tenant of `served`, if it is exactly one.
fn only_tenant(served: Option<&[String]>) -> Option<String> {
    match served {
        Some([only]) => Some(only.clone()),
        _ => None,
    }
}

/// The tenants this process serves, for the OAuth callback that names no
/// tenant: it learns the tenant from the flow, then runs the rest of the
/// request in that tenant's scope, as [`scope_requested_tenant`] does for a
/// tenant named in the path.
pub struct ServedTenants;

impl runtara_connections::TenantHost for ServedTenants {
    fn serves(&self, tenant: &str) -> bool {
        crate::config::is_served_tenant(tenant)
    }

    fn scoped(
        &self,
        tenant: String,
        work: runtara_connections::HostFuture,
    ) -> runtara_connections::HostFuture {
        Box::pin(runtara_store_postgres::tenant_scope::scoped(tenant, work))
    }
}

/// The served tenant an OAuth redirect's path names.
pub(crate) fn oauth_tenant(path: &str, is_served: impl Fn(&str) -> bool) -> Option<String> {
    let (segment, _) = path.strip_prefix("/api/oauth/")?.split_once('/')?;
    (!segment.is_empty() && is_served(segment)).then(|| segment.to_owned())
}

fn split_tenant(uri: &Uri, is_served: impl Fn(&str) -> bool) -> Option<(String, Uri)> {
    let path = uri.path();
    let (prefix, rest) = [
        ("/api/runtime/", "/api/runtime/"),
        ("/api/onboarding/", "/api/onboarding/"),
        ("/api/live/", "/api/live/"),
        ("/mcp/", "/mcp"),
    ]
    .into_iter()
    .find_map(|(prefix, kept)| path.strip_prefix(prefix).map(|rest| (kept, rest)))?;
    let (segment, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if segment.is_empty() || !is_served(segment) {
        return None;
    }
    let path = match (prefix, tail) {
        ("/mcp", "") => "/mcp".to_owned(),
        ("/mcp", tail) => format!("/mcp/{tail}"),
        (prefix, tail) => format!("{prefix}{tail}"),
    };
    let path_and_query = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path,
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path_and_query.parse().ok()?);
    Some((segment.to_owned(), Uri::from_parts(parts).ok()?))
}

#[cfg(test)]
mod tests {
    #[test]
    fn what_a_request_names_is_the_only_served_tenants_where_one_is_served() {
        let served = |tenants: &[&str]| -> Vec<String> {
            tenants.iter().map(|tenant| (*tenant).to_owned()).collect()
        };
        assert_eq!(
            super::only_tenant(Some(&served(&["acme"]))),
            Some("acme".to_owned())
        );
        // Several served, or none known: it is not for this to say whose.
        assert_eq!(super::only_tenant(Some(&served(&["acme", "other"]))), None);
        assert_eq!(super::only_tenant(Some(&served(&[]))), None);
        assert_eq!(super::only_tenant(None), None);
    }

    use super::*;

    fn split(uri: &str) -> Option<(String, String)> {
        split_tenant(&uri.parse().unwrap(), |t| t == "acme" || t == "beta")
            .map(|(tenant, uri)| (tenant, uri.to_string()))
    }

    #[test]
    fn an_oauth_redirect_names_a_served_tenant() {
        let served = |t: &str| t == "acme";
        assert_eq!(
            oauth_tenant("/api/oauth/acme/callback", served),
            Some("acme".into())
        );
        assert_eq!(oauth_tenant("/api/oauth/other/callback", served), None);
        assert_eq!(oauth_tenant("/api/oauth/acme", served), None);
        assert_eq!(oauth_tenant("/api/runtime/acme/x", served), None);
    }

    #[test]
    fn a_served_tenants_api_segment_is_stripped() {
        assert_eq!(
            split("/api/runtime/acme/workflows?page=2"),
            Some(("acme".into(), "/api/runtime/workflows?page=2".into()))
        );
        assert_eq!(
            split("/api/runtime/beta/me"),
            Some(("beta".into(), "/api/runtime/me".into()))
        );
    }

    #[test]
    fn a_served_tenants_mcp_segment_is_stripped() {
        assert_eq!(split("/mcp/acme"), Some(("acme".into(), "/mcp".into())));
        assert_eq!(
            split("/mcp/acme/sse"),
            Some(("acme".into(), "/mcp/sse".into()))
        );
    }

    #[test]
    fn a_served_tenants_onboarding_and_live_segments_are_stripped() {
        assert_eq!(
            split("/api/onboarding/acme/setup"),
            Some(("acme".into(), "/api/onboarding/setup".into()))
        );
        assert_eq!(
            split("/api/onboarding/beta/organisation?foo=1"),
            Some(("beta".into(), "/api/onboarding/organisation?foo=1".into()))
        );
        assert_eq!(
            split("/api/live/acme/stream?clientId=c1"),
            Some(("acme".into(), "/api/live/stream?clientId=c1".into()))
        );
        assert_eq!(
            split("/api/live/beta/clients/c1/topics"),
            Some(("beta".into(), "/api/live/clients/c1/topics".into()))
        );
    }

    #[test]
    fn other_paths_are_left_alone() {
        assert_eq!(split("/api/runtime/workflows"), None);
        assert_eq!(split("/api/runtime/other/workflows"), None);
        assert_eq!(split("/api/runtime/"), None);
        assert_eq!(split("/api/onboarding/setup"), None);
        assert_eq!(split("/api/onboarding/other/setup"), None);
        assert_eq!(split("/api/onboarding/"), None);
        assert_eq!(split("/api/live/stream"), None);
        assert_eq!(split("/api/live/other/stream"), None);
        assert_eq!(split("/api/live/"), None);
        assert_eq!(split("/mcp"), None);
        assert_eq!(split("/ui/acme/"), None);
        assert_eq!(split("/api/oauth/acme/callback"), None);
        assert_eq!(split("/health"), None);
        assert_eq!(split("/api/runtime/me/tenants"), None);
    }

    #[test]
    fn only_unauthenticated_http_webhooks_require_tenant_path_among_several() {
        assert!(is_an_event_of_no_tenant_among_several_when(
            "/api/runtime/events/http/trig-1/run",
            true
        ));
        assert!(!is_an_event_of_no_tenant_among_several_when(
            "/api/runtime/events/http/trig-1/run",
            false
        ));
        assert!(!is_an_event_of_no_tenant_among_several_when(
            "/api/runtime/events/http-sync/wf-1",
            true
        ));
    }
}
