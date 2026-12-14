//! OAuth2 Authorization Code flow service
//!
//! Handles authorization URL generation, code-to-token exchange, and
//! token storage in connection parameters.

use std::sync::Arc;

use crate::oauth_apps::{self, OAuthApps};
use crate::registry::find_connection_type;
use crate::repository::connections::ConnectionRepository;
use crate::repository::oauth::OAuthRepository;
use crate::service::oauth_flow::{self, FlowBinding, FlowRecord, FlowStore};
use crate::types::ConnectionStatus;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use runtara_dsl::agent_meta::OAuthConfig;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

/// The connection parameter naming the redirect URI a connection uses, so it
/// stays the one registered with the provider: `tenantless` for
/// `/api/oauth/callback`, anything else (or none, as on connections made
/// before the tenant-less callback) for `/api/oauth/{tenant}/callback`.
pub const OAUTH_CALLBACK_PARAM: &str = "oauth_callback";
pub const OAUTH_CALLBACK_TENANTLESS: &str = "tenantless";

#[derive(Debug)]
pub enum OAuthError {
    /// Connection not found or not owned by tenant
    ConnectionNotFound,
    /// Integration does not support OAuth
    NotOAuthIntegration(String),
    /// Missing required connection parameter
    MissingParameter(String),
    /// State token not found or expired
    InvalidState,
    /// A flow started in a browser came back without that browser's cookie.
    BrowserMismatch,
    /// The connection's platform OAuth app cannot be used.
    App(String),
    /// The connection has no authorization waiting for confirmation.
    NotPending,
    /// The authorization waited too long for confirmation, and was dropped.
    ConfirmationExpired,
    /// The authorization waiting for confirmation is not the one named: a
    /// later flow replaced it, or it was already confirmed or rejected.
    PendingChanged,
    /// Token exchange failed
    TokenExchangeFailed(String),
    /// The provider issued tokens, but which of its accounts they were
    /// authorized for could not be told (a declared type's hook refused or
    /// failed).
    AccountUnresolved(String),
    /// Internal error
    Internal(String),
}

impl std::fmt::Display for OAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OAuthError::ConnectionNotFound => write!(f, "Connection not found"),
            OAuthError::NotOAuthIntegration(id) => {
                write!(f, "Integration '{}' does not support OAuth", id)
            }
            OAuthError::MissingParameter(p) => write!(f, "Missing connection parameter: {}", p),
            OAuthError::InvalidState => write!(f, "Invalid or expired OAuth state"),
            OAuthError::BrowserMismatch => write!(
                f,
                "The authorization was not finished in the browser that started it"
            ),
            OAuthError::App(msg) => write!(f, "{msg}"),
            OAuthError::NotPending => {
                write!(
                    f,
                    "The connection has no authorization waiting for confirmation"
                )
            }
            OAuthError::PendingChanged => write!(
                f,
                "The authorization waiting for confirmation has changed; review it again"
            ),
            OAuthError::ConfirmationExpired => write!(
                f,
                "The authorization waited too long for confirmation; start it again"
            ),
            OAuthError::TokenExchangeFailed(msg) => write!(f, "Token exchange failed: {}", msg),
            OAuthError::AccountUnresolved(msg) => write!(f, "{msg}"),
            OAuthError::Internal(msg) => write!(f, "Internal error: {}", msg),
        }
    }
}

/// How a flow being started is to be bound to whoever starts it.
#[derive(Debug, Clone)]
pub enum StartBinding {
    /// In the console: a cookie the browser must bring back.
    Browser,
    /// Without a browser (an API client or an MCP tool handing someone a
    /// link): the connection waits for a member's confirmation. `started_by`
    /// is the caller, for the audit trail and the confirmation screen.
    Confirm { started_by: String },
}

/// How long a connection authorized by a flow started without a browser
/// waits for a member's confirmation, from the callback.
pub const PENDING_CONFIRMATION_SECONDS: i64 = 15 * 60;

/// The connection parameter holding what a flow started without a browser
/// obtained, until a member confirms it: the tokens (sealed with the rest of
/// the parameters, and never where a request would use them), the provider
/// account, who started the flow, and until when it may be confirmed.
pub const PENDING_OAUTH_PARAM: &str = "pending_oauth";

/// What a pending connection shows whoever is to confirm it. No secrets.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PendingConfirmation {
    /// Names this authorization: confirming or rejecting it names it, so a
    /// later flow that replaced it is never confirmed unseen.
    pub id: String,
    /// The provider account connected, when the provider says which.
    pub account: Option<Value>,
    /// Who started the flow (`channel:id`).
    pub started_by: String,
    /// When the provider sent the user back.
    pub authorized_at: Option<String>,
    /// After this, the connection can no longer be confirmed.
    pub pending_until: String,
}

/// A flow just started.
#[derive(Debug)]
pub struct StartedFlow {
    /// Where to send the user.
    pub authorization_url: String,
    /// The flow's state, as in the authorization URL.
    pub state: String,
    /// The redirect URI the provider will send the user to: runtara's
    /// callback, also when the provider takes a name for it as `redirect_uri`
    /// (see `OAuthConfig::redirect_uri_param`).
    pub redirect_uri: String,
    /// For a browser flow, the nonce its cookie must carry.
    pub browser_nonce: Option<String>,
}

/// A flow completed.
#[derive(Debug, PartialEq, Eq)]
pub struct CompletedFlow {
    pub connection_id: String,
    /// The connection waits for a member's confirmation.
    pub pending_confirmation: bool,
}

/// A redeemed flow: from Valkey, or from the `oauth_state` table for a flow
/// started before flows moved to Valkey (no binding then).
struct RedeemedFlow {
    connection_id: String,
    integration_id: String,
    redirect_uri: String,
    code_verifier: Option<String>,
    binding: Option<FlowBinding>,
}

pub struct OAuthService {
    /// Flows started before flows moved to Valkey, read once at the callback
    /// during the release that moves them.
    oauth_repo: OAuthRepository,
    connection_repo: ConnectionRepository,
    public_base_url: String,
    flows: Option<FlowStore>,
    tenantless_callback: bool,
    apps: Option<Arc<dyn OAuthApps>>,
    /// seal, if this deployment seals: the tokens a flow brings are sealed
    /// as they are stored.
    sealed: Arc<crate::sealed::SealedCredentials>,
    host_hooks: Arc<dyn crate::config::ConnectionHostHooks>,
}

impl OAuthService {
    /// A service that seals the tokens flows bring with `sealed`.
    pub fn new(
        pool: PgPool,
        public_base_url: String,
        sealed: Arc<crate::sealed::SealedCredentials>,
    ) -> Self {
        Self {
            oauth_repo: OAuthRepository::new(pool.clone()),
            connection_repo: ConnectionRepository::new(pool),
            public_base_url,
            flows: None,
            tenantless_callback: true,
            apps: None,
            sealed,
            host_hooks: Arc::new(crate::config::NoOpConnectionHostHooks),
        }
    }

    pub fn with_host_hooks(
        mut self,
        host_hooks: Arc<dyn crate::config::ConnectionHostHooks>,
    ) -> Self {
        self.host_hooks = host_hooks;
        self
    }

    /// A connection's parameters as they are stored: with its tokens sealed,
    /// if this deployment seals and the type's tokens can be. `stored` is
    /// what the connection holds now.
    async fn with_sealed_tokens(
        &self,
        tenant_id: &str,
        connection_id: &str,
        integration_id: &str,
        params: Value,
        stored: &Value,
    ) -> Result<Value, OAuthError> {
        let sealed = &self.sealed;
        // Tokens seal sealed as they came from the provider are the
        // connection's to hold, as if it held them already: they are kept if
        // their policy is the one the type calls for.
        let mut held = stored.clone();
        for token in [
            crate::sealed::policy::ACCESS_TOKEN_FIELD,
            crate::sealed::policy::REFRESH_TOKEN_FIELD,
        ] {
            if crate::sealed::is_sealed(&params[token]) {
                held[token] = params[token].clone();
            }
        }
        match sealed
            .seal_parameters(
                tenant_id,
                connection_id,
                integration_id,
                &params,
                Some(&held),
            )
            .await
        {
            Ok(Some(sealed)) => Ok(sealed),
            Ok(None) => Ok(params),
            Err(error) => Err(OAuthError::Internal(error.to_string())),
        }
    }

    /// Resolve connections' platform OAuth apps from `apps`.
    pub fn with_apps(mut self, apps: Option<Arc<dyn OAuthApps>>) -> Self {
        self.apps = apps;
        self
    }

    /// The platform app a connection's `params` name, for `tenant`.
    fn app_for(
        &self,
        tenant_id: &str,
        integration_id: &str,
        params: &Value,
    ) -> Result<Option<Arc<oauth_apps::OAuthAppCredentials>>, OAuthError> {
        oauth_apps::app_for(self.apps.as_deref(), tenant_id, integration_id, params)
            .map_err(OAuthError::App)
    }

    /// The service as a request's state configures it.
    pub fn from_state(state: &crate::config::ConnectionsState) -> Self {
        let service = Self::new(
            state.db_pool.clone(),
            state.public_base_url.clone(),
            state.sealed.clone(),
        )
        .with_tenantless_callback(state.oauth.tenantless_callback)
        .with_apps(state.oauth.apps.clone())
        .with_host_hooks(state.host_hooks.clone());
        match &state.redis_manager {
            Some(valkey) => service.with_flows(valkey.clone()),
            None => service,
        }
    }

    /// Keep flows in progress in `valkey`. Without it no flow can start.
    pub fn with_flows(mut self, valkey: redis::aio::ConnectionManager) -> Self {
        self.flows = Some(FlowStore::new(valkey));
        self
    }

    /// Whether connections marked `tenantless` get the callback that names no
    /// tenant. Off, every connection uses its tenant's callback.
    pub fn with_tenantless_callback(mut self, enabled: bool) -> Self {
        self.tenantless_callback = enabled;
        self
    }

    fn flows(&self) -> Result<&FlowStore, OAuthError> {
        self.flows.as_ref().ok_or_else(|| {
            OAuthError::Internal("OAuth flows need Valkey, and none is configured".to_string())
        })
    }

    /// Whether the public base URL is https, so cookies can be `Secure`.
    pub fn secure_cookies(&self) -> bool {
        self.public_base_url.starts_with("https://")
    }

    /// The redirect URI a connection with `params` uses in `tenant`.
    pub fn redirect_uri(&self, tenant_id: &str, params: &Value) -> String {
        let base = self.public_base_url.trim_end_matches('/');
        // A platform app is registered with the one callback every tenant shares.
        let tenantless = params[OAUTH_CALLBACK_PARAM].as_str() == Some(OAUTH_CALLBACK_TENANTLESS)
            || params.get(oauth_apps::OAUTH_APP_PARAM).is_some();
        if tenantless && self.tenantless_callback {
            format!("{base}/api/oauth/callback")
        } else {
            format!("{base}/api/oauth/{tenant_id}/callback")
        }
    }

    /// Start an authorization-code flow for a connection: the authorization
    /// URL, with the flow's record stored in Valkey.
    pub async fn start(
        &self,
        connection_id: &str,
        tenant_id: &str,
        binding: StartBinding,
    ) -> Result<StartedFlow, OAuthError> {
        let flows = self.flows()?;
        // Load the connection with parameters
        let conn = self
            .connection_repo
            .get_with_parameters(connection_id, tenant_id)
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?
            .ok_or(OAuthError::ConnectionNotFound)?;

        let integration_id = conn
            .integration_id
            .as_deref()
            .ok_or(OAuthError::NotOAuthIntegration("none".to_string()))?;
        let params = conn.connection_parameters.unwrap_or(json!({}));

        let redirect_uri = self.redirect_uri(tenant_id, &params);
        let request = authorization_request_with(integration_id, &params, &redirect_uri, || {
            let app = self.app_for(tenant_id, integration_id, &params)?;
            if app.is_some() && !self.tenantless_callback {
                return Err(OAuthError::App(
                    "platform OAuth apps need the OAuth callback that names no tenant".to_string(),
                ));
            }
            Ok(app)
        })?;

        let (binding, browser_nonce) = match binding {
            StartBinding::Browser => {
                let nonce = oauth_flow::new_nonce();
                (
                    FlowBinding::Browser {
                        nonce_hash: oauth_flow::sha256_hex(&nonce),
                    },
                    Some(nonce),
                )
            }
            StartBinding::Confirm { started_by } => (FlowBinding::Confirm { started_by }, None),
        };
        flows
            .put(
                &request.state,
                &FlowRecord {
                    tenant_id: tenant_id.to_string(),
                    connection_id: connection_id.to_string(),
                    integration_id: integration_id.to_string(),
                    // The code exchange sends what the authorize URL sent.
                    redirect_uri: request.provider_redirect_uri,
                    code_verifier: request.code_verifier,
                    binding,
                },
            )
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?;

        Ok(StartedFlow {
            authorization_url: request.url,
            state: request.state,
            redirect_uri,
            browser_nonce,
        })
    }

    /// The tenant of the flow `state` names, if it is in progress. This only
    /// finds the tenant; the flow is verified when it is redeemed there.
    pub async fn tenant_of(&self, state: &str) -> Result<Option<String>, OAuthError> {
        self.flows()?
            .tenant_of(state)
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))
    }

    /// Redeem the flow `state` names in `tenant`, once.
    async fn redeem(&self, tenant_id: &str, state: &str) -> Result<RedeemedFlow, OAuthError> {
        if let Some(record) = self
            .flows()?
            .take(tenant_id, state)
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?
        {
            return Ok(RedeemedFlow {
                connection_id: record.connection_id,
                integration_id: record.integration_id,
                redirect_uri: record.redirect_uri,
                code_verifier: record.code_verifier,
                binding: Some(record.binding),
            });
        }
        // A flow started before flows moved to Valkey, by a process from
        // before the change (a handover runs both). Consumed either way, and
        // redeemed only for the tenant it was issued for.
        let row = self
            .oauth_repo
            .get_and_delete_state(state)
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?
            .ok_or(OAuthError::InvalidState)?;
        if row.tenant_id != tenant_id {
            return Err(OAuthError::InvalidState);
        }
        Ok(RedeemedFlow {
            connection_id: row.connection_id,
            integration_id: row.integration_id,
            redirect_uri: row.redirect_uri,
            code_verifier: row.code_verifier,
            binding: None,
        })
    }

    /// Complete the flow `state` names in `tenant`: check its binding,
    /// exchange the code for tokens, capture any provider-specific callback
    /// params, and store everything on the connection. `callback_params` is
    /// the full parsed callback query string, from which the descriptor's
    /// declared `extra_callback_params` (e.g. Intuit `realmId`) are captured.
    /// `browser_nonce` is the flow's cookie, if the request carried it.
    pub async fn complete(
        &self,
        tenant_id: &str,
        state: &str,
        code: &str,
        callback_params: &std::collections::HashMap<String, String>,
        browser_nonce: Option<&str>,
    ) -> Result<CompletedFlow, OAuthError> {
        let flow = self.redeem(tenant_id, state).await?;
        let started_by = match &flow.binding {
            Some(FlowBinding::Browser { nonce_hash }) => {
                if !oauth_flow::nonce_matches(nonce_hash, browser_nonce) {
                    return Err(OAuthError::BrowserMismatch);
                }
                None
            }
            // Bound by a member's confirmation instead, whoever holds the link.
            Some(FlowBinding::Confirm { started_by }) => Some(started_by.clone()),
            // Started before flows were bound; accepted for this release only.
            None => None,
        };

        // Only a type that takes OAuth has flows.
        find_connection_type(&flow.integration_id)
            .and_then(|meta| meta.oauth_config)
            .ok_or_else(|| OAuthError::NotOAuthIntegration(flow.integration_id.clone()))?;

        // Load connection to get client_id + client_secret
        let conn = self
            .connection_repo
            .get_with_parameters(&flow.connection_id, tenant_id)
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?
            .ok_or(OAuthError::ConnectionNotFound)?;

        let params = conn.connection_parameters.unwrap_or(json!({}));
        let app = self.app_for(tenant_id, &flow.integration_id, &params)?;
        let Authorized {
            fields: granted,
            account: hook_account,
            claims: _,
        } = authorize(
            &self.sealed,
            &self.host_hooks,
            CodeGrant {
                tenant_id,
                connection_id: &flow.connection_id,
                integration_id: &flow.integration_id,
                params: &params,
                app: app.as_deref(),
                code,
                redirect_uri: &flow.redirect_uri,
                code_verifier: flow.code_verifier.as_deref(),
                callback_params,
                confirmed_later: started_by.is_some(),
            },
        )
        .await?;
        let mut updated_params = params.clone();
        let status = match started_by {
            None => {
                if let Some(obj) = updated_params.as_object_mut() {
                    obj.extend(granted);
                }
                ConnectionStatus::Active
            }
            Some(started_by) => {
                // Held apart until a member confirms: nothing that uses a
                // connection's tokens finds these.
                let account = hook_account
                    .map(|account| json!({ "id": account.id, "display": account.display }));
                let previous_status = self
                    .connection_repo
                    .get_by_id(&flow.connection_id, tenant_id)
                    .await
                    .map_err(|e| OAuthError::Internal(e.to_string()))?
                    .map(|connection| connection.status)
                    .filter(|status| *status != ConnectionStatus::PendingConfirmation)
                    .unwrap_or(ConnectionStatus::RequiresReconnection);
                let pending_until =
                    chrono::Utc::now() + chrono::Duration::seconds(PENDING_CONFIRMATION_SECONDS);
                if let Some(obj) = updated_params.as_object_mut() {
                    obj.insert(
                        PENDING_OAUTH_PARAM.to_string(),
                        json!({
                            "id": oauth_flow::new_nonce(),
                            "fields": granted,
                            "account": account,
                            "started_by": started_by,
                            "pending_until": pending_until.to_rfc3339(),
                            "previous_status": previous_status.as_str(),
                        }),
                    );
                }
                ConnectionStatus::PendingConfirmation
            }
        };

        let updated_params = self
            .with_sealed_tokens(
                tenant_id,
                &flow.connection_id,
                &flow.integration_id,
                updated_params,
                &params,
            )
            .await?;
        self.connection_repo
            .update_parameters_and_status(
                &flow.connection_id,
                tenant_id,
                &updated_params,
                status.as_str(),
            )
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?;

        let _ = self
            .host_hooks
            .on_connection_changed(
                tenant_id,
                &flow.connection_id,
                crate::config::ConnectionChangeKind::Upserted {
                    prev_space_id: None,
                    prev_tags: Vec::new(),
                },
            )
            .await;

        Ok(CompletedFlow {
            connection_id: flow.connection_id,
            pending_confirmation: status == ConnectionStatus::PendingConfirmation,
        })
    }

    /// A connection's parameters and its pending authorization, if it has one.
    async fn pending(
        &self,
        tenant_id: &str,
        connection_id: &str,
    ) -> Result<(Value, Option<Value>), OAuthError> {
        let (params, pending, _) = self.pending_of(tenant_id, connection_id).await?;
        Ok((params, pending))
    }

    /// [`Self::pending`], with the connection's type.
    async fn pending_of(
        &self,
        tenant_id: &str,
        connection_id: &str,
    ) -> Result<(Value, Option<Value>, String), OAuthError> {
        let conn = self
            .connection_repo
            .get_with_parameters(connection_id, tenant_id)
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?
            .ok_or(OAuthError::ConnectionNotFound)?;
        let integration_id = conn.integration_id.unwrap_or_default();
        let params = conn.connection_parameters.unwrap_or(json!({}));
        let pending = params.get(PENDING_OAUTH_PARAM).cloned();
        Ok((params, pending, integration_id))
    }

    /// What a pending connection shows whoever is to confirm it.
    pub async fn pending_confirmation(
        &self,
        tenant_id: &str,
        connection_id: &str,
    ) -> Result<Option<PendingConfirmation>, OAuthError> {
        let (_, pending) = self.pending(tenant_id, connection_id).await?;
        Ok(pending.map(|pending| PendingConfirmation {
            id: pending["id"].as_str().unwrap_or_default().to_string(),
            account: pending.get("account").filter(|a| !a.is_null()).cloned(),
            started_by: pending["started_by"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            authorized_at: pending["fields"]["authorized_at"]
                .as_str()
                .map(str::to_string),
            pending_until: pending["pending_until"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        }))
    }

    /// Confirm a connection a flow started without a browser authorized: its
    /// tokens become the connection's, and it becomes `ACTIVE`. Refused once
    /// its time to be confirmed is over; the tokens are then dropped.
    pub async fn confirm(
        &self,
        tenant_id: &str,
        connection_id: &str,
        pending_id: &str,
    ) -> Result<(), OAuthError> {
        let (mut params, pending, integration_id) =
            self.pending_of(tenant_id, connection_id).await?;
        let pending = pending.ok_or(OAuthError::NotPending)?;
        if !pending_named(&pending, pending_id) {
            return Err(OAuthError::PendingChanged);
        }
        if pending_expired(&pending, chrono::Utc::now()) {
            self.drop_pending(tenant_id, connection_id, params, &pending)
                .await?;
            return Err(OAuthError::ConfirmationExpired);
        }
        let stored = params.clone();
        if let Some(obj) = params.as_object_mut() {
            obj.remove(PENDING_OAUTH_PARAM);
            if let Some(fields) = pending["fields"].as_object() {
                obj.extend(fields.clone());
            }
        }
        // The tokens become the connection's, and are sealed as they do.
        let params = self
            .with_sealed_tokens(tenant_id, connection_id, &integration_id, params, &stored)
            .await?;
        self.connection_repo
            .update_parameters_and_status(
                connection_id,
                tenant_id,
                &params,
                ConnectionStatus::Active.as_str(),
            )
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?;
        let _ = self
            .host_hooks
            .on_connection_changed(
                tenant_id,
                connection_id,
                crate::config::ConnectionChangeKind::Upserted {
                    prev_space_id: None,
                    prev_tags: Vec::new(),
                },
            )
            .await;
        Ok(())
    }

    /// Reject a connection a flow started without a browser authorized: its
    /// tokens are dropped and revoked at the provider.
    pub async fn reject(
        &self,
        tenant_id: &str,
        connection_id: &str,
        pending_id: &str,
    ) -> Result<(), OAuthError> {
        let (params, pending) = self.pending(tenant_id, connection_id).await?;
        let pending = pending.ok_or(OAuthError::NotPending)?;
        if !pending_named(&pending, pending_id) {
            return Err(OAuthError::PendingChanged);
        }
        self.drop_pending(tenant_id, connection_id, params, &pending)
            .await
    }

    /// Drop and revoke the pending authorization of every connection of
    /// `tenants` whose time to be confirmed is over. Returns how many were
    /// dropped. Only the tenants a process serves: where processes share a
    /// database, another's tenants' credentials are sealed under keys this one
    /// does not hold. A connection that fails is logged and left for the next
    /// sweep; the others go on.
    pub async fn expire_pending(&self, tenants: &[String]) -> Result<u64, OAuthError> {
        let now = chrono::Utc::now();
        let mut dropped = 0;
        for (connection_id, tenant_id) in self
            .connection_repo
            .list_with_status(ConnectionStatus::PendingConfirmation.as_str(), tenants)
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?
        {
            let expired = async {
                let (params, pending) = self.pending(&tenant_id, &connection_id).await?;
                match pending {
                    Some(pending) if pending_expired(&pending, now) => {
                        self.drop_pending(&tenant_id, &connection_id, params, &pending)
                            .await?;
                        Ok::<_, OAuthError>(true)
                    }
                    _ => Ok(false),
                }
            };
            match expired.await {
                Ok(true) => dropped += 1,
                Ok(false) | Err(OAuthError::ConnectionNotFound) => {}
                Err(error) => tracing::warn!(
                    connection_id,
                    %error,
                    "dropping an unconfirmed OAuth authorization failed; retried next sweep"
                ),
            }
        }
        Ok(dropped)
    }

    /// Remove a pending authorization, restore the status the connection had
    /// before, and revoke the dropped tokens at the provider (best effort).
    async fn drop_pending(
        &self,
        tenant_id: &str,
        connection_id: &str,
        mut params: Value,
        pending: &Value,
    ) -> Result<(), OAuthError> {
        if let Some(obj) = params.as_object_mut() {
            obj.remove(PENDING_OAUTH_PARAM);
        }
        let status = pending["previous_status"]
            .as_str()
            .map(ConnectionStatus::parse)
            .filter(|status| *status != ConnectionStatus::Unknown)
            .unwrap_or(ConnectionStatus::RequiresReconnection);
        self.connection_repo
            .update_parameters_and_status(connection_id, tenant_id, &params, status.as_str())
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?;

        let _ = self
            .host_hooks
            .on_connection_changed(
                tenant_id,
                connection_id,
                crate::config::ConnectionChangeKind::Upserted {
                    prev_space_id: None,
                    prev_tags: Vec::new(),
                },
            )
            .await;

        let integration_id = self
            .connection_repo
            .get_by_id(connection_id, tenant_id)
            .await
            .map_err(|e| OAuthError::Internal(e.to_string()))?
            .and_then(|connection| connection.integration_id);
        let oauth_config = integration_id
            .as_deref()
            .and_then(find_connection_type)
            .and_then(|meta| meta.oauth_config);
        if let (Some(_), Some(integration_id)) = (oauth_config, integration_id) {
            // The dropped tokens, with the connection's client credentials.
            // A platform app's sealed client secret goes with this request.
            let mut revoked = match self.app_for(tenant_id, &integration_id, &params) {
                Ok(Some(app)) => self
                    .sealed
                    .with_app(&integration_id, &params, &app)
                    .unwrap_or_else(|_| params.clone()),
                _ => params.clone(),
            };
            if let (Some(obj), Some(fields)) =
                (revoked.as_object_mut(), pending["fields"].as_object())
            {
                obj.remove("access_token");
                obj.remove("refresh_token");
                obj.extend(fields.clone());
            }
            // The tokens came sealed, and seal names one to the provider.
            let outcome = self
                .sealed
                .revoke_token(tenant_id, connection_id, &integration_id, &revoked)
                .await
                .map(|_| ());
            if let Err(error) = outcome {
                tracing::warn!(
                    connection_id,
                    %error,
                    "revoking an unconfirmed OAuth authorization failed"
                );
            }
        }
        Ok(())
    }
}

/// Whether `pending` is the authorization `pending_id` names.
fn pending_named(pending: &Value, pending_id: &str) -> bool {
    !pending_id.is_empty() && pending["id"].as_str() == Some(pending_id)
}

/// Whether a pending authorization's time to be confirmed is over at `now`.
/// One with no readable deadline is over.
fn pending_expired(pending: &Value, now: chrono::DateTime<chrono::Utc>) -> bool {
    pending["pending_until"]
        .as_str()
        .and_then(|until| chrono::DateTime::parse_from_rfc3339(until).ok())
        .is_none_or(|until| until <= now)
}

/// An authorization-code flow's first step, as the provider is to see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationRequest {
    /// Where to send the user.
    pub url: String,
    /// The flow's state, as in the URL.
    pub state: String,
    /// The PKCE verifier the code exchange sends, if the provider wants PKCE.
    pub code_verifier: Option<String>,
    /// What the provider takes as `redirect_uri`, in the URL and the code
    /// exchange: the redirect URI, or the connection field the descriptor
    /// names (eBay's RuName).
    pub provider_redirect_uri: String,
}

/// The authorization URL a connection of `integration_id` with `params`
/// sends the user to, coming back to `redirect_uri`, on the platform `app`
/// if it is on one. Keeps nothing: where the flow's state and verifier are
/// held until the callback is the caller's choice.
pub fn authorization_request(
    integration_id: &str,
    params: &Value,
    redirect_uri: &str,
    app: Option<&oauth_apps::OAuthAppCredentials>,
) -> Result<AuthorizationRequest, OAuthError> {
    authorization_request_with(integration_id, params, redirect_uri, || Ok(app))
}

/// [`authorization_request`], with the platform app found by `app` once the
/// type is known to take OAuth.
fn authorization_request_with<App>(
    integration_id: &str,
    params: &Value,
    redirect_uri: &str,
    app: impl FnOnce() -> Result<Option<App>, OAuthError>,
) -> Result<AuthorizationRequest, OAuthError>
where
    App: std::ops::Deref<Target = oauth_apps::OAuthAppCredentials>,
{
    // Look up OAuthConfig from the connection type metadata
    let meta = find_connection_type(integration_id)
        .ok_or_else(|| OAuthError::NotOAuthIntegration(integration_id.to_string()))?;

    let oauth_config = meta
        .oauth_config
        .ok_or_else(|| OAuthError::NotOAuthIntegration(integration_id.to_string()))?;

    // Effective config: static descriptor for curated providers; connection
    // params only for params-driven generic types (see provider_auth).
    let effective =
        crate::auth::provider_auth::resolve_effective_oauth_config(oauth_config, params);
    if effective.auth_url.is_empty() {
        return Err(OAuthError::MissingParameter("auth_url".to_string()));
    }

    let app = app()?;
    let (client_id, scopes) = match &app {
        Some(app) => (
            app.client_id.clone(),
            oauth_apps::scopes_for(app, params["scopes"].as_str(), oauth_config.default_scopes)
                .map_err(OAuthError::App)?,
        ),
        None => (
            params["client_id"]
                .as_str()
                .ok_or(OAuthError::MissingParameter("client_id".to_string()))?
                .to_string(),
            params["scopes"]
                .as_str()
                .unwrap_or(oauth_config.default_scopes)
                .to_string(),
        ),
    };

    // Generate a cryptographically random state token
    let state = generate_state();
    // What the provider takes as `redirect_uri`, in the authorize URL and
    // the code exchange: runtara's callback URL, or the connection field
    // the descriptor names (eBay's RuName, the name under which the
    // callback URL is registered with eBay).
    let provider_redirect_uri = match oauth_config.redirect_uri_param {
        "" => redirect_uri.to_string(),
        field => {
            if app.is_some() {
                return Err(OAuthError::App(format!(
                    "platform OAuth apps do not carry the `{field}` a {integration_id} \
                     connection sends as its redirect_uri"
                )));
            }
            params[field]
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| OAuthError::MissingParameter(field.to_string()))?
                .to_string()
        }
    };

    // PKCE (RFC 7636) when the provider descriptor requires it: attach an S256
    // code_challenge to the authorize URL and keep the verifier in the flow.
    let (code_verifier, pkce_query) = if effective.pkce_required {
        let (verifier, challenge) = generate_pkce();
        let q = format!(
            "&code_challenge={}&code_challenge_method=S256",
            urlencoding::encode(&challenge)
        );
        (Some(verifier), q)
    } else {
        (None, String::new())
    };

    let url = format_authorization_url(
        &effective.auth_url,
        &client_id,
        &provider_redirect_uri,
        &scopes,
        &state,
        &pkce_query,
        oauth_config.authorize_params,
    );

    Ok(AuthorizationRequest {
        url,
        state,
        code_verifier,
        provider_redirect_uri,
    })
}

/// An authorization code come back to a connection, to be exchanged.
#[derive(Debug, Clone, Copy)]
pub struct CodeGrant<'a> {
    pub tenant_id: &'a str,
    pub connection_id: &'a str,
    pub integration_id: &'a str,
    /// The connection's parameters, as stored.
    pub params: &'a Value,
    /// The platform app the connection is on, if it is on one.
    pub app: Option<&'a oauth_apps::OAuthAppCredentials>,
    pub code: &'a str,
    /// What the authorization URL sent as `redirect_uri`
    /// ([`AuthorizationRequest::provider_redirect_uri`]).
    pub redirect_uri: &'a str,
    pub code_verifier: Option<&'a str>,
    /// The callback's whole query.
    pub callback_params: &'a std::collections::HashMap<String, String>,
    /// Whether a member confirms the authorization afterwards: the hooks
    /// are told.
    pub confirmed_later: bool,
}

/// What an authorization code brought a connection.
#[derive(Debug, Clone)]
pub struct Authorized {
    /// The fields to store on the connection: the tokens (sealed), their
    /// expiry, when it was authorized, the descriptor's callback parameters,
    /// and what the type's hook writes.
    pub fields: serde_json::Map<String, Value>,
    /// The account the authorization is for, if the type's hook says.
    pub account: Option<crate::hooks::HookAccount>,
    /// The access token's claims seal read out, as the type's policy names
    /// them.
    pub claims: Option<Value>,
}

/// Exchanges `grant`'s code for the connection's tokens through `sealed`,
/// with the type's hooks run by `host_hooks` where its declaration has them:
/// the callback's check before the code is spent, and the account's after,
/// with the tokens just granted. Stores nothing.
pub async fn authorize(
    sealed: &Arc<crate::sealed::SealedCredentials>,
    host_hooks: &Arc<dyn crate::config::ConnectionHostHooks>,
    grant: CodeGrant<'_>,
) -> Result<Authorized, OAuthError> {
    let CodeGrant {
        tenant_id,
        connection_id,
        integration_id,
        params,
        app,
        code,
        redirect_uri,
        code_verifier,
        callback_params,
        confirmed_later,
    } = grant;
    // Look up OAuthConfig
    let meta = find_connection_type(integration_id)
        .ok_or_else(|| OAuthError::NotOAuthIntegration(integration_id.to_string()))?;
    let oauth_config = meta
        .oauth_config
        .ok_or_else(|| OAuthError::NotOAuthIntegration(integration_id.to_string()))?;

    // seal sends the client secret with the code, so the pair comes back
    // already sealed. A platform app's sealed secret goes with this
    // exchange, and is never written back.
    let with_app = match app {
        Some(app) => Some(
            sealed
                .with_app(integration_id, params, app)
                .map_err(|error| OAuthError::Internal(error.to_string()))?,
        ),
        None => None,
    };
    let exchanging = with_app.as_ref().unwrap_or(params);
    if exchanging["client_id"].as_str().is_none() {
        return Err(OAuthError::MissingParameter("client_id".to_string()));
    }
    if !crate::sealed::policy::sealed_authorized_client(integration_id, exchanging) {
        return Err(OAuthError::MissingParameter("client_secret".to_string()));
    }
    let hook = HookRun {
        sealed,
        host_hooks,
        tenant_id,
        connection_id,
        callback_params,
        confirmed_later,
    };
    // A declared type's own check of the callback, before the code is
    // spent.
    let declared = crate::declared::find(integration_id);
    if let Some(declared) = &declared
        && declared
            .declaration
            .hooks
            .as_ref()
            .is_some_and(|hooks| hooks.check_callback)
    {
        hook.run(declared, crate::hooks::HookPhase::Callback, params, None)
            .await?;
    }

    let grant = sealed
        .exchange_code(
            tenant_id,
            connection_id,
            integration_id,
            exchanging,
            code,
            redirect_uri,
            code_verifier,
        )
        .await
        .map_err(|error| {
            if let Some(app) = app {
                oauth_apps::record_provider_error(&app.app_id, "exchange", &error.message);
            }
            OAuthError::TokenExchangeFailed(error.message)
        })?;
    // What the access token says of the consent it came from, where seal
    // read it: a sealed token cannot be read here.
    let claims = grant.claims;
    let mut token_response = json!({
        "access_token": grant.access_token,
        "expires_in": grant.expires_in,
    });
    if let Some(refresh_token) = grant.refresh_token {
        token_response["refresh_token"] = refresh_token;
    }

    let mut fields = granted_fields(&token_response, oauth_config, callback_params)?;
    // A declared type's hook finds the account the authorization is for,
    // asking the provider with the tokens just granted.
    let mut account = None;
    if let Some(declared) = &declared
        && declared
            .declaration
            .hooks
            .as_ref()
            .is_some_and(|hooks| hooks.after_authorization)
    {
        let mut presenting = params.clone();
        if let Some(obj) = presenting.as_object_mut() {
            obj.extend(fields.clone());
        }
        let output = hook
            .run(
                declared,
                crate::hooks::HookPhase::Authorized,
                &presenting,
                claims.as_ref(),
            )
            .await?;
        fields.extend(output.fields);
        account = output.account;
    }
    Ok(Authorized {
        fields,
        account,
        claims,
    })
}

/// A flow's hooks, as one connection's.
struct HookRun<'a> {
    sealed: &'a Arc<crate::sealed::SealedCredentials>,
    host_hooks: &'a Arc<dyn crate::config::ConnectionHostHooks>,
    tenant_id: &'a str,
    connection_id: &'a str,
    callback_params: &'a std::collections::HashMap<String, String>,
    confirmed_later: bool,
}

impl HookRun<'_> {
    /// Runs `declared`'s hook in `phase` for a connection that holds
    /// `params` (with the tokens just granted, once they are). Its requests
    /// go through seal as that connection; what it hands back is held to
    /// the declaration. A hook that says the authorization cannot be used,
    /// or that could not be run, fails the flow as an account that could not
    /// be found does.
    async fn run(
        &self,
        declared: &crate::declared::DeclaredType,
        phase: crate::hooks::HookPhase,
        params: &Value,
        claims: Option<&Value>,
    ) -> Result<crate::hooks::HookOutput, OAuthError> {
        use crate::hooks::{HookPhase, HookRefusal};
        let connection_id = self.connection_id;
        let declaration = declared.declaration;
        let component = declared
            .component
            .clone()
            .ok_or_else(|| OAuthError::Internal("the type's hooks ship no component".into()))?;
        let input = crate::hooks::input(
            declaration,
            phase,
            connection_id,
            params,
            self.callback_params,
            claims,
            self.confirmed_later,
        );
        let max_requests = match phase {
            HookPhase::Callback => 0,
            HookPhase::Authorized => declaration
                .hooks
                .as_ref()
                .and_then(|hooks| hooks.max_requests)
                .unwrap_or(runtara_dsl::declared_connection::DEFAULT_HOOK_REQUESTS),
        };
        let request = crate::hooks::HookRequest {
            tenant_id: self.tenant_id.to_owned(),
            connection_id: connection_id.to_owned(),
            integration_id: declaration.integration_id.clone(),
            component,
            input: serde_json::to_vec(&input).map_err(|e| OAuthError::Internal(e.to_string()))?,
            max_requests,
        };
        let http = Arc::new(crate::hooks::SealedHookHttp {
            sealed: self.sealed.clone(),
            tenant_id: self.tenant_id.to_owned(),
            connection_id: connection_id.to_owned(),
            integration_id: declaration.integration_id.clone(),
            params: params.clone(),
        });
        let display = &declaration.display_name;
        let bytes = self
            .host_hooks
            .run_connection_hook(request, http)
            .await
            .map_err(|error| {
                let message = match error {
                    crate::config::ConnectionHostError::NotFound(m)
                    | crate::config::ConnectionHostError::Invalid(m)
                    | crate::config::ConnectionHostError::Internal(m) => m,
                };
                tracing::warn!(connection_id, integration_id = %declaration.integration_id, ?phase, %message, "a connection hook did not run");
                OAuthError::AccountUnresolved(format!(
                    "{display}: the account could not be found right now; authorize again"
                ))
            })?;
        crate::hooks::checked_output(declaration, phase, &bytes).map_err(|refusal| match refusal {
            HookRefusal::Said(message) => OAuthError::AccountUnresolved(format!("{display}: {message}")),
            HookRefusal::Invalid(problem) => {
                tracing::warn!(connection_id, integration_id = %declaration.integration_id, ?phase, %problem, "a connection hook's output was refused");
                OAuthError::AccountUnresolved(format!(
                    "{display}: the account could not be found; authorize again"
                ))
            }
        })
    }
}

/// Build authorization URL. `response_type=code` is mandatory for the
/// authorization-code grant (RFC 6749 §4.1.1); strict providers (Intuit)
/// reject the request outright without it. Empty scopes are omitted per
/// RFC 6749 §4.1.1 so providers that configure scopes on the API client
/// never receive `&scope=`. The descriptor's own parameters go last, as
/// written (Zoho issues a refresh token only for `access_type=offline`).
fn format_authorization_url(
    auth_url: &str,
    client_id: &str,
    redirect_uri: &str,
    scopes: &str,
    state: &str,
    pkce_query: &str,
    authorize_params: &str,
) -> String {
    let scope_query = if scopes.trim().is_empty() {
        String::new()
    } else {
        format!("&scope={}", urlencoding::encode(scopes.trim()))
    };
    let extra_params = match authorize_params {
        "" => String::new(),
        params => format!("&{params}"),
    };
    format!(
        "{auth_url}?response_type=code&client_id={}&redirect_uri={}{scope_query}&state={}{pkce_query}{extra_params}",
        urlencoding::encode(client_id),
        urlencoding::encode(redirect_uri),
        urlencoding::encode(state),
    )
}

/// What a completed flow adds to a connection: the tokens, their expiry, the
/// time of authorization, and the descriptor's extra callback params.
fn granted_fields(
    token_response: &Value,
    oauth_config: &OAuthConfig,
    callback_params: &std::collections::HashMap<String, String>,
) -> Result<serde_json::Map<String, Value>, OAuthError> {
    let mut obj = serde_json::Map::new();
    if let Some(at) = token_response.get("access_token") {
        obj.insert("access_token".to_string(), at.clone());
    }
    if let Some(rt) = token_response.get("refresh_token") {
        obj.insert("refresh_token".to_string(), rt.clone());
    }
    let now = chrono::Utc::now();
    let expiry_from = |secs: i64| {
        (secs > 0)
            .then(|| chrono::Duration::try_seconds(secs))
            .flatten()
            .and_then(|delta| now.checked_add_signed(delta))
    };
    let expires_at = token_response["expires_in"]
        .as_i64()
        .or_else(|| token_response["expires_in"].as_str()?.trim().parse().ok())
        .and_then(expiry_from)
        .or_else(|| oauth_config.default_token_ttl_seconds.and_then(expiry_from));
    if let Some(expires_at) = expires_at {
        obj.insert(
            "token_expires_at".to_string(),
            Value::String(expires_at.to_rfc3339()),
        );
    }
    // Stamp the successful authorization time for the grant-health card.
    obj.insert(
        "authorized_at".to_string(),
        Value::String(chrono::Utc::now().to_rfc3339()),
    );
    // Capture provider-specific callback params declared by the descriptor
    // (e.g. a `realmId` that every API path of the provider names).
    merge_extra_callback_params(&mut obj, oauth_config, callback_params)?;
    Ok(obj)
}

/// Merge the descriptor's declared extra callback params (e.g. `realmId`) from
/// the callback query into the connection params object. Errors if a required one is
/// missing.
fn merge_extra_callback_params(
    obj: &mut serde_json::Map<String, Value>,
    oauth_config: &OAuthConfig,
    callback_params: &std::collections::HashMap<String, String>,
) -> Result<(), OAuthError> {
    for ecp in oauth_config.extra_callback_params {
        match callback_params.get(ecp.query_name) {
            Some(val) => {
                obj.insert(ecp.param_name.to_string(), Value::String(val.clone()));
            }
            None if ecp.required => {
                return Err(OAuthError::MissingParameter(ecp.query_name.to_string()));
            }
            None => {}
        }
    }
    Ok(())
}

/// Generate a 32-byte hex-encoded random state token.
fn generate_state() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Generate a PKCE (RFC 7636) `(code_verifier, code_challenge)` pair. The verifier
/// is 32 bytes of CSPRNG entropy, base64url-encoded (43 chars, all unreserved); the
/// challenge is the base64url of its SHA-256 (the `S256` method).
fn generate_pkce() -> (String, String) {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_dsl::agent_meta::{ExtraCallbackParam, TokenEndpointAuth};
    use std::collections::HashMap;

    fn cfg_with(extra: &'static [ExtraCallbackParam]) -> OAuthConfig {
        OAuthConfig {
            auth_url: "",
            token_url: "",
            default_scopes: "",
            token_endpoint_auth: TokenEndpointAuth::FormBody,
            refresh_token_rotates: false,
            base_url: "",
            sandbox_base_url: "",
            base_url_path_template: "",
            extra_callback_params: extra,
            reauth_on_error_codes: &[],
            revocation_endpoint: "",
            pkce_required: false,
            params_driven: false,
            authorize_params: "",
            token_header_prefix: "",
            redirect_uri_param: "",
            default_token_ttl_seconds: None,
            declared: None,
        }
    }

    static REALM: &[ExtraCallbackParam] = &[ExtraCallbackParam {
        query_name: "realmId",
        param_name: "realm_id",
        required: true,
    }];

    #[test]
    fn captures_declared_callback_param_under_stored_key() {
        let cfg = cfg_with(REALM);
        let mut obj = serde_json::Map::new();
        let mut q = HashMap::new();
        q.insert("realmId".to_string(), "12345".to_string());
        merge_extra_callback_params(&mut obj, &cfg, &q).unwrap();
        // Captured under the descriptor's param_name (realm_id), from the query name (realmId).
        assert_eq!(obj.get("realm_id").and_then(|v| v.as_str()), Some("12345"));
    }

    #[test]
    fn errors_when_required_callback_param_missing() {
        let cfg = cfg_with(REALM);
        let mut obj = serde_json::Map::new();
        let q = HashMap::new();
        assert!(matches!(
            merge_extra_callback_params(&mut obj, &cfg, &q),
            Err(OAuthError::MissingParameter(_))
        ));
    }

    #[test]
    fn pkce_challenge_is_s256_of_verifier() {
        let (verifier, challenge) = generate_pkce();
        // Verifier: 43 chars, all PKCE-unreserved (base64url of 32 bytes, no padding).
        assert_eq!(verifier.len(), 43);
        assert!(
            verifier
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
        // Challenge must equal base64url(SHA-256(verifier)) — the S256 method.
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
        assert!(
            !challenge.contains('='),
            "challenge must be unpadded base64url"
        );
    }

    #[test]
    fn ignores_missing_optional_callback_param() {
        static OPT: &[ExtraCallbackParam] = &[ExtraCallbackParam {
            query_name: "foo",
            param_name: "foo",
            required: false,
        }];
        let cfg = cfg_with(OPT);
        let mut obj = serde_json::Map::new();
        merge_extra_callback_params(&mut obj, &cfg, &HashMap::new()).unwrap();
        assert!(obj.is_empty());
    }

    #[test]
    fn granted_fields_uses_default_token_ttl_when_expires_in_omitted() {
        let mut cfg = cfg_with(&[]);
        cfg.default_token_ttl_seconds = Some(3600);

        let before = chrono::Utc::now();
        let fields =
            granted_fields(&json!({"access_token": "tok"}), &cfg, &HashMap::new()).unwrap();
        let after = chrono::Utc::now();
        let expires_at =
            chrono::DateTime::parse_from_rfc3339(fields["token_expires_at"].as_str().unwrap())
                .unwrap()
                .with_timezone(&chrono::Utc);
        assert!(expires_at >= before + chrono::Duration::seconds(3595));
        assert!(expires_at <= after + chrono::Duration::seconds(3605));

        // Explicit expires_in takes precedence over the descriptor default.
        let explicit = granted_fields(
            &json!({"access_token": "tok", "expires_in": "600"}),
            &cfg,
            &HashMap::new(),
        )
        .unwrap();
        let explicit_at =
            chrono::DateTime::parse_from_rfc3339(explicit["token_expires_at"].as_str().unwrap())
                .unwrap()
                .with_timezone(&chrono::Utc);
        assert!(explicit_at <= chrono::Utc::now() + chrono::Duration::seconds(605));

        // Overflowing expires_in falls back to the descriptor default TTL instead of leaving expiry unset.
        let overflow_before = chrono::Utc::now();
        let overflowed = granted_fields(
            &json!({"access_token": "tok", "expires_in": i64::MAX}),
            &cfg,
            &HashMap::new(),
        )
        .unwrap();
        let overflow_after = chrono::Utc::now();
        let overflow_at =
            chrono::DateTime::parse_from_rfc3339(overflowed["token_expires_at"].as_str().unwrap())
                .unwrap()
                .with_timezone(&chrono::Utc);
        assert!(overflow_at >= overflow_before + chrono::Duration::seconds(3595));
        assert!(overflow_at <= overflow_after + chrono::Duration::seconds(3605));

        // Without expires_in or a descriptor fallback, token_expires_at stays unset.
        let no_ttl = granted_fields(
            &json!({"access_token": "tok"}),
            &cfg_with(&[]),
            &HashMap::new(),
        )
        .unwrap();
        assert!(no_ttl.get("token_expires_at").is_none());
    }

    #[test]
    fn authorization_url_omits_scope_param_when_empty_and_encodes_when_present() {
        let without_scope = format_authorization_url(
            "https://auth.example.com/v1/authorize",
            "cid-1",
            "http://localhost:7001/api/oauth/callback",
            "   ",
            "st-1",
            "",
            "",
        );
        assert!(!without_scope.contains("&scope="));
        assert!(without_scope.contains("response_type=code"));
        assert!(without_scope.contains("&state=st-1"));

        let with_scope = format_authorization_url(
            "https://auth.example.com/authorize",
            "cid-1",
            "http://localhost:7001/api/oauth/callback",
            " read write ",
            "st-1",
            "",
            "access_type=offline",
        );
        assert!(with_scope.contains("&scope=read%20write&state=st-1"));
        assert!(with_scope.ends_with("&access_type=offline"));
    }
}
