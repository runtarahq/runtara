//! `ComponentDispatcherService` — the host-facing API that
//! `AgentTestingService` calls into instead of dispatcher-image roundtrips.
//!
//! Loads `runtara_agent_*.wasm` + `runtara_agent_*.meta.json` pairs from a
//! directory at construction time, pre-instantiates each `.wasm`, and serves
//! the parsed `AgentInfo` directly to the server. The `.wasm` exports only
//! `invoke`; all metadata travels through the sidecar JSON.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use runtara_dsl::agent_meta::{AgentInfo, canonical_agent_id};
use serde::{Deserialize, Serialize};
use wasmtime::component::{ComponentNamedList, Lift, Lower, TypedFunc};
use wasmtime::{Engine, Store, UpdateDeadline};

use crate::bindings::exports::runtara::agent::capabilities::{ErrorInfo, Outcome};
use crate::engine::{EPOCH_TICK, EngineConfig, build_engine, spawn_epoch_ticker};
use crate::host_state::{
    CallContext, DEFAULT_GUEST_MEMORY_MAX_BYTES, DEFAULT_GUEST_TABLE_MAX_ELEMENTS, HostState,
    Termination,
};
use crate::registry::{LoadedAgent, build_linker, instantiate, load_agent_bytes};

/// Server-facing per-call request shape. Mirrors today's `TestAgentRequest`
/// in `runtara-server/src/api/dto/agent_testing.rs` so wiring is a near-pass-
/// through.
#[derive(Debug, Clone)]
pub struct TestCapabilityRequest {
    pub tenant_id: String,
    pub agent_id: String,
    pub capability_id: String,
    pub input: serde_json::Value,
    pub connection: Option<ResolvedConnection>,
}

/// A connection record resolved by the host before invoke. Mirrors today's
/// `ConnectionsFacade::get_connection` safe metadata; parameters stay empty.
#[derive(Debug, Clone)]
pub struct ResolvedConnection {
    pub connection_id: String,
    pub integration_id: String,
    pub connection_subtype: Option<String>,
    pub parameters: serde_json::Value,
    pub rate_limit_config: Option<serde_json::Value>,
}

/// Result shape returned to the server. Mirrors today's `TestResult` in
/// `runtara-server/src/api/dto/agent_testing.rs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResult {
    pub success: bool,
    pub output: Option<serde_json::Value>,
    pub error: Option<TestError>,
    pub execution_time_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestError {
    pub code: String,
    pub message: String,
    pub category: String,
    pub severity: String,
    pub retryable: bool,
}

/// Default wall-clock budget for a single `test_capability` invocation. The
/// operator-test surface is interactive; a capability that hasn't produced a
/// result in this long is wedged, not slow. Override with
/// `RUNTARA_TEST_CAPABILITY_TIMEOUT_SECS`.
const DEFAULT_TEST_CAPABILITY_TIMEOUT: Duration = Duration::from_secs(30);

fn parse_timeout(raw: Option<String>) -> Duration {
    raw.and_then(|v| v.parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_TEST_CAPABILITY_TIMEOUT)
}

fn parse_memory_max(raw: Option<String>) -> usize {
    raw.and_then(|v| v.parse::<usize>().ok())
        .filter(|b| *b > 0)
        .unwrap_or(DEFAULT_GUEST_MEMORY_MAX_BYTES)
}

pub struct ComponentDispatcherService {
    outbound_http: std::sync::OnceLock<Arc<dyn crate::OutboundHttpHost>>,
    database: std::sync::OnceLock<Arc<dyn crate::DatabaseHost>>,
    connection_resolver: std::sync::OnceLock<Arc<dyn crate::ConnectionResolverHost>>,
    engine: Arc<Engine>,
    presign: std::sync::OnceLock<Arc<dyn crate::PresignHost>>,
    /// The control service a test invocation of the control agent calls.
    control_host: std::sync::OnceLock<Arc<dyn crate::control_host::ControlHost>>,
    agents: HashMap<String, Arc<LoadedAgent>>,
    /// Snapshot of every loaded agent's metadata. Shared (`Arc`) so the
    /// server-side `AgentsService` + workflow validation paths can hold the
    /// same data without copying.
    catalog: Arc<runtara_dsl::agent_meta::AgentCatalog>,
    /// The connection types loaded agents declare in their `meta.json`, as
    /// `(agent id, declaration)`, sorted by agent id. The server registers
    /// them at boot (`runtara_connections::derived::register`).
    declared_connection_types: Vec<(
        String,
        runtara_dsl::derived_connection::DerivedConnectionType,
    )>,
    /// Per-call wall-clock budget for `test_capability`.
    test_timeout: Duration,
    /// Per-call guest linear-memory cap for `test_capability`, in bytes.
    memory_max_bytes: usize,
    /// The workflow API test calls are served (standalone launches), built
    /// from this dispatcher's services on first use, and its transport.
    workflow_api: std::sync::OnceLock<(
        Arc<crate::api_launches::ApiLaunches>,
        Arc<dyn crate::workflow_api::WorkflowApiTransport>,
    )>,
}

/// One agent discovered in a hierarchical `<ns>/<id>.wasm` + `<ns>/<id>.meta.json` directory.
#[derive(Debug, Clone)]
pub struct NamespaceAgentEntry {
    /// Dot-separated Lisp namespace derived from relative path (e.g. `common.utils`, `premium.shopify`, `my-agent`).
    pub namespace: String,
    /// Underlying canonical kebab component ID matching the `.wasm` WIT export (e.g. `utils`, `shopify`, `my-agent`).
    pub component_id: String,
    pub wasm_path: std::path::PathBuf,
    pub meta_path: std::path::PathBuf,
}

/// Recursively discover `<id>.wasm` + `<id>.meta.json` and `<ns>/<id>.wasm` + `<ns>/<id>.meta.json`
/// agent pairs across one or more directories (no `runtara_agent_` prefix required).
///
/// Later directories override earlier directories on the same namespace. Shared runtime
/// components (`runtara_workflow_*`, `runtara_api_*`) are automatically skipped.
pub fn discover_namespace_agents(dirs: &[&Path]) -> Result<Vec<NamespaceAgentEntry>> {
    let mut by_ns: std::collections::BTreeMap<String, NamespaceAgentEntry> =
        std::collections::BTreeMap::new();

    for dir in dirs {
        let mut dir_seen = std::collections::HashSet::new();
        collect_namespace_dir(dir, dir, &mut dir_seen, &mut by_ns)?;
    }

    Ok(by_ns.into_values().collect())
}

fn collect_namespace_dir(
    root: &Path,
    cur: &Path,
    dir_seen: &mut std::collections::HashSet<String>,
    out: &mut std::collections::BTreeMap<String, NamespaceAgentEntry>,
) -> Result<()> {
    let entries = std::fs::read_dir(cur)
        .with_context(|| format!("read agents directory {}", cur.display()))?;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_namespace_dir(root, &path, dir_seen, out)?;
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("wasm") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        // Skip shared workflow/runtime components if an operator points at a mixed build dir.
        if stem.starts_with("runtara_workflow_") || stem.starts_with("runtara_api_") {
            continue;
        }
        let leaf_raw = stem.strip_prefix("runtara_agent_").unwrap_or(stem);
        let component_id = canonical_agent_id(leaf_raw);

        let rel = path.strip_prefix(root).unwrap_or(&path);
        let mut segs: Vec<String> = rel
            .parent()
            .into_iter()
            .flat_map(|p| p.components())
            .filter_map(|c| match c {
                std::path::Component::Normal(os) => os.to_str().map(canonical_agent_id),
                _ => None,
            })
            .collect();
        segs.push(component_id.clone());
        let namespace = segs.join(".");

        if !dir_seen.insert(namespace.clone()) {
            anyhow::bail!(
                "duplicate agent namespace `{namespace}` inside directory {}",
                root.display()
            );
        }

        let meta_path = path.with_extension("meta.json");
        if !meta_path.exists() {
            anyhow::bail!(
                "agent `{namespace}`: missing sidecar metadata at {}",
                meta_path.display()
            );
        }

        out.insert(
            namespace.clone(),
            NamespaceAgentEntry {
                namespace,
                component_id,
                wasm_path: path,
                meta_path,
            },
        );
    }
    Ok(())
}

/// One agent to load: its canonical id (or namespace), `.wasm` bytes and `.meta.json` bytes.
struct AgentSource {
    id: String,
    component_id: Option<String>,
    wasm: Vec<u8>,
    meta: Vec<u8>,
}

/// A test call's standalone launch, released when dropped.
struct TestLaunch {
    launches: Arc<crate::api_launches::ApiLaunches>,
    launch_id: String,
}

impl Drop for TestLaunch {
    fn drop(&mut self) {
        self.launches.release(&self.launch_id);
    }
}

/// What one agent's `.meta.json` says: the agent, keyed on `agent_id`, and
/// the connection types it declares.
fn agent_metadata(
    agent_id: &str,
    component_id: Option<&str>,
    meta_bytes: &[u8],
) -> Result<(
    AgentInfo,
    Vec<(
        String,
        runtara_dsl::derived_connection::DerivedConnectionType,
    )>,
)> {
    let mut info: AgentInfo = serde_json::from_slice(meta_bytes)
        .with_context(|| format!("agent `{agent_id}`: failed to parse sidecar metadata"))?;
    let meta_canonical = canonical_agent_id(&info.id);
    let matches_id =
        meta_canonical == agent_id || component_id.is_some_and(|cid| meta_canonical == cid);
    if !matches_id {
        anyhow::bail!(
            "agent id mismatch: filename stem is `{agent_id}` but meta.id is `{}`",
            info.id
        );
    }
    info.id = agent_id.to_owned();
    let extensions =
        runtara_dsl::derived_connection::AgentMetaExtensions::from_meta_json(meta_bytes)
            .with_context(|| {
                format!("agent `{agent_id}`: failed to parse declared connection types")
            })?;
    let declared = extensions
        .connection_types
        .into_iter()
        .map(|declared| (agent_id.to_owned(), declared))
        .collect();
    Ok((info, declared))
}

/// What a bundle's agents say of themselves, without the agents.
pub struct AgentMetadata {
    /// The agents, as [`ComponentDispatcherService::catalog`] has them.
    pub catalog: Arc<runtara_dsl::agent_meta::AgentCatalog>,
    /// The connection types they declare, as
    /// [`ComponentDispatcherService::declared_connection_types`] has them.
    pub declared_connection_types: Vec<(
        String,
        runtara_dsl::derived_connection::DerivedConnectionType,
    )>,
}

/// Reads what the agents in `component_dir` say of themselves from their
/// `runtara_agent_*.meta.json` files alone. No component is read or loaded:
/// this is for a process that describes agents and runs none.
pub fn metadata_from_dir(component_dir: &Path) -> Result<AgentMetadata> {
    let mut agents = Vec::new();
    let mut declared_connection_types = Vec::new();
    let entries = std::fs::read_dir(component_dir)
        .with_context(|| format!("read component directory {}", component_dir.display()))?;
    for entry in entries {
        let path = entry?.path();
        let Some(stem_id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".meta.json"))
            .and_then(|stem| stem.strip_prefix("runtara_agent_"))
        else {
            continue;
        };
        let agent_id = canonical_agent_id(stem_id);
        let meta = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let (info, declared) = agent_metadata(&agent_id, None, &meta)?;
        agents.push(info);
        declared_connection_types.extend(declared);
    }
    agents.sort_by(|a, b| a.id.cmp(&b.id));
    declared_connection_types.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(AgentMetadata {
        catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(agents)),
        declared_connection_types,
    })
}

/// Reads what the agents in `index` say of themselves from their manifests in
/// `store` alone. Neither the `.wasm` blobs nor Wasmtime are touched: this is
/// for a server that runs workflows and agent tests on remote executors.
pub async fn metadata_from_release(
    store: &dyn runtara_artifact_store::ArtifactStore,
    index: &runtara_artifact_store::release::ReleaseIndex,
) -> Result<AgentMetadata> {
    let mut agents = Vec::with_capacity(index.agents.len());
    let mut declared_connection_types = Vec::new();
    for entry in &index.agents {
        let manifest = store
            .get_manifest(&entry.manifest)
            .await
            .with_context(|| {
                format!(
                    "read manifest for agent `{}` of release {}",
                    entry.id, index.release
                )
            })?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "agent `{}` of release {}: no manifest at {}",
                    entry.id,
                    index.release,
                    entry.manifest
                )
            })?;
        anyhow::ensure!(
            manifest.content == entry.content,
            "agent `{}` of release {}: manifest names {} but release pinned {}",
            entry.id,
            index.release,
            manifest.content,
            entry.content
        );
        let agent_id = canonical_agent_id(&entry.id);
        let (info, declared) = agent_metadata(&agent_id, None, manifest.metadata_bytes())?;
        agents.push(info);
        declared_connection_types.extend(declared);
    }
    agents.sort_by(|a, b| a.id.cmp(&b.id));
    declared_connection_types.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(AgentMetadata {
        catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(agents)),
        declared_connection_types,
    })
}

impl ComponentDispatcherService {
    pub fn set_outbound_http(&self, service: Arc<dyn crate::OutboundHttpHost>) -> Result<()> {
        self.outbound_http
            .set(service)
            .map_err(|_| anyhow::anyhow!("outbound HTTP service already configured"))
    }

    pub fn set_database(&self, database: Arc<dyn crate::DatabaseHost>) -> anyhow::Result<()> {
        self.database
            .set(database)
            .map_err(|_| anyhow::anyhow!("database service already configured"))
    }

    pub fn set_connection_resolver(
        &self,
        resolver: Arc<dyn crate::ConnectionResolverHost>,
    ) -> Result<()> {
        self.connection_resolver
            .set(resolver)
            .map_err(|_| anyhow::anyhow!("connection resolver already configured"))
    }

    /// Build the service from a directory of `runtara_agent_*.wasm` files,
    /// each accompanied by a sibling `runtara_agent_*.meta.json`. The filename
    /// stem after the `runtara_agent_` prefix becomes the agent id (e.g.
    /// `runtara_agent_crypto.wasm` → agent id `crypto`).
    ///
    /// A missing `.meta.json` is a hard error — the `.wasm` is unusable to the
    /// server without metadata. Mismatched ids (filename stem vs.
    /// `meta.id`) are also rejected so registration can't silently misroute.
    pub async fn from_dir(component_dir: &Path) -> Result<Self> {
        let mut sources = Vec::new();
        let entries = std::fs::read_dir(component_dir)
            .with_context(|| format!("read component directory {}", component_dir.display()))?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("wasm") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(stem_id) = stem.strip_prefix("runtara_agent_") else {
                continue;
            };
            // cargo-component drops the .wasm filename in snake_case (it
            // converts hyphens in the crate name to underscores). The
            // canonical agent id everywhere else — `meta.json`,
            // `AgentsService`, workflow DSL refs — is kebab. Convert here so
            // both halves of the bundle agree on the id format.
            let agent_id = canonical_agent_id(stem_id);

            let meta_path = path.with_extension("meta.json");
            let meta = std::fs::read(&meta_path).with_context(|| {
                format!(
                    "agent `{agent_id}`: missing sidecar metadata at {}",
                    meta_path.display()
                )
            })?;
            sources.push(AgentSource {
                id: agent_id,
                component_id: None,
                wasm: std::fs::read(&path)?,
                meta,
            });
        }
        Self::from_sources(sources)
    }

    /// Build the service from one or more hierarchical agent directories containing
    /// `<id>.wasm` + `<id>.meta.json` or `<ns>/<id>.wasm` + `<ns>/<id>.meta.json`
    /// pairs (e.g. `common/utils.wasm` → namespace `common.utils`, `premium/crypto.wasm`
    /// → namespace `premium.crypto`).
    pub async fn from_namespace_dirs(dirs: &[&Path]) -> Result<Self> {
        let entries = discover_namespace_agents(dirs)?;
        let mut sources = Vec::with_capacity(entries.len());
        for entry in entries {
            let wasm = std::fs::read(&entry.wasm_path)
                .with_context(|| format!("read {}", entry.wasm_path.display()))?;
            let meta = std::fs::read(&entry.meta_path)
                .with_context(|| format!("read {}", entry.meta_path.display()))?;
            sources.push(AgentSource {
                id: entry.namespace,
                component_id: Some(entry.component_id),
                wasm,
                meta,
            });
        }
        Self::from_sources(sources)
    }

    /// Build the service from a release in the artifact store: each agent's
    /// record holds its `.wasm` digest and its `.meta.json`, so the two are
    /// loaded together or not at all.
    pub async fn from_release(
        store: &dyn runtara_artifact_store::ArtifactStore,
        index: &runtara_artifact_store::release::ReleaseIndex,
    ) -> Result<Self> {
        let mut sources = Vec::with_capacity(index.agents.len());
        for entry in &index.agents {
            let component = runtara_artifact_store::release::read(store, entry)
                .await
                .with_context(|| format!("agent `{}` of release {}", entry.id, index.release))?;
            sources.push(AgentSource {
                id: canonical_agent_id(&component.id),
                component_id: None,
                meta: component.manifest.metadata_bytes().to_vec(),
                wasm: component.wasm,
            });
        }
        Self::from_sources(sources)
    }

    fn from_sources(sources: Vec<AgentSource>) -> Result<Self> {
        let engine = build_engine(&EngineConfig::default())?;
        // Drive the epoch clock for this engine so the per-call deadlines set in
        // `test_capability` can actually fire — without a ticker the epoch never
        // advances and an unbounded guest would run forever.
        spawn_epoch_ticker(Arc::clone(&engine));
        let linker = build_linker(&engine)?;

        let mut agents = HashMap::new();
        let mut agent_info: HashMap<String, AgentInfo> = HashMap::new();
        let mut declared_connection_types = Vec::new();

        for AgentSource {
            id: agent_id,
            component_id,
            wasm: bytes,
            meta: meta_bytes,
        } in sources
        {
            let (info, declared) = agent_metadata(&agent_id, component_id.as_deref(), &meta_bytes)?;
            declared_connection_types.extend(declared);

            let loaded = load_agent_bytes(&engine, &linker, &bytes, &agent_id)?;

            agent_info.insert(agent_id.clone(), info);
            agents.insert(agent_id, loaded);
        }

        // Linker is consumed by `linker.instantiate_pre`; after every agent
        // is pre-instantiated we drop it — InstancePre carries everything we
        // need for repeated per-call instantiation.
        drop(linker);

        // Build the public catalog from the parsed `AgentInfo`s. Sorted by
        // id so API output + tests are deterministic.
        let mut by_id: Vec<(String, AgentInfo)> = agent_info.into_iter().collect();
        by_id.sort_by(|a, b| a.0.cmp(&b.0));
        let catalog = Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
            by_id.into_iter().map(|(_, v)| v).collect(),
        ));
        declared_connection_types.sort_by(|a, b| a.0.cmp(&b.0));

        Ok(Self {
            presign: std::sync::OnceLock::new(),
            control_host: std::sync::OnceLock::new(),
            outbound_http: std::sync::OnceLock::new(),
            database: std::sync::OnceLock::new(),
            connection_resolver: std::sync::OnceLock::new(),
            engine,
            agents,
            catalog,
            declared_connection_types,
            test_timeout: parse_timeout(std::env::var("RUNTARA_TEST_CAPABILITY_TIMEOUT_SECS").ok()),
            memory_max_bytes: parse_memory_max(
                std::env::var("RUNTARA_TEST_CAPABILITY_MEMORY_MAX_BYTES").ok(),
            ),
            workflow_api: std::sync::OnceLock::new(),
        })
    }

    /// The workflow API test calls are served, built from this dispatcher's
    /// services on first use (so after they are configured).
    fn workflow_api(
        &self,
    ) -> &(
        Arc<crate::api_launches::ApiLaunches>,
        Arc<dyn crate::workflow_api::WorkflowApiTransport>,
    ) {
        self.workflow_api.get_or_init(|| {
            let launches = crate::api_launches::ApiLaunches::default();
            // Each is set once on a fresh value, so none can fail.
            if let Some(service) = self.outbound_http.get() {
                let _ = launches.set_outbound_http(Arc::clone(service));
            }
            if let Some(database) = self.database.get() {
                let _ = launches.set_database(Arc::clone(database));
            }
            if let Some(resolver) = self.connection_resolver.get() {
                let _ = launches.set_connection_resolver(Arc::clone(resolver));
            }
            if let Some(host) = self.control_host.get() {
                let _ = launches.set_control_host(Arc::clone(host));
            }
            if let Some(host) = self.presign.get() {
                let _ = launches.set_presign_host(Arc::clone(host));
            }
            let launches = Arc::new(launches);
            let transport = launches.transport();
            (launches, transport)
        })
    }

    /// Whether the dispatcher knows about an agent. Used by the server-side
    /// routing decision: components-mode for known agents, legacy fallback
    /// for the rest. Matched canonically, so legacy snake_case or mixed-case
    /// ids resolve to the same agent.
    pub fn has_agent(&self, agent_id: &str) -> bool {
        self.agents.contains_key(&canonical_agent_id(agent_id))
    }

    /// Configure the host-side presign service for storage agent test calls.
    pub fn set_presign_host(&self, host: Arc<dyn crate::PresignHost>) -> Result<()> {
        self.presign
            .set(host)
            .map_err(|_| anyhow::anyhow!("presign host already configured"))
    }

    /// The control service test invocations of the control agent call.
    /// Without one, they are `denied`.
    pub fn set_control_host(&self, host: Arc<dyn crate::control_host::ControlHost>) -> Result<()> {
        self.control_host
            .set(host)
            .map_err(|_| anyhow::anyhow!("control host already configured"))
    }

    /// All loaded agent ids.
    pub fn agent_ids(&self) -> impl Iterator<Item = &str> {
        self.agents.keys().map(String::as_str)
    }

    /// Full metadata for one agent (parsed from its sidecar `meta.json`).
    pub fn agent_info_of(&self, agent_id: &str) -> Option<&AgentInfo> {
        self.catalog.agent(agent_id)
    }

    /// The shared agent catalog. Server-side validators + the
    /// `AgentsService` consume this instead of `runtara_agents::registry`
    /// so the runtime, not compile-time, is the source of truth.
    pub fn catalog(&self) -> Arc<runtara_dsl::agent_meta::AgentCatalog> {
        Arc::clone(&self.catalog)
    }

    /// The connection types the loaded agents declare, as
    /// `(agent id, declaration)`, for `runtara_connections::derived::register`.
    pub fn declared_connection_types(
        &self,
    ) -> &[(
        String,
        runtara_dsl::derived_connection::DerivedConnectionType,
    )] {
        &self.declared_connection_types
    }

    /// Call one capability of an agent in a store of its own, for `req`'s
    /// tenant, and say how the call ended. The agent reaches its connection
    /// over a standalone launch of that tenant: it is served connections and
    /// outbound HTTP, and nothing that needs a run.
    pub async fn invoke_agent(
        &self,
        req: &TestCapabilityRequest,
        timeout: Duration,
    ) -> Result<AgentInvocation> {
        let agent = self
            .agents
            .get(&canonical_agent_id(&req.agent_id))
            .with_context(|| format!("unknown agent `{}`", req.agent_id))?;

        // Inject the connection id into the input under `_connection` — the
        // single connection channel now that `invoke` has no out-of-band
        // connection argument. Id-only, exactly like the composed-workflow
        // path (stdlib `agent-connection-input`): a connection is an opaque id,
        // and the outbound service resolves credentials by (id, tenant), so nothing secret
        // rides the input. This also retires the old secret-materialization
        // here (`parameters` used to carry the real connection params).
        let mut input_value = req.input.clone();
        if let Some(c) = req.connection.as_ref()
            && let serde_json::Value::Object(ref mut obj) = input_value
        {
            obj.insert(
                "connection_id".into(),
                serde_json::Value::String(c.connection_id.clone()),
            );
            obj.insert(
                "_connection".into(),
                serde_json::json!({
                    "connection_id": c.connection_id,
                    "integration_id": "",
                    "parameters": {}
                }),
            );
        }
        let input_bytes = serde_json::to_vec(&input_value)?;

        let ctx = Arc::new(CallContext::for_test(&req.tenant_id));
        // Capture the same active deadline that protects the component call.
        // The outbound service uses it as an absolute upper bound, so a guest cannot start
        // a fresh 120-second HTTP timeout immediately before this interactive
        // invocation's shorter watchdog expires.
        let deadline = tokio::time::Instant::now() + timeout;
        let mut state = HostState::new(ctx).with_http_deadline(deadline);
        // An agent on the guest SDK reaches its connections over a standalone
        // launch of the call's tenant on the workflow API.
        let _launch = {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let (launches, transport) = self.workflow_api();
            let binding = runtara_workflow_api::Binding {
                tenant_id: req.tenant_id.clone(),
                instance_id: String::new(),
                launch_id: format!(
                    "agent-test-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ),
                root_lease_epoch: 0,
            };
            launches
                .begin_standalone_with_alarm(
                    binding.clone(),
                    // Only the control agent acts for the tenant (with no calling run).
                    if canonical_agent_id(&req.agent_id)
                        == runtara_dsl::agent_meta::CONTROL_AGENT_ID
                    {
                        crate::api_launches::StandaloneControl::Tenant
                    } else {
                        crate::api_launches::StandaloneControl::Denied
                    },
                    // The call's own cleanup alarm, which its guards watch.
                    Some(state.cleanup_alarm.clone()),
                )
                .map_err(|error| anyhow::anyhow!(error))?;
            let launch = TestLaunch {
                launches: Arc::clone(launches),
                launch_id: binding.launch_id.clone(),
            };
            state.api_hooks = crate::workflow_api::WorkflowApiHooks::for_run(
                Some(Arc::clone(transport)),
                Some(Arc::new(move || Some(binding.clone()))),
            );
            launch
        };
        state.set_limits(self.memory_max_bytes, DEFAULT_GUEST_TABLE_MAX_ELEMENTS);
        let (mut store, instance) = instantiate(&self.engine, &agent.pre, state).await?;

        // Dynamic dispatch: look up the agent's capabilities interface by the
        // name we cached at load time (`runtara:agent-<id>/capabilities@…` for
        // per-agent WIT, `runtara:agent/capabilities@…` for the legacy
        // shared-WIT layout), then resolve `invoke` inside it and call with
        // the canonical signature.
        let iface_idx = instance
            .get_export_index(&mut store, None, &agent.capabilities_iface)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "agent `{}` instance is missing the `{}` interface export",
                    req.agent_id,
                    agent.capabilities_iface
                )
            })?;
        let invoke_idx = instance
            .get_export_index(&mut store, Some(&iface_idx), "invoke")
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "agent `{}` `{}` interface has no `invoke` export",
                    req.agent_id,
                    agent.capabilities_iface
                )
            })?;
        type InvokeFunc =
            wasmtime::component::TypedFunc<(String, Vec<u8>), (Result<Outcome, ErrorInfo>,)>;
        let invoke: InvokeFunc = instance.get_typed_func(&mut store, invoke_idx)?;

        let started = Instant::now();
        let outcome = call_with_guards(
            &mut store,
            timeout,
            invoke,
            (req.capability_id.clone(), input_bytes),
        )
        .await;
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

        let (result,) = match outcome {
            GuardOutcome::Returned(ret) => ret,
            GuardOutcome::TimedOut => {
                return Ok(AgentInvocation {
                    ended: AgentEnded::TimedOut,
                    elapsed_ms,
                });
            }
            GuardOutcome::Trapped(trap) => {
                // A guest that blew the memory cap traps on the failed grow; the
                // limiter flags it so we can surface a clean error instead of an
                // opaque wasm trap. Any other trap is a genuine guest fault and
                // propagates as before (the server maps it to an ExecutionError).
                if store.data().limiter.denied_memory_grow {
                    return Ok(AgentInvocation {
                        ended: AgentEnded::OutOfMemory {
                            max_memory_bytes: store.data().limiter.max_memory_bytes,
                        },
                        elapsed_ms,
                    });
                }
                return Err(trap);
            }
        };
        Ok(AgentInvocation {
            ended: match result {
                Ok(Outcome::Completed(bytes)) => AgentEnded::Completed(bytes),
                Ok(Outcome::Suspended(_)) => AgentEnded::Suspended,
                Err(error) => AgentEnded::Failed(error),
            },
            elapsed_ms,
        })
    }

    /// Execute one capability and return a `TestResult` shaped for the
    /// server's existing `TestResult` DTO.
    pub async fn test_capability(&self, req: TestCapabilityRequest) -> Result<TestResult> {
        let invocation = self.invoke_agent(&req, self.test_timeout).await?;
        let elapsed_ms = invocation.elapsed_ms;
        // A test call cannot park: a suspension outside a workflow is an error.
        let result = match invocation.ended {
            AgentEnded::Completed(out_bytes) => Ok(out_bytes),
            AgentEnded::Suspended => Err(unexpected_suspend(&req.capability_id)),
            AgentEnded::Failed(error) => Err(error),
            AgentEnded::TimedOut => return Ok(timeout_result(elapsed_ms, self.test_timeout)),
            AgentEnded::OutOfMemory { max_memory_bytes } => {
                return Ok(memory_limit_result(elapsed_ms, max_memory_bytes));
            }
        };
        Ok(match result {
            Ok(out_bytes) => TestResult {
                success: true,
                output: serde_json::from_slice(&out_bytes).ok(),
                error: None,
                execution_time_ms: elapsed_ms,
            },
            Err(e) => TestResult {
                success: false,
                output: None,
                error: Some(TestError {
                    code: e.code,
                    message: e.message,
                    category: e.category,
                    severity: e.severity,
                    retryable: e.retryable,
                }),
                execution_time_ms: elapsed_ms,
            },
        })
    }
}

/// How a call of an agent's capability ended ([`ComponentDispatcherService::invoke_agent`]).
#[derive(Debug)]
pub struct AgentInvocation {
    pub ended: AgentEnded,
    pub elapsed_ms: f64,
}

#[derive(Debug)]
pub enum AgentEnded {
    /// The capability's output, as the JSON bytes the agent gave.
    Completed(Vec<u8>),
    /// The agent asked to be parked, which a call outside a run cannot do.
    Suspended,
    Failed(ErrorInfo),
    TimedOut,
    /// The agent grew past its memory limit.
    OutOfMemory {
        max_memory_bytes: usize,
    },
}

/// Outcome of a host-guarded guest call (see [`call_with_guards`]).
pub(crate) enum GuardOutcome<R> {
    /// The guest returned without trapping. Carries the typed return; a
    /// guest-level error lives inside `R`, not here.
    Returned(R),
    /// The guest trapped. Distinguish a memory-cap OOM from a genuine fault via
    /// `store.data().limiter.denied_memory_grow` after this returns.
    Trapped(anyhow::Error),
    /// The per-call wall-clock budget elapsed and the call was interrupted —
    /// either a pure-wasm loop caught by the epoch ring, or a guest parked in a
    /// host call caught by the watchdog ring.
    TimedOut,
}

/// Run one typed guest call under two interruption rings, mirroring the runtime
/// path in `workflow.rs`:
/// - an epoch deadline callback that interrupts a pure-wasm loop at the next
///   guest branch point once `timeout` elapses, and
/// - a watchdog `select!` that drops the in-flight future when the guest is
///   parked in a host call (where the epoch callback can't fire) past budget.
///
/// The engine behind `store` must have epoch interruption enabled and an epoch
/// ticker running (both hold for the dispatcher engine). `store` is left
/// readable afterward so the caller can inspect e.g. `limiter.denied_memory_grow`.
pub(crate) async fn call_with_guards<P, R>(
    store: &mut Store<HostState>,
    timeout: Duration,
    func: TypedFunc<P, R>,
    params: P,
) -> GuardOutcome<R>
where
    P: ComponentNamedList + Lower,
    R: ComponentNamedList + Lift + 'static,
{
    let started = Instant::now();

    // Epoch ring: fires at guest branch points every EPOCH_TICK; interrupts
    // once the wall-clock budget is spent, otherwise re-arms for one more tick.
    store.epoch_deadline_callback(move |mut ctx| {
        if ctx.data().cleanup_alarm.expired() {
            return Err(wasmtime::Error::new(
                crate::cleanup_alarm::CleanupGraceExpired,
            ));
        }
        if started.elapsed() >= timeout {
            ctx.data_mut().termination = Some(Termination::Timeout);
            return Ok(UpdateDeadline::Interrupt);
        }
        Ok(UpdateDeadline::Yield(1))
    });
    store.set_epoch_deadline(1);

    // Watchdog ring: catches a guest blocked inside a host call, where the epoch
    // callback can't fire. Cancellation = dropping the in-flight future. Scoped
    // so the `&mut store` reborrow is released before we read the store back.
    let cleanup_alarm = store.data().cleanup_alarm.clone();
    let outcome = {
        let call = func.call_async(&mut *store, params);
        tokio::pin!(call);
        let watchdog = async {
            loop {
                tokio::time::sleep(EPOCH_TICK).await;
                if started.elapsed() >= timeout {
                    return;
                }
            }
        };
        tokio::select! {
            result = &mut call => match result {
                Ok(ret) => GuardOutcome::Returned(ret),
                Err(trap) => GuardOutcome::Trapped(trap.into()),
            },
            _ = watchdog => GuardOutcome::TimedOut,
            _ = cleanup_alarm.wait() => GuardOutcome::Trapped(anyhow::Error::new(crate::cleanup_alarm::CleanupGraceExpired)),
        }
    };

    if cleanup_alarm.expired() {
        return GuardOutcome::Trapped(anyhow::Error::new(
            crate::cleanup_alarm::CleanupGraceExpired,
        ));
    }
    // A pure-wasm loop trips the epoch ring instead: the call returns
    // Err(trap) with our Timeout marker set. Reclassify that as TimedOut so the
    // caller doesn't mistake it for a genuine guest fault.
    if matches!(outcome, GuardOutcome::Trapped(_))
        && store.data().termination == Some(Termination::Timeout)
    {
        return GuardOutcome::TimedOut;
    }
    outcome
}

/// Structured result for a capability that blew the wall-clock budget.
fn timeout_result(elapsed_ms: f64, timeout: Duration) -> TestResult {
    TestResult {
        success: false,
        output: None,
        error: Some(TestError {
            code: "EXECUTION_TIMEOUT".into(),
            message: format!("capability did not complete within {timeout:?} and was interrupted"),
            category: "transient".into(),
            severity: "error".into(),
            retryable: false,
        }),
        execution_time_ms: elapsed_ms,
    }
}

/// Structured result for a capability that exceeded the guest memory cap.
fn memory_limit_result(elapsed_ms: f64, max_bytes: usize) -> TestResult {
    TestResult {
        success: false,
        output: None,
        error: Some(TestError {
            code: "MEMORY_LIMIT_EXCEEDED".into(),
            message: format!(
                "capability exceeded the {max_bytes}-byte guest memory limit and was terminated"
            ),
            category: "permanent".into(),
            severity: "error".into(),
            retryable: false,
        }),
        execution_time_ms: elapsed_ms,
    }
}

/// The error for a capability that returned `suspended` where nothing can park
/// it: a direct or test invocation outside a workflow.
pub(crate) fn unexpected_suspend(capability: &str) -> ErrorInfo {
    ErrorInfo {
        code: runtara_agent_suspension::AGENT_UNEXPECTED_SUSPEND.into(),
        message: format!("capability `{capability}` suspended outside a workflow step"),
        category: "permanent".into(),
        severity: "error".into(),
        retryable: false,
        retry_after_ms: None,
        attributes: None,
        details: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;
    use wasmtime::component::Component;

    /// A process that describes agents reads what the dispatcher would have
    /// read, without a component beside any description.
    #[test]
    fn descriptions_are_read_without_their_components() {
        let dir = tempfile::tempdir().unwrap();
        let describe = |file: &str, id: &str| {
            let meta = serde_json::json!({
                "id": id,
                "name": id,
                "description": "test",
                "hasSideEffects": false,
                "supportsConnections": false,
                "integrationIds": [],
                "capabilities": [],
            });
            std::fs::write(dir.path().join(file), meta.to_string()).unwrap();
        };
        // A file is named in snake case and its agent in either.
        describe("runtara_agent_object_model.meta.json", "object_model");
        describe("runtara_agent_crypto.meta.json", "crypto");
        std::fs::write(dir.path().join("runtara_workflow_stdlib.wasm"), b"").unwrap();
        std::fs::write(dir.path().join("notes.json"), b"{}").unwrap();

        let described = metadata_from_dir(dir.path()).unwrap();
        let ids: Vec<&str> = described
            .catalog
            .agents()
            .iter()
            .map(|agent| agent.id.as_str())
            .collect();
        assert_eq!(ids, ["crypto", "object-model"]);
        assert!(described.declared_connection_types.is_empty());

        // A description that names another agent than its file is refused, as
        // it is when the agent is loaded.
        describe("runtara_agent_http.meta.json", "crypto");
        let error = metadata_from_dir(dir.path()).err().unwrap().to_string();
        assert!(error.contains("agent id mismatch"), "{error}");
    }

    /// One engine with a ticker running, shared across the guard tests so we
    /// don't leak a ticker thread per test. The epoch ring only fires when the
    /// engine's epoch actually advances, which is exactly what the ticker does.
    fn guarded_engine() -> Arc<Engine> {
        static ENGINE: OnceLock<Arc<Engine>> = OnceLock::new();
        ENGINE
            .get_or_init(|| {
                let engine = build_engine(&EngineConfig::default()).expect("build engine");
                spawn_epoch_ticker(Arc::clone(&engine));
                engine
            })
            .clone()
    }

    fn test_ctx() -> Arc<CallContext> {
        Arc::new(CallContext::for_test("tenant-test"))
    }

    /// Instantiate a minimal WAT component that exports a no-arg `run` func and
    /// return the store plus a typed handle to `run`. Goes through the real
    /// `instantiate` so the resource limiter is installed exactly as in
    /// production.
    async fn instantiate_run(
        engine: &Arc<Engine>,
        wat: &str,
    ) -> (Store<HostState>, TypedFunc<(), ()>) {
        let linker = build_linker(engine).expect("linker");
        let component = Component::new(engine, wat).expect("compile wat component");
        let pre = linker.instantiate_pre(&component).expect("instantiate_pre");
        let (mut store, instance) = instantiate(engine, &pre, HostState::new(test_ctx()))
            .await
            .expect("instantiate");
        let idx = instance
            .get_export_index(&mut store, None, "run")
            .expect("run export");
        let func = instance
            .get_typed_func::<(), ()>(&mut store, idx)
            .expect("typed run");
        (store, func)
    }

    /// Smallest component exporting `run`; returns immediately.
    const RETURNS_IMMEDIATELY: &str = r#"
        (component
            (core module $m (func (export "run")))
            (core instance $i (instantiate $m))
            (func (export "run") (canon lift (core func $i "run")))
        )
    "#;

    /// Same shape, but `run` spins forever — the only way out is the guard.
    const BUSY_LOOP: &str = r#"
        (component
            (core module $m
                (func (export "run") (loop $spin (br $spin))))
            (core instance $i (instantiate $m))
            (func (export "run") (canon lift (core func $i "run")))
        )
    "#;

    #[tokio::test(flavor = "multi_thread")]
    async fn call_with_guards_returns_for_a_fast_call() {
        let engine = guarded_engine();
        let (mut store, func) = instantiate_run(&engine, RETURNS_IMMEDIATELY).await;
        let outcome = call_with_guards(&mut store, Duration::from_secs(5), func, ()).await;
        assert!(
            matches!(outcome, GuardOutcome::Returned(())),
            "a fast call should return, not time out or trap"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn call_with_guards_interrupts_a_runaway_loop() {
        let engine = guarded_engine();
        let (mut store, func) = instantiate_run(&engine, BUSY_LOOP).await;
        let started = Instant::now();
        let outcome = call_with_guards(&mut store, Duration::from_millis(300), func, ()).await;
        assert!(
            matches!(outcome, GuardOutcome::TimedOut),
            "a runaway guest must be interrupted, not run forever"
        );
        // Without the epoch ring this call never returns; bound the wall clock
        // generously to keep the test robust under load while still failing a
        // genuine regression (the loop would otherwise hang the suite).
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "runaway loop was not bounded promptly: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn parse_timeout_uses_default_when_absent_or_invalid() {
        assert_eq!(parse_timeout(None), DEFAULT_TEST_CAPABILITY_TIMEOUT);
        assert_eq!(
            parse_timeout(Some("0".into())),
            DEFAULT_TEST_CAPABILITY_TIMEOUT
        );
        assert_eq!(
            parse_timeout(Some("abc".into())),
            DEFAULT_TEST_CAPABILITY_TIMEOUT
        );
        assert_eq!(parse_timeout(Some("5".into())), Duration::from_secs(5));
    }

    #[test]
    fn parse_memory_max_uses_default_when_absent_or_invalid() {
        assert_eq!(parse_memory_max(None), DEFAULT_GUEST_MEMORY_MAX_BYTES);
        assert_eq!(
            parse_memory_max(Some("0".into())),
            DEFAULT_GUEST_MEMORY_MAX_BYTES
        );
        assert_eq!(
            parse_memory_max(Some("nope".into())),
            DEFAULT_GUEST_MEMORY_MAX_BYTES
        );
        assert_eq!(parse_memory_max(Some("4096".into())), 4096);
    }
}
