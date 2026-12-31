// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Developing a connection type and its agent end to end, without a server.
//!
//! A [`Harness`] is what a runtara engine is to a capability's call, and
//! nothing else: runtara's schema in a PostgreSQL of Docker's
//! ([`postgres`]), seal in this process holding the connections' secrets,
//! the connection types of a components directory (runtara's and this
//! repository's, declared and derived), and a test runner whose runs reach
//! the host's own outbound service (`runtara_environment::outbound_http`):
//! a connection's request pinned to its base URL and sent by seal with the
//! secret. [`Harness::connect`] saves a connection as a member would, its
//! secrets sealed as they are entered; [`Harness::call`] runs an agent's
//! capability with it, on the runner, against the vendor (or a stand-in for
//! its API).
//!
//! The runner needs runtara's `runtara-run` (`RUNTARA_EXECUTOR_RUN_BIN`, see
//! [`run_binary`]) and the components (`scripts/dev-components.sh`).

pub mod callback;
pub mod postgres;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, anyhow};
use runtara_component_host::{ConnectionResolverHost, OutboundHttpHost, PresignHost};
use runtara_connections::config::{
    ConnectionHostError, ConnectionHostHooks, ConnectionSummaryQuery, HostHookFuture,
    NoOpConnectionHostHooks,
};
use runtara_connections::hooks::{HookHttp, HookRequest};
use runtara_connections::repository::connections::ConnectionRepository;
use runtara_connections::sealed::keys::PgKeySource;
use runtara_connections::sealed::{Allowances, SealedCredentials};
use runtara_connections::service::connections::ConnectionService;
use runtara_connections::service::oauth::{CodeGrant, authorization_request, authorize};
use runtara_connections::{
    ConnectionsConfig, ConnectionsFacade, ConnectionsState, IntegrationCompatibility,
};
use runtara_environment::outbound_http::{
    NativeConnectionResolver, NativeOutboundHttp, PresignService,
};
use runtara_environment::runner::connection_hooks::HookPlacement;
use runtara_test_runner::capability::Call;
use runtara_test_runner::{HostServices, Settings, TestRunner};
use serde_json::{Value, json};
use sqlx::PgPool;

pub use runtara_test_runner::capability::Tested;

/// The tenant a harness's connections and calls are for.
pub const TENANT: &str = "dev";

/// runtara's checkout beside this repository (`../runtara`), whose
/// migrations make the schema and whose `runtara-run` runs the guests.
pub fn runtara_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../runtara")
}

/// `runtara-run`: `RUNTARA_EXECUTOR_RUN_BIN`, else runtara's debug build
/// (`cargo build -p runtara-run` in `../runtara`).
pub fn run_binary() -> PathBuf {
    std::env::var_os("RUNTARA_EXECUTOR_RUN_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| runtara_dir().join("target/debug/runtara-run"))
}

/// How a [`Harness`] is made.
pub struct Options {
    /// The database, which gets runtara's schema.
    pub database_url: String,
    /// The key seal's tenant keys are wrapped with. Keep it to keep the
    /// connections a database holds usable.
    pub seal_key: [u8; 32],
    /// The components: each agent's `.wasm` and `.meta.json`, the workflow
    /// runtime, and the connection types (`runtara_connection_<id>.*`).
    pub components: PathBuf,
    /// Stand-ins for connection types' APIs, by type
    /// (`stripe_api_key` → `http://127.0.0.1:…`): their requests go there,
    /// and seal's policy names them. A stand-in on loopback is reachable.
    pub stand_ins: BTreeMap<String, String>,
    /// Other services on this machine a connection may reach over plain
    /// HTTP, by base URL (a mock OAuth provider): its URLs are saved, and
    /// seal sends there.
    pub local: Vec<String>,
}

/// A runtara engine's part in a capability's call. See the crate's docs.
pub struct Harness {
    pool: PgPool,
    sealed: Arc<SealedCredentials>,
    compatibility: Arc<IntegrationCompatibility>,
    hooks: Arc<dyn ConnectionHostHooks>,
    runner: TestRunner,
    components: PathBuf,
}

/// An authorization begun ([`Harness::begin_authorization`]): the
/// connection it is for, and where to send the browser.
pub struct Authorization {
    /// The connection, saved before the provider is asked.
    pub connection_id: String,
    integration_id: String,
    /// Where to send the browser.
    pub url: String,
    state: String,
    code_verifier: Option<String>,
    provider_redirect_uri: String,
}

/// A declared type's hooks, placed with the harness's runner, as the
/// engine places them with its own.
struct Hooks(OnceLock<HookPlacement>);

impl ConnectionHostHooks for Hooks {
    // A harness has no spaces, tags or usage views: as a host with none.
    fn resolve_space_and_tags<'a>(
        &'a self,
        tenant_id: &'a str,
        space_id: Option<&'a str>,
        tags: Option<&'a [String]>,
        default_to_top: bool,
    ) -> HostHookFuture<'a, (Option<String>, Vec<String>)> {
        NoOpConnectionHostHooks.resolve_space_and_tags(tenant_id, space_id, tags, default_to_top)
    }

    fn connection_used_by<'a>(
        &'a self,
        _tenant_id: &'a str,
        _connection_id: &'a str,
    ) -> HostHookFuture<'a, Vec<Value>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_connection_summaries<'a>(
        &'a self,
        _tenant_id: &'a str,
        _query: ConnectionSummaryQuery,
    ) -> HostHookFuture<'a, Option<Value>> {
        Box::pin(async { Ok(None) })
    }

    fn connection_overview<'a>(
        &'a self,
        _tenant_id: &'a str,
        _connection_id: &'a str,
    ) -> HostHookFuture<'a, Option<Value>> {
        Box::pin(async { Ok(None) })
    }

    fn run_connection_hook<'a>(
        &'a self,
        request: HookRequest,
        http: Arc<dyn HookHttp>,
    ) -> HostHookFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let placement = self.0.get().ok_or_else(|| {
                ConnectionHostError::Internal("the runner is not up yet".to_owned())
            })?;
            placement
                .run(request, http)
                .await
                .map_err(ConnectionHostError::Internal)
        })
    }
}

impl Harness {
    /// Makes the schema, registers the connection types of the components,
    /// and starts seal and the runner.
    pub async fn start(options: Options) -> Result<Self> {
        let pool = PgPool::connect(&options.database_url)
            .await
            .context("the database")?;
        postgres::migrate(&pool, &runtara_dir()).await?;

        let loopback: Vec<url_host::Host> = options
            .stand_ins
            .values()
            .chain(&options.local)
            .filter_map(|base| url_host::of(base))
            .filter(|host| host.is_loopback())
            .collect();
        if !loopback.is_empty() {
            // A stand-in or a mock on this machine, over plain HTTP.
            runtara_connections::net::allow_loopback_for_tests();
            runtara_environment::outbound_http::allow_proxy_http_loopback_for_tests();
        }
        let sealed = Arc::new(
            SealedCredentials::in_process(
                Arc::new(PgKeySource::new(pool.clone())),
                &options.seal_key,
                Allowances {
                    private_hosts: loopback.iter().map(|host| host.with_port()).collect(),
                    plain_http_hosts: loopback.iter().map(|host| host.name.clone()).collect(),
                    api_bases: options.stand_ins.clone(),
                    ..Default::default()
                },
            )
            .map_err(|error| anyhow!("seal: {error}"))?,
        );

        let described =
            runtara_component_host::agent_metadata::metadata_from_dir(&options.components)
                .with_context(|| format!("the components in {}", options.components.display()))?;
        runtara_connections::derived::register(described.declared_connection_types)
            .map_err(|error| anyhow!("the connection types agents declare: {error}"))?;
        let compatibility = Arc::new(IntegrationCompatibility::from_catalog(&described.catalog));
        let facade = Arc::new(ConnectionsFacade::new(ConnectionsState::from_config(
            ConnectionsConfig {
                sealed: sealed.clone(),
                db_pool: pool.clone(),
                redis_manager: None,
                public_base_url: "http://localhost".into(),
                oauth_complete_url: None,
                http_client: runtara_connections::net::build_hardened_client(),
                compatibility: compatibility.clone(),
                agent_catalog: described.catalog.clone(),
                connection_events: None,
                oauth: Default::default(),
                host_hooks: None,
            },
        )));
        let runner = TestRunner::start_with(
            Settings::default(),
            HostServices {
                outbound_http: Some(Arc::new(NativeOutboundHttp {
                    stand_in_api_bases: options.stand_ins.clone(),
                    ..NativeOutboundHttp::new(
                        facade.clone(),
                        runtara_connections::net::build_hardened_client(),
                    )
                }) as Arc<dyn OutboundHttpHost>),
                connections: Some(Arc::new(NativeConnectionResolver(facade.clone()))
                    as Arc<dyn ConnectionResolverHost>),
                presign: Some(Arc::new(PresignService(facade)) as Arc<dyn PresignHost>),
                ..HostServices::default()
            },
            None,
        )
        .await;

        // The types declared whole, a hook's component in the runner's store.
        let mut registrations = Vec::new();
        for file in described.connection_types {
            let component = match file.component {
                Some(name) => {
                    let wasm = std::fs::read(options.components.join(&name))
                        .with_context(|| format!("the hooks' component {name}"))?;
                    Some(runner.put(&wasm).await.to_string())
                }
                None => None,
            };
            registrations.push(runtara_connections::declared::Registration {
                declaration: file.declaration,
                component,
            });
        }
        runtara_connections::declared::register(registrations)
            .map_err(|error| anyhow!("the connection types declared whole: {error}"))?;

        // A type's hooks run on this runner, as the engine's run on its own.
        let hooks = Hooks(OnceLock::new());
        let _ = hooks.0.set(HookPlacement::new(runner.runner().clone()));

        Ok(Self {
            pool,
            sealed,
            compatibility,
            hooks: Arc::new(hooks),
            runner,
            components: options.components,
        })
    }

    /// Begins connecting `integration_id`, a type that takes OAuth: saves the
    /// connection with `parameters` (the app's client id and secret, sealed
    /// as they are entered, and the type's other fields), and gives the URL
    /// to send the browser to, coming back to `redirect_uri`.
    pub async fn begin_authorization(
        &self,
        integration_id: &str,
        title: &str,
        parameters: Value,
        redirect_uri: &str,
    ) -> Result<Authorization> {
        let connection_id = self.connect(integration_id, title, parameters).await?;
        let stored = self.parameters(&connection_id).await?;
        let request = authorization_request(integration_id, &stored, redirect_uri, None)
            .map_err(|error| anyhow!("the authorization URL: {error}"))?;
        Ok(Authorization {
            connection_id,
            integration_id: integration_id.to_owned(),
            // The provider's, or its stand-in's.
            url: self.sealed.stood_in(integration_id, &request.url),
            state: request.state,
            code_verifier: request.code_verifier,
            provider_redirect_uri: request.provider_redirect_uri,
        })
    }

    /// Finishes `authorization` with the provider's callback (its whole
    /// query): the code exchanged through seal, the type's hooks run on the
    /// runner, and the tokens, sealed, stored on the connection, which is
    /// then active. The account the type's hook found, if it names one.
    pub async fn finish_authorization(
        &self,
        authorization: &Authorization,
        callback: &HashMap<String, String>,
    ) -> Result<Option<String>> {
        let code = callback::code(callback, &authorization.state)?;
        let id = authorization.connection_id.as_str();
        let integration_id = authorization.integration_id.as_str();
        let stored = self.parameters(id).await?;
        let authorized = authorize(
            &self.sealed,
            &self.hooks,
            CodeGrant {
                tenant_id: TENANT,
                connection_id: id,
                integration_id,
                params: &stored,
                app: None,
                code,
                redirect_uri: &authorization.provider_redirect_uri,
                code_verifier: authorization.code_verifier.as_deref(),
                callback_params: callback,
                confirmed_later: false,
            },
        )
        .await
        .map_err(|error| anyhow!("the authorization: {error}"))?;

        // As the engine stores them: the tokens seal sealed as they came are
        // the connection's to hold, the rest sealed as it is entered.
        let mut updated = stored.clone();
        if let Some(fields) = updated.as_object_mut() {
            fields.extend(authorized.fields);
        }
        let mut held = stored.clone();
        for token in [
            runtara_connections::sealed::policy::ACCESS_TOKEN_FIELD,
            runtara_connections::sealed::policy::REFRESH_TOKEN_FIELD,
        ] {
            if runtara_connections::sealed::is_sealed(&updated[token]) {
                held[token] = updated[token].clone();
            }
        }
        let updated = self
            .sealed
            .seal_parameters(TENANT, id, integration_id, &updated, Some(&held))
            .await
            .map_err(|error| anyhow!("sealing the tokens: {error}"))?
            .unwrap_or(updated);
        ConnectionRepository::new(self.pool.clone())
            .update_parameters_and_status(id, TENANT, &updated, "ACTIVE")
            .await?;
        Ok(authorized.account.map(|account| account.display))
    }

    /// A connection's parameters as stored: its secrets sealed.
    pub async fn parameters(&self, connection_id: &str) -> Result<Value> {
        ConnectionRepository::new(self.pool.clone())
            .get_with_parameters(connection_id, TENANT)
            .await?
            .and_then(|connection| connection.connection_parameters)
            .ok_or_else(|| anyhow!("connection {connection_id} is not saved"))
    }

    /// Saves a connection of `integration_id` titled `title`, with
    /// `parameters` as a member enters them: its secrets sealed, as the
    /// engine seals them. Its id.
    pub async fn connect(
        &self,
        integration_id: &str,
        title: &str,
        parameters: Value,
    ) -> Result<String> {
        let request = serde_json::from_value(json!({
            "title": title,
            "integrationId": integration_id,
            "connectionParameters": parameters,
        }))?;
        ConnectionService::new(
            Arc::new(ConnectionRepository::new(self.pool.clone())),
            self.compatibility.clone(),
            self.sealed.clone(),
        )
        .create_connection_entering(request, TENANT)
        .await
        .map_err(|error| anyhow!("the connection is not saved: {error:?}"))
    }

    /// The connections saved: id, title and type.
    pub async fn connections(&self) -> Result<Vec<(String, String, String)>> {
        Ok(sqlx::query_as(
            "SELECT id, COALESCE(title, ''), COALESCE(integration_id, '') \
             FROM connection_data_entity WHERE tenant_id = $1 ORDER BY created_at",
        )
        .bind(TENANT)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Runs `agent`'s `capability` with `input`, and the connection
    /// `connection` if one is named, on the runner.
    pub async fn call(
        &self,
        agent: &str,
        capability: &str,
        input: Value,
        connection: Option<&str>,
    ) -> Tested {
        let mut call = Call::new(agent, capability, input);
        if let Some(connection) = connection {
            call = call.with_connection(connection);
        }
        self.runner
            .test_capability(&self.components, TENANT, call)
            .await
    }
}

/// The seal key kept in `path`, made (random, readable by its owner only)
/// if there is none.
pub fn seal_key(path: &Path) -> Result<[u8; 32]> {
    if let Ok(bytes) = std::fs::read(path) {
        return bytes
            .try_into()
            .map_err(|_| anyhow!("{} is not a 32-byte key", path.display()));
    }
    let mut key = [0_u8; 32];
    getrandom::fill(&mut key).map_err(|error| anyhow!("no randomness: {error}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, key)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(key)
}

/// Parameters from `name=value` pairs, each value JSON if it parses as
/// JSON, text otherwise.
pub fn parameters<'a>(pairs: impl IntoIterator<Item = &'a str>) -> Result<Value> {
    let mut map = serde_json::Map::new();
    for pair in pairs {
        let (name, value) = pair
            .split_once('=')
            .ok_or_else(|| anyhow!("`{pair}` is not name=value"))?;
        let value = serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.into()));
        map.insert(name.to_owned(), value);
    }
    Ok(Value::Object(map))
}

/// Stand-ins from `type=url` pairs.
pub fn stand_ins<'a>(pairs: impl IntoIterator<Item = &'a str>) -> Result<BTreeMap<String, String>> {
    pairs
        .into_iter()
        .map(|pair| {
            let (id, url) = pair
                .split_once('=')
                .ok_or_else(|| anyhow!("`{pair}` is not type=url"))?;
            Ok((id.to_owned(), url.trim_end_matches('/').to_owned()))
        })
        .collect()
}

/// A stand-in's host, as seal's allowances name it.
mod url_host {
    pub struct Host {
        pub name: String,
        port: u16,
    }

    impl Host {
        pub fn is_loopback(&self) -> bool {
            self.name == "127.0.0.1" || self.name == "localhost"
        }
        pub fn with_port(&self) -> String {
            format!("{}:{}", self.name, self.port)
        }
    }

    pub fn of(base: &str) -> Option<Host> {
        let rest = base.split_once("://")?.1;
        let authority = rest.split('/').next()?;
        let (name, port) = match authority.rsplit_once(':') {
            Some((name, port)) => (name, port.parse().ok()?),
            None => (authority, if base.starts_with("https") { 443 } else { 80 }),
        };
        Some(Host {
            name: name.to_ascii_lowercase(),
            port,
        })
    }
}
