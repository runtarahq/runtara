//! Valkey-backed (with clean in-memory fallback) live SSE event bus, 5-minute
//! replay buffer, 60-second client grace retention, and monotonic per-tenant
//! `Live-Cursor` sequence counter.
//!
//! Blocking Valkey `SUBSCRIBE` (or `PSUBSCRIBE`) always runs on an independent
//! RESP3 connection opened via [`crate::valkey::open_resp3_client`]
//! (`get_multiplexed_async_connection_with_config` with a push sender), never
//! on [`crate::valkey::SHARED_MANAGER`].
//!
//! A process subscribes to the live channels of the tenants it serves, each by
//! name (`{tenant}:live:events`), so a Valkey user may be allowed exactly those
//! channels: a platform serving tenants from several processes keeps each
//! process to its own tenants' events. Given no tenants, it subscribes to every
//! tenant's (`PSUBSCRIBE *:live:events`).

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use dashmap::DashMap;
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{RwLock, broadcast, oneshot};
use uuid::Uuid;

use crate::api::dto::executions::RunSummary;
use crate::api::dto::live::TopicsResponse;
use crate::api::dto::onboarding::AiToolState;
use crate::api::dto::spaces::{ConnectionSummary, Rollup, Scope, Space, WorkflowSummary};
use crate::api::dto::triggers::PendingStart;
use crate::api::services::workflow_runtime::{DecisionAssigneeDto, DecisionDto};
use crate::middleware::live_cursor::format_cursor;
use crate::shutdown::ShutdownSignal;

/// 5-minute replay retention window in milliseconds.
pub const REPLAY_KEEP_MS: i64 = 5 * 60 * 1000;
/// 60-second client topic grace retention window after disconnect.
pub const CLIENT_GRACE_MS: i64 = 60 * 1000;
/// Replay key TTL in Valkey (slightly above 5 minutes so boundary pruning uses `time_ms`).
const REPLAY_TTL_SECS: i64 = 360;
/// Grace key TTL in Valkey after disconnect.
const CLIENT_GRACE_TTL_SECS: i64 = 65;
/// TTL for cached Valkey subscriber-presence checks per tenant.
const SUBSCRIBER_PRESENCE_TTL: Duration = Duration::from_secs(2);
/// Upper bound before pruning idle workflow-refresh coalescing slots.
const WORKFLOW_REFRESH_MAX_SLOTS: usize = 4096;
/// Idle retention window when pruning workflow-refresh coalescing slots.
const WORKFLOW_REFRESH_SLOT_TTL: Duration = Duration::from_secs(60);

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn parse_cursor(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 20 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

pub fn scope_key(scope: &Scope) -> String {
    match scope.cut.as_deref() {
        Some(cut) if !cut.is_empty() => format!("{}~{cut}", scope.space_id),
        _ => scope.space_id.clone(),
    }
}

pub fn parse_scope_key(raw: &str) -> Option<Scope> {
    if raw.is_empty() {
        return None;
    }
    if let Some((space_id, cut)) = raw.split_once('~') {
        if space_id.is_empty() || cut.is_empty() || cut.contains('~') {
            return None;
        }
        Some(Scope {
            space_id: space_id.to_string(),
            cut: Some(cut.to_string()),
        })
    } else {
        Some(Scope {
            space_id: raw.to_string(),
            cut: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedTopic {
    Rollup(Scope),
    Contents(Scope),
    ContentsDeep(Scope),
    Activity(Scope),
    Run(String),
    DecisionsMe,
    DecisionsTeam,
    DecisionsAll,
    WaitingCount,
    OnboardingAiTool,
    Start(String),
}

pub fn parse_topic(raw: &str) -> Option<ParsedTopic> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return None;
    }
    if trimmed == "waiting-count" {
        return Some(ParsedTopic::WaitingCount);
    }
    if trimmed == "onboarding:ai-tool" {
        return Some(ParsedTopic::OnboardingAiTool);
    }
    if trimmed == "decisions:me" {
        return Some(ParsedTopic::DecisionsMe);
    }
    if trimmed == "decisions:team" {
        return Some(ParsedTopic::DecisionsTeam);
    }
    if trimmed == "decisions:all" {
        return Some(ParsedTopic::DecisionsAll);
    }
    let (kind, arg) = trimmed.split_once(':')?;
    if arg.is_empty() {
        return None;
    }
    match kind {
        "rollup" => parse_scope_key(arg).map(ParsedTopic::Rollup),
        "contents" => parse_scope_key(arg).map(ParsedTopic::Contents),
        "contents-deep" => parse_scope_key(arg).map(ParsedTopic::ContentsDeep),
        "activity" => parse_scope_key(arg).map(ParsedTopic::Activity),
        "run" => Some(ParsedTopic::Run(arg.to_string())),
        "start" => Some(ParsedTopic::Start(arg.to_string())),
        _ => None,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScopeMatchInfo {
    pub space_id: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Union of `ancestors_and_self(space_id)` and `ancestors_and_self(tag)` for all tags.
    #[serde(default)]
    pub belongs_set: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_space_id: Option<String>,
    #[serde(default)]
    pub prev_belongs_set: BTreeSet<String>,
}

impl ScopeMatchInfo {
    pub fn in_scope(&self, space_id: &str, cut: Option<&str>) -> bool {
        let current_matches =
            self.belongs_set.contains(space_id) && cut.is_none_or(|c| self.belongs_set.contains(c));
        if current_matches {
            return true;
        }
        if !self.prev_belongs_set.is_empty() {
            return self.prev_belongs_set.contains(space_id)
                && cut.is_none_or(|c| self.prev_belongs_set.contains(c));
        }
        false
    }

    pub fn matches_direct_contents(&self, space_id: &str, cut: Option<&str>) -> bool {
        match cut {
            Some(c) => self.in_scope(space_id, Some(c)),
            None => self.space_id == space_id || self.prev_space_id.as_deref() == Some(space_id),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WaitingCountSnapshot {
    pub unassigned: u64,
    #[serde(default)]
    pub by_person: BTreeMap<String, u64>,
    #[serde(default)]
    pub by_team: BTreeMap<String, u64>,
}

impl WaitingCountSnapshot {
    pub fn me(&self, user_id: &str) -> u64 {
        self.by_person.get(user_id).copied().unwrap_or(0)
    }

    pub fn team(&self, team_ids: &[String]) -> u64 {
        let mut total = self.unassigned;
        let seen: BTreeSet<&str> = team_ids.iter().map(String::as_str).collect();
        for tid in seen {
            total += self.by_team.get(tid).copied().unwrap_or(0);
        }
        total
    }

    pub fn all(&self) -> u64 {
        self.unassigned
            + self.by_person.values().copied().sum::<u64>()
            + self.by_team.values().copied().sum::<u64>()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LiveBusEventPayload {
    Resync,
    RollupChanged {
        rollup: Rollup,
    },
    SpaceCreated {
        space: Space,
        parent_ancestors: Vec<String>,
    },
    SpaceChanged {
        space: Space,
        ancestors: Vec<String>,
        /// Where a space that moved was before: its old parent and that
        /// parent's ancestors, so the views it left hear of it too.
        #[serde(default)]
        prev_parent_id: Option<String>,
        #[serde(default)]
        prev_ancestors: Vec<String>,
    },
    /// A space was removed. `ancestors` are its parent's, the parent included.
    SpaceDeleted {
        space_id: String,
        parent_id: String,
        ancestors: Vec<String>,
    },
    WorkflowChanged {
        workflow: WorkflowSummary,
        space_paths: BTreeMap<String, String>,
        scope_ctx: ScopeMatchInfo,
    },
    WorkflowDeleted {
        workflow_id: String,
        scope_ctx: ScopeMatchInfo,
    },
    ConnectionChanged {
        connection: ConnectionSummary,
        space_paths: BTreeMap<String, String>,
        used_by_placements: Vec<ScopeMatchInfo>,
        scope_ctx: ScopeMatchInfo,
    },
    ConnectionDeleted {
        connection_id: String,
        scope_ctx: ScopeMatchInfo,
    },
    RunStarted {
        run: RunSummary,
        scope_ctx: ScopeMatchInfo,
    },
    RunChanged {
        run: RunSummary,
        scope_ctx: ScopeMatchInfo,
    },
    RunStep {
        run_id: String,
        step: Value,
    },
    /// What a run's step is writing as it writes it: a model's answer
    /// streamed by `ai-tools` (an `ai.output` event of the run).
    RunOutput {
        run_id: String,
        output: Value,
    },
    DecisionCreated {
        decision: DecisionDto,
    },
    DecisionAnswered {
        decision: DecisionDto,
    },
    /// A decision that can no longer be answered (its `closureReason` says why).
    DecisionClosed {
        decision: DecisionDto,
    },
    WaitingCount {
        snapshot: WaitingCountSnapshot,
    },
    AiToolConnected {
        state: AiToolState,
    },
    StartReceived {
        start: PendingStart,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredLiveEvent {
    pub seq: u64,
    pub cursor: String,
    pub at: DateTime<Utc>,
    pub time_ms: i64,
    pub payload: LiveBusEventPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PubSubWireMessage {
    Event {
        origin_id: String,
        tenant_id: String,
        event: Box<StoredLiveEvent>,
    },
    DetachClient {
        origin_id: String,
        tenant_id: String,
        owner_key: String,
        client_id: String,
        new_gen_id: Uuid,
    },
    TopicsUpdated {
        origin_id: String,
        tenant_id: String,
        owner_key: String,
        client_id: String,
        gen_id: Uuid,
        topics: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub struct BroadcastMessage {
    pub tenant_id: String,
    pub event: StoredLiveEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClientRecord {
    topics: Vec<String>,
    active_gen: Option<Uuid>,
    disconnected_at_ms: Option<i64>,
}

struct ActiveLocalStream {
    gen_id: Uuid,
    topics: Arc<RwLock<Vec<String>>>,
    detach_tx: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
struct MemoryTenantStore {
    cursor: AtomicU64,
    publish_lock: tokio::sync::Mutex<()>,
    replay: RwLock<Vec<StoredLiveEvent>>,
    clients: RwLock<BTreeMap<(String, String), ClientRecord>>,
}

#[derive(Default)]
struct WorkflowRefreshSlot {
    in_flight: bool,
    dirty: bool,
    last_finished: Option<Instant>,
}

struct InFlightResetGuard {
    slot: Arc<std::sync::Mutex<WorkflowRefreshSlot>>,
    disarmed: bool,
}

impl Drop for InFlightResetGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = false;
        }
    }
}

struct LocalLiveState {
    origin_id: Uuid,
    tx: broadcast::Sender<BroadcastMessage>,
    active_streams: DashMap<(String, String, String), ActiveLocalStream>,
    memory: DashMap<String, Arc<MemoryTenantStore>>,
    subscriber_presence: DashMap<String, (Instant, bool)>,
    workflow_refresh: DashMap<(String, String), Arc<std::sync::Mutex<WorkflowRefreshSlot>>>,
}

#[derive(Debug, Clone)]
pub struct RenderedSseEvent {
    pub cursor: String,
    pub event_type: &'static str,
    pub data_json: String,
}

pub struct OpenStreamResult {
    pub gen_id: Uuid,
    pub cursor: String,
    pub resumed: bool,
    pub topics: Vec<String>,
    pub replay_events: Vec<StoredLiveEvent>,
    pub rx: broadcast::Receiver<BroadcastMessage>,
    pub detach_rx: oneshot::Receiver<()>,
    pub active_topics: Arc<RwLock<Vec<String>>>,
}

#[derive(Debug, thiserror::Error)]
pub enum LiveBusError {
    #[error("No open stream for this client.")]
    UnknownClient,
    #[error("Valkey error: {0}")]
    Valkey(String),
}

/// The tenants whose live events a subscriber receives.
enum Subscribed {
    /// These, or every tenant's where there are none.
    Tenants(Vec<String>),
    /// The served tenants, as they change.
    Served(tokio::sync::watch::Receiver<Arc<[String]>>),
}

/// The served tenants once they change; never, where they are fixed or
/// nothing changes them any more.
async fn served_changed(
    served: &mut Option<&mut tokio::sync::watch::Receiver<Arc<[String]>>>,
) -> Option<Arc<[String]>> {
    if let Some(served) = served
        && served.changed().await.is_ok()
    {
        return Some(served.borrow_and_update().clone());
    }
    std::future::pending().await
}

/// Shared Live SSE Event Bus for both `Api` and `Engine`.
#[derive(Clone)]
pub struct LiveEventBus {
    valkey_conn: Option<ConnectionManager>,
    local: Arc<LocalLiveState>,
}

impl std::fmt::Debug for LiveEventBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveEventBus")
            .field("has_valkey", &self.valkey_conn.is_some())
            .field("origin_id", &self.local.origin_id)
            .finish()
    }
}

impl LiveEventBus {
    /// Construct a new `LiveEventBus`. When `valkey_conn` is `None`, all state
    /// (cursor, 5m replay, 60s client grace, pub/sub) runs in-memory.
    pub fn new(valkey_conn: Option<ConnectionManager>) -> Arc<Self> {
        let (tx, _) = broadcast::channel(2048);
        Arc::new(Self {
            valkey_conn,
            local: Arc::new(LocalLiveState {
                origin_id: Uuid::new_v4(),
                tx,
                active_streams: DashMap::new(),
                memory: DashMap::new(),
                subscriber_presence: DashMap::new(),
                workflow_refresh: DashMap::new(),
            }),
        })
    }

    pub fn has_valkey(&self) -> bool {
        self.valkey_conn.is_some()
    }

    fn cursor_key(tenant_id: &str) -> String {
        format!("{tenant_id}:live:cursor")
    }

    fn replay_key(tenant_id: &str) -> String {
        format!("{tenant_id}:live:replay")
    }

    fn client_key(tenant_id: &str, owner_key: &str, client_id: &str) -> String {
        format!("{tenant_id}:live:client:{owner_key}:{client_id}")
    }

    fn channel_key(tenant_id: &str) -> String {
        format!("{tenant_id}:live:events")
    }

    fn mem_tenant(&self, tenant_id: &str) -> Arc<MemoryTenantStore> {
        self.local
            .memory
            .entry(tenant_id.to_string())
            .or_insert_with(|| Arc::new(MemoryTenantStore::default()))
            .clone()
    }

    /// Spawn the background Valkey Pub/Sub subscriber on a dedicated RESP3
    /// connection (`valkey::open_resp3_client` + `MultiplexedConnection` push
    /// sender, never `SHARED_MANAGER`).
    /// `tenants` are those whose events it receives (the served tenants); none
    /// is every tenant's.
    pub fn spawn_valkey_subscriber(
        self: &Arc<Self>,
        redis_url: String,
        tenants: Vec<String>,
        shutdown: ShutdownSignal,
    ) {
        let bus = Arc::clone(self);
        runtara_store_postgres::tenant_scope::spawn(async move {
            bus.run_valkey_subscriber(redis_url, Subscribed::Tenants(tenants), shutdown)
                .await;
        });
    }

    /// As [`Self::spawn_valkey_subscriber`], for the tenants this process
    /// serves as they change ([`crate::tenants::watch`]): a tenant added is
    /// subscribed to, and one removed unsubscribed from, on the same
    /// connection.
    pub fn spawn_served_subscriber(self: &Arc<Self>, redis_url: String, shutdown: ShutdownSignal) {
        let bus = Arc::clone(self);
        let served = crate::tenants::watch();
        runtara_store_postgres::tenant_scope::spawn(async move {
            bus.run_valkey_subscriber(redis_url, Subscribed::Served(served), shutdown)
                .await;
        });
    }

    /// Run a single RESP3 subscriber session, to `tenants`' live channels
    /// (`SUBSCRIBE {tenant}:live:events ...`), or with none to every tenant's
    /// (`PSUBSCRIBE *:live:events`), until subscribing returns an error (such
    /// as `NOPERM`), the connection disconnects, or the push stream terminates.
    pub async fn run_valkey_subscriber_once(
        &self,
        redis_url: &str,
        tenants: &[String],
    ) -> Result<(), redis::RedisError> {
        self.run_subscriber_session(redis_url, &mut Subscribed::Tenants(tenants.to_vec()))
            .await
    }

    async fn run_subscriber_session(
        &self,
        redis_url: &str,
        subscribed: &mut Subscribed,
    ) -> Result<(), redis::RedisError> {
        let (tenants, mut changes) = match subscribed {
            Subscribed::Tenants(tenants) => (tenants.clone(), None),
            Subscribed::Served(served) => {
                let now = served.borrow_and_update().to_vec();
                (now, Some(served))
            }
        };
        let mut channels: Vec<String> = tenants.iter().map(|t| Self::channel_key(t)).collect();
        let origin_str = self.local.origin_id.to_string();
        let (push_tx, mut push_rx) = tokio::sync::mpsc::unbounded_channel::<redis::PushInfo>();
        let client = crate::valkey::open_resp3_client(redis_url)?;
        let config = redis::AsyncConnectionConfig::new().set_push_sender(push_tx);
        let mut conn = client
            .get_multiplexed_async_connection_with_config(&config)
            .await?;
        if tenants.is_empty() && changes.is_none() {
            conn.psubscribe("*:live:events").await?;
        } else if !channels.is_empty() {
            conn.subscribe(channels.clone()).await?;
        }
        loop {
            let push = tokio::select! {
                push = push_rx.recv() => match push {
                    Some(push) => push,
                    None => break,
                },
                Some(served) = served_changed(&mut changes) => {
                    let next: Vec<String> = served.iter().map(|t| Self::channel_key(t)).collect();
                    let added: Vec<&String> =
                        next.iter().filter(|channel| !channels.contains(channel)).collect();
                    let removed: Vec<&String> =
                        channels.iter().filter(|channel| !next.contains(channel)).collect();
                    if !added.is_empty() {
                        conn.subscribe(added).await?;
                    }
                    if !removed.is_empty() {
                        conn.unsubscribe(removed).await?;
                    }
                    channels = next;
                    continue;
                }
            };
            if push.kind == redis::PushKind::Disconnection {
                return Err(redis::RedisError::from((
                    redis::ErrorKind::IoError,
                    "Valkey Pub/Sub connection closed",
                )));
            }
            let Some(msg) = redis::Msg::from_push_info(push) else {
                continue;
            };
            let raw = match msg.get_payload::<String>() {
                Ok(raw) => raw,
                Err(err) => {
                    tracing::warn!(error = %err, "LiveEventBus ignored non-string Pub/Sub payload");
                    continue;
                }
            };
            let wire = match serde_json::from_str::<PubSubWireMessage>(&raw) {
                Ok(wire) => wire,
                Err(err) => {
                    tracing::warn!(error = %err, "LiveEventBus ignored malformed Pub/Sub message");
                    continue;
                }
            };
            match wire {
                PubSubWireMessage::Event {
                    origin_id,
                    tenant_id,
                    event,
                } => {
                    if origin_id != origin_str {
                        let _ = self.local.tx.send(BroadcastMessage {
                            tenant_id,
                            event: *event,
                        });
                    }
                }
                PubSubWireMessage::DetachClient {
                    origin_id,
                    tenant_id,
                    owner_key,
                    client_id,
                    new_gen_id,
                } => {
                    if origin_id != origin_str {
                        self.local
                            .subscriber_presence
                            .insert(tenant_id.clone(), (Instant::now(), true));
                        self.detach_local_if_older(&tenant_id, &owner_key, &client_id, new_gen_id);
                    }
                }
                PubSubWireMessage::TopicsUpdated {
                    origin_id,
                    tenant_id,
                    owner_key,
                    client_id,
                    gen_id,
                    topics,
                } => {
                    if origin_id != origin_str {
                        self.local
                            .subscriber_presence
                            .insert(tenant_id.clone(), (Instant::now(), true));
                        if let Some(entry) = self
                            .local
                            .active_streams
                            .get(&(tenant_id, owner_key, client_id))
                            && entry.gen_id == gen_id
                        {
                            let topics_arc = entry.topics.clone();
                            drop(entry);
                            *topics_arc.write().await = topics;
                        }
                    }
                }
            }
        }
        // Keep `conn` alive until `push_rx` terminates; dropping it aborts the driver.
        drop(conn);
        Err(redis::RedisError::from((
            redis::ErrorKind::IoError,
            "Valkey Pub/Sub push stream ended",
        )))
    }

    async fn run_valkey_subscriber(
        &self,
        redis_url: String,
        mut subscribed: Subscribed,
        shutdown: ShutdownSignal,
    ) {
        loop {
            tokio::select! {
                biased;
                _ = shutdown.clone().wait() => return,
                res = self.run_subscriber_session(&redis_url, &mut subscribed) => {
                    if let Err(err) = res {
                        tracing::warn!(error = %err, "LiveEventBus Valkey Pub/Sub disconnected; reconnecting");
                    }
                }
            }

            tokio::select! {
                biased;
                _ = shutdown.clone().wait() => return,
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
            }
        }
    }

    fn detach_local_if_older(
        &self,
        tenant_id: &str,
        owner_key: &str,
        client_id: &str,
        new_gen_id: Uuid,
    ) {
        let key = (
            tenant_id.to_string(),
            owner_key.to_string(),
            client_id.to_string(),
        );
        if let Some(mut entry) = self.local.active_streams.get_mut(&key)
            && entry.gen_id != new_gen_id
            && let Some(tx) = entry.detach_tx.take()
        {
            let _ = tx.send(());
        }
    }

    pub async fn current_cursor_seq(&self, tenant_id: &str) -> u64 {
        if let Some(conn) = &self.valkey_conn {
            let mut c = conn.clone();
            match c.get::<_, Option<u64>>(Self::cursor_key(tenant_id)).await {
                Ok(Some(v)) => return v,
                Ok(None) => return 0,
                Err(err) => {
                    tracing::warn!(tenant_id, error = %err, "Failed to read live cursor from Valkey");
                }
            }
        }
        self.mem_tenant(tenant_id).cursor.load(Ordering::SeqCst)
    }

    pub async fn current_cursor(&self, tenant_id: &str) -> String {
        format_cursor(self.current_cursor_seq(tenant_id).await)
    }

    /// Atomically increment the tenant's cursor, store the event in the 5-minute
    /// replay buffer, broadcast locally, and publish to Valkey Pub/Sub.
    ///
    /// A per-tenant async mutex serializes single-process publishes so `local.tx`
    /// delivery and replay append are strictly ordered by `seq`, while Valkey
    /// uses an atomic Lua script (`INCR` + `ZADD` + `EXPIRE` + `PUBLISH`) so
    /// cursor allocation, replay storage, and Pub/Sub broadcast are atomic across
    /// processes as well.
    pub async fn publish(&self, tenant_id: &str, payload: LiveBusEventPayload) -> String {
        #[derive(Serialize)]
        struct StoredLiveEventTail<'a> {
            at: DateTime<Utc>,
            time_ms: i64,
            payload: &'a LiveBusEventPayload,
        }

        const PUBLISH_LUA: &str = r#"
local seq = redis.call('INCR', KEYS[1])
local cursor = string.format('%012d', seq)
local ev = '{"seq":' .. tostring(seq) .. ',"cursor":"' .. cursor .. '",' .. string.sub(ARGV[1], 2)
redis.call('ZADD', KEYS[2], seq, ev)
redis.call('EXPIRE', KEYS[2], tonumber(ARGV[2]))
local wire = '{"kind":"event","origin_id":' .. ARGV[3] .. ',"tenant_id":' .. ARGV[4] .. ',"event":' .. ev .. '}'
redis.call('PUBLISH', ARGV[5], wire)
return seq
"#;

        let at = Utc::now();
        let time_ms = at.timestamp_millis();
        let mem = self.mem_tenant(tenant_id);
        let _publish_guard = mem.publish_lock.lock().await;

        let mut stored_in_valkey = false;
        let seq = if let Some(conn) = &self.valkey_conn {
            let tail = StoredLiveEventTail {
                at,
                time_ms,
                payload: &payload,
            };
            match (
                serde_json::to_string(&tail),
                serde_json::to_string(&self.local.origin_id.to_string()),
                serde_json::to_string(tenant_id),
            ) {
                (Ok(tail_json), Ok(origin_json), Ok(tenant_json)) => {
                    let mut c = conn.clone();
                    let script = redis::Script::new(PUBLISH_LUA);
                    let res: Result<u64, _> = script
                        .key(Self::cursor_key(tenant_id))
                        .key(Self::replay_key(tenant_id))
                        .arg(tail_json)
                        .arg(REPLAY_TTL_SECS)
                        .arg(origin_json)
                        .arg(tenant_json)
                        .arg(Self::channel_key(tenant_id))
                        .invoke_async(&mut c)
                        .await;
                    match res {
                        Ok(v) => {
                            stored_in_valkey = true;
                            v
                        }
                        Err(err) => {
                            tracing::warn!(
                                tenant_id,
                                error = %err,
                                "Failed atomic Lua publish in Valkey; falling back to memory"
                            );
                            mem.cursor.fetch_add(1, Ordering::SeqCst) + 1
                        }
                    }
                }
                _ => mem.cursor.fetch_add(1, Ordering::SeqCst) + 1,
            }
        } else {
            mem.cursor.fetch_add(1, Ordering::SeqCst) + 1
        };

        let cursor = format_cursor(seq);
        let event = StoredLiveEvent {
            seq,
            cursor: cursor.clone(),
            at,
            time_ms,
            payload,
        };

        if !stored_in_valkey {
            let mut replay = mem.replay.write().await;
            replay.retain(|e| time_ms - e.time_ms <= REPLAY_KEEP_MS);
            replay.push(event.clone());
        }

        let _ = self.local.tx.send(BroadcastMessage {
            tenant_id: tenant_id.to_string(),
            event,
        });

        cursor
    }

    async fn prune_valkey_replay_items(
        &self,
        rkey: &str,
        raw_items: Vec<String>,
        now: i64,
        conn: &mut ConnectionManager,
    ) -> Vec<StoredLiveEvent> {
        let mut kept = Vec::with_capacity(raw_items.len());
        let mut expired = Vec::new();
        for raw in raw_items {
            if let Ok(ev) = serde_json::from_str::<StoredLiveEvent>(&raw) {
                if now - ev.time_ms <= REPLAY_KEEP_MS {
                    kept.push(ev);
                } else {
                    expired.push(raw);
                }
            } else {
                expired.push(raw);
            }
        }
        if !expired.is_empty() {
            let _: Result<(), _> = redis::cmd("ZREM")
                .arg(rkey)
                .arg(expired)
                .query_async(conn)
                .await;
        }
        kept.sort_by_key(|e| e.seq);
        kept
    }

    async fn snapshot_cursor_and_replay(
        &self,
        tenant_id: &str,
        now: i64,
    ) -> (u64, Vec<StoredLiveEvent>) {
        const SNAPSHOT_LUA: &str = r#"
local cur = redis.call('GET', KEYS[1])
local items = redis.call('ZRANGE', KEYS[2], 0, -1)
return {cur or '0', items}
"#;

        if let Some(conn) = &self.valkey_conn {
            let mut c = conn.clone();
            let rkey = Self::replay_key(tenant_id);
            let res: Result<(String, Vec<String>), _> = redis::Script::new(SNAPSHOT_LUA)
                .key(Self::cursor_key(tenant_id))
                .key(&rkey)
                .invoke_async(&mut c)
                .await;
            match res {
                Ok((cur_raw, raw_items)) => {
                    let current_seq = cur_raw.parse::<u64>().unwrap_or(0);
                    let kept = self
                        .prune_valkey_replay_items(&rkey, raw_items, now, &mut c)
                        .await;
                    return (current_seq, kept);
                }
                Err(err) => {
                    tracing::warn!(
                        tenant_id,
                        error = %err,
                        "Failed atomic Lua snapshot in Valkey; falling back to memory"
                    );
                }
            }
        }

        let mem = self.mem_tenant(tenant_id);
        let _publish_guard = mem.publish_lock.lock().await;
        let current_seq = mem.cursor.load(Ordering::SeqCst);
        let mut replay = mem.replay.write().await;
        replay.retain(|e| now - e.time_ms <= REPLAY_KEEP_MS);
        replay.sort_by_key(|e| e.seq);
        (current_seq, replay.clone())
    }

    async fn read_client_record(
        &self,
        tenant_id: &str,
        owner_key: &str,
        client_id: &str,
    ) -> Option<ClientRecord> {
        if let Some(conn) = &self.valkey_conn {
            let mut c = conn.clone();
            let raw: Option<String> = c
                .get(Self::client_key(tenant_id, owner_key, client_id))
                .await
                .ok()
                .flatten();
            return raw.and_then(|s| serde_json::from_str(&s).ok());
        }
        let mem = self.mem_tenant(tenant_id);
        let guard = mem.clients.read().await;
        guard
            .get(&(owner_key.to_string(), client_id.to_string()))
            .cloned()
    }

    async fn write_client_record(
        &self,
        tenant_id: &str,
        owner_key: &str,
        client_id: &str,
        record: &ClientRecord,
        ttl_secs: Option<i64>,
    ) {
        if let Some(conn) = &self.valkey_conn {
            let mut c = conn.clone();
            let key = Self::client_key(tenant_id, owner_key, client_id);
            if let Ok(json) = serde_json::to_string(record) {
                if let Some(ttl) = ttl_secs {
                    let _: Result<(), _> = c.set_ex(&key, json, ttl as u64).await;
                } else {
                    let _: Result<(), _> = c.set(&key, json).await;
                }
            }
            return;
        }
        let mem = self.mem_tenant(tenant_id);
        let mut guard = mem.clients.write().await;
        guard.insert(
            (owner_key.to_string(), client_id.to_string()),
            record.clone(),
        );
    }

    /// Returns `true` if `tenant_id` currently has at least one active SSE
    /// stream or a disconnected client within the reconnect grace window.
    ///
    /// Brand-new clients never receive replay events (`open_stream` only
    /// replays when `within_grace` is true), so skipping expensive run-triggered
    /// live projections when no client is present or within grace loses nothing
    /// visible to any UI session.
    pub async fn has_live_clients(&self, tenant_id: &str) -> bool {
        if self
            .local
            .active_streams
            .iter()
            .any(|entry| entry.key().0 == tenant_id)
        {
            return true;
        }

        if let Some(conn) = &self.valkey_conn {
            if let Some(cached) = self.local.subscriber_presence.get(tenant_id)
                && cached.0.elapsed() < SUBSCRIBER_PRESENCE_TTL
            {
                return cached.1;
            }
            let now = now_ms();
            let mut c = conn.clone();
            let pattern = format!("{tenant_id}:live:client:*");
            let mut cursor_it: u64 = 0;
            let mut found = false;
            'scan: loop {
                let scan_res: Result<(u64, Vec<String>), _> = redis::cmd("SCAN")
                    .arg(cursor_it)
                    .arg("MATCH")
                    .arg(&pattern)
                    .arg("COUNT")
                    .arg(200)
                    .query_async(&mut c)
                    .await;
                let Ok((next_cursor, keys)) = scan_res else {
                    // Fail open on transient Valkey error so live UI updates are not lost.
                    return true;
                };
                for key in keys {
                    let Ok(Some(raw)) = c.get::<_, Option<String>>(&key).await else {
                        continue;
                    };
                    let Ok(rec) = serde_json::from_str::<ClientRecord>(&raw) else {
                        continue;
                    };
                    let alive = rec.active_gen.is_some()
                        || rec
                            .disconnected_at_ms
                            .is_some_and(|d| now - d <= CLIENT_GRACE_MS);
                    if alive {
                        found = true;
                        break 'scan;
                    }
                }
                if next_cursor == 0 {
                    break;
                }
                cursor_it = next_cursor;
            }
            self.local
                .subscriber_presence
                .insert(tenant_id.to_string(), (Instant::now(), found));
            return found;
        }

        let Some(mem) = self.local.memory.get(tenant_id) else {
            return false;
        };
        let now = now_ms();
        let guard = mem.clients.read().await;
        guard.values().any(|rec| {
            rec.active_gen.is_some()
                || rec
                    .disconnected_at_ms
                    .is_some_and(|d| now - d <= CLIENT_GRACE_MS)
        })
    }

    /// Coalesce and rate-limit run-triggered `workflow.changed` projections per
    /// `(tenant_id, workflow_id)` with leading- + trailing-edge semantics.
    ///
    /// - The first event after idle projects immediately on a background task.
    /// - Any burst of events while a projection is in flight (or within
    ///   `min_interval` of the previous completion) sets `dirty = true` and
    ///   collapses into a single trailing-edge projection after `min_interval`,
    ///   guaranteeing the UI observes the final state without running O(RPS)
    ///   rollup queries.
    pub fn schedule_workflow_changed<F, Fut>(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        min_interval: Duration,
        project: F,
    ) where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        if self.local.workflow_refresh.len() > WORKFLOW_REFRESH_MAX_SLOTS {
            self.local.workflow_refresh.retain(|_, slot| {
                slot.lock().is_ok_and(|g| {
                    g.in_flight
                        || g.last_finished
                            .is_some_and(|t| t.elapsed() < WORKFLOW_REFRESH_SLOT_TTL)
                })
            });
        }

        let key = (tenant_id.to_string(), workflow_id.to_string());
        let slot = self
            .local
            .workflow_refresh
            .entry(key)
            .or_insert_with(|| Arc::new(std::sync::Mutex::new(WorkflowRefreshSlot::default())))
            .clone();

        let initial_delay = {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.in_flight {
                guard.dirty = true;
                return;
            }
            guard.in_flight = true;
            guard.dirty = false;
            guard
                .last_finished
                .map(|t| min_interval.saturating_sub(t.elapsed()))
                .unwrap_or(Duration::ZERO)
        };

        runtara_store_postgres::tenant_scope::spawn(async move {
            let mut reset = InFlightResetGuard {
                slot: Arc::clone(&slot),
                disarmed: false,
            };
            let mut delay = initial_delay;
            loop {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                project().await;
                let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                guard.last_finished = Some(Instant::now());
                if guard.dirty {
                    guard.dirty = false;
                    delay = min_interval;
                } else {
                    guard.in_flight = false;
                    reset.disarmed = true;
                    break;
                }
            }
        });
    }

    /// List all currently subscribed `rollup:<spaceId>~<cutId>` topics across
    /// active/retained clients for `tenant_id` so mutations can emit `rollup.changed`
    /// for subscribed cuts in addition to non-cut ancestor scopes.
    pub async fn subscribed_rollup_cut_scopes(&self, tenant_id: &str) -> Vec<Scope> {
        let now = now_ms();
        let mut scopes = Vec::new();
        let mut seen = BTreeSet::new();

        if let Some(conn) = &self.valkey_conn {
            let mut c = conn.clone();
            let pattern = format!("{tenant_id}:live:client:*");
            let mut cursor_it: u64 = 0;
            loop {
                let scan_res: Result<(u64, Vec<String>), _> = redis::cmd("SCAN")
                    .arg(cursor_it)
                    .arg("MATCH")
                    .arg(&pattern)
                    .arg("COUNT")
                    .arg(200)
                    .query_async(&mut c)
                    .await;
                let Ok((next_cursor, keys)) = scan_res else {
                    break;
                };
                for key in keys {
                    let Ok(Some(raw)) = c.get::<_, Option<String>>(&key).await else {
                        continue;
                    };
                    let Ok(rec) = serde_json::from_str::<ClientRecord>(&raw) else {
                        continue;
                    };
                    let alive = rec.active_gen.is_some()
                        || rec
                            .disconnected_at_ms
                            .is_some_and(|d| now - d <= CLIENT_GRACE_MS);
                    if !alive {
                        continue;
                    }
                    for topic in rec.topics {
                        if let Some(ParsedTopic::Rollup(scope)) = parse_topic(&topic)
                            && scope.cut.is_some()
                            && seen.insert(scope_key(&scope))
                        {
                            scopes.push(scope);
                        }
                    }
                }
                if next_cursor == 0 {
                    break;
                }
                cursor_it = next_cursor;
            }
            return scopes;
        }

        let mem = self.mem_tenant(tenant_id);
        let guard = mem.clients.read().await;
        for rec in guard.values() {
            let alive = rec.active_gen.is_some()
                || rec
                    .disconnected_at_ms
                    .is_some_and(|d| now - d <= CLIENT_GRACE_MS);
            if !alive {
                continue;
            }
            for topic in &rec.topics {
                if let Some(ParsedTopic::Rollup(scope)) = parse_topic(topic)
                    && scope.cut.is_some()
                    && seen.insert(scope_key(&scope))
                {
                    scopes.push(scope);
                }
            }
        }
        scopes
    }

    pub async fn open_stream(
        &self,
        tenant_id: &str,
        owner_key: &str,
        client_id: &str,
        last_event_id: Option<&str>,
    ) -> OpenStreamResult {
        // Subscribe BEFORE reading cursor & replay atomically so no live event
        // published concurrently is missed between replay and live stream
        // (`SeenSeqWindow` in the SSE handler deduplicates any overlap).
        let rx = self.local.tx.subscribe();
        let now = now_ms();
        let gen_id = Uuid::new_v4();
        let (current_seq, replay) = self.snapshot_cursor_and_replay(tenant_id, now).await;
        let oldest_seq = replay.first().map(|e| e.seq).unwrap_or(current_seq + 1);

        let existing = self
            .read_client_record(tenant_id, owner_key, client_id)
            .await;
        let last_seq = last_event_id.and_then(parse_cursor);

        let within_grace = existing.as_ref().is_some_and(|rec| {
            rec.active_gen.is_some()
                || rec
                    .disconnected_at_ms
                    .is_some_and(|d| now - d <= CLIENT_GRACE_MS)
        });

        let can_resume = within_grace
            && last_seq.is_some_and(|last| last >= current_seq || last + 1 >= oldest_seq);

        let topics = if can_resume {
            existing.map(|r| r.topics).unwrap_or_default()
        } else {
            Vec::new()
        };

        let replay_events = if can_resume {
            let last = last_seq.unwrap_or(0);
            replay.into_iter().filter(|e| e.seq > last).collect()
        } else {
            Vec::new()
        };

        // Detach any prior local open stream for the same (tenant_id, owner_key, client_id).
        let key = (
            tenant_id.to_string(),
            owner_key.to_string(),
            client_id.to_string(),
        );
        if let Some((_, mut old)) = self.local.active_streams.remove(&key)
            && let Some(tx) = old.detach_tx.take()
        {
            let _ = tx.send(());
        }

        let (detach_tx, detach_rx) = oneshot::channel();
        let active_topics = Arc::new(RwLock::new(topics.clone()));
        self.local.active_streams.insert(
            key,
            ActiveLocalStream {
                gen_id,
                topics: active_topics.clone(),
                detach_tx: Some(detach_tx),
            },
        );

        let rec = ClientRecord {
            topics: topics.clone(),
            active_gen: Some(gen_id),
            disconnected_at_ms: None,
        };
        self.write_client_record(tenant_id, owner_key, client_id, &rec, None)
            .await;
        self.local
            .subscriber_presence
            .insert(tenant_id.to_string(), (Instant::now(), true));

        if let Some(conn) = &self.valkey_conn {
            let mut c = conn.clone();
            let wire = PubSubWireMessage::DetachClient {
                origin_id: self.local.origin_id.to_string(),
                tenant_id: tenant_id.to_string(),
                owner_key: owner_key.to_string(),
                client_id: client_id.to_string(),
                new_gen_id: gen_id,
            };
            if let Ok(wire_json) = serde_json::to_string(&wire) {
                let _: Result<i64, _> = c.publish(Self::channel_key(tenant_id), wire_json).await;
            }
        }

        OpenStreamResult {
            gen_id,
            cursor: format_cursor(current_seq),
            resumed: can_resume,
            topics,
            replay_events,
            rx,
            detach_rx,
            active_topics,
        }
    }

    pub async fn set_topics(
        &self,
        tenant_id: &str,
        owner_key: &str,
        client_id: &str,
        topics: Vec<String>,
    ) -> Result<TopicsResponse, LiveBusError> {
        let Some(mut rec) = self
            .read_client_record(tenant_id, owner_key, client_id)
            .await
        else {
            return Err(LiveBusError::UnknownClient);
        };
        let Some(active_gen) = rec.active_gen else {
            return Err(LiveBusError::UnknownClient);
        };
        let key = (
            tenant_id.to_string(),
            owner_key.to_string(),
            client_id.to_string(),
        );
        // In memory-only mode (or same process), also check local stream if valkey is absent.
        if self.valkey_conn.is_none() && !self.local.active_streams.contains_key(&key) {
            return Err(LiveBusError::UnknownClient);
        }

        rec.topics = topics.clone();
        self.write_client_record(tenant_id, owner_key, client_id, &rec, None)
            .await;
        self.local
            .subscriber_presence
            .insert(tenant_id.to_string(), (Instant::now(), true));

        if let Some(entry) = self.local.active_streams.get(&key)
            && entry.gen_id == active_gen
        {
            let topics_arc = entry.topics.clone();
            drop(entry);
            *topics_arc.write().await = topics.clone();
        }

        if let Some(conn) = &self.valkey_conn {
            let mut c = conn.clone();
            let wire = PubSubWireMessage::TopicsUpdated {
                origin_id: self.local.origin_id.to_string(),
                tenant_id: tenant_id.to_string(),
                owner_key: owner_key.to_string(),
                client_id: client_id.to_string(),
                gen_id: active_gen,
                topics: topics.clone(),
            };
            if let Ok(wire_json) = serde_json::to_string(&wire) {
                let _: Result<i64, _> = c.publish(Self::channel_key(tenant_id), wire_json).await;
            }
        }

        let cursor = self.current_cursor(tenant_id).await;
        Ok(TopicsResponse { topics, cursor })
    }

    async fn mark_disconnected_if_gen(
        &self,
        tenant_id: &str,
        owner_key: &str,
        client_id: &str,
        gen_id: Uuid,
        now: i64,
    ) {
        let key = (
            tenant_id.to_string(),
            owner_key.to_string(),
            client_id.to_string(),
        );
        if self
            .local
            .active_streams
            .get(&key)
            .is_some_and(|e| e.gen_id != gen_id)
        {
            return;
        }
        if self.valkey_conn.is_some() {
            if let Some(mut rec) = self
                .read_client_record(tenant_id, owner_key, client_id)
                .await
                && rec.active_gen == Some(gen_id)
            {
                if self
                    .local
                    .active_streams
                    .get(&key)
                    .is_some_and(|e| e.gen_id != gen_id)
                {
                    return;
                }
                rec.active_gen = None;
                rec.disconnected_at_ms = Some(now);
                self.write_client_record(
                    tenant_id,
                    owner_key,
                    client_id,
                    &rec,
                    Some(CLIENT_GRACE_TTL_SECS),
                )
                .await;
            }
            return;
        }

        let mem = self.mem_tenant(tenant_id);
        let mut guard = mem.clients.write().await;
        if self
            .local
            .active_streams
            .get(&key)
            .is_some_and(|e| e.gen_id != gen_id)
        {
            return;
        }
        if let Some(rec) = guard.get_mut(&(owner_key.to_string(), client_id.to_string()))
            && rec.active_gen == Some(gen_id)
        {
            rec.active_gen = None;
            rec.disconnected_at_ms = Some(now);
        }
    }

    pub fn disconnect_stream(
        &self,
        tenant_id: &str,
        owner_key: &str,
        client_id: &str,
        gen_id: Uuid,
    ) {
        let key = (
            tenant_id.to_string(),
            owner_key.to_string(),
            client_id.to_string(),
        );
        let removed_mine = self
            .local
            .active_streams
            .remove_if(&key, |_, v| v.gen_id == gen_id)
            .is_some();
        if !removed_mine {
            return;
        }
        self.local.subscriber_presence.remove(tenant_id);
        let now = now_ms();
        let bus = self.clone();
        let tenant = tenant_id.to_string();
        let owner = owner_key.to_string();
        let client = client_id.to_string();
        runtara_store_postgres::tenant_scope::spawn(async move {
            bus.mark_disconnected_if_gen(&tenant, &owner, &client, gen_id, now)
                .await;
        });
    }

    /// Disconnect synchronously in async context (deterministic for tests).
    pub async fn disconnect_stream_async(
        &self,
        tenant_id: &str,
        owner_key: &str,
        client_id: &str,
        gen_id: Uuid,
    ) {
        let key = (
            tenant_id.to_string(),
            owner_key.to_string(),
            client_id.to_string(),
        );
        let removed_mine = self
            .local
            .active_streams
            .remove_if(&key, |_, v| v.gen_id == gen_id)
            .is_some();
        if !removed_mine {
            return;
        }
        self.local.subscriber_presence.remove(tenant_id);
        let now = now_ms();
        self.mark_disconnected_if_gen(tenant_id, owner_key, client_id, gen_id, now)
            .await;
    }

    /// Test helper: force a client's `disconnected_at_ms` back in time to test
    /// 60s grace expiration without sleeping 60 seconds.
    #[cfg(test)]
    pub async fn test_expire_client_grace(
        &self,
        tenant_id: &str,
        owner_key: &str,
        client_id: &str,
    ) {
        if let Some(mut rec) = self
            .read_client_record(tenant_id, owner_key, client_id)
            .await
        {
            rec.active_gen = None;
            rec.disconnected_at_ms = Some(now_ms() - CLIENT_GRACE_MS - 1_000);
            self.write_client_record(
                tenant_id,
                owner_key,
                client_id,
                &rec,
                Some(CLIENT_GRACE_TTL_SECS),
            )
            .await;
        }
    }

    /// Test helper: expire all replay buffer entries older than 5 minutes.
    #[cfg(test)]
    pub async fn test_expire_replay_buffer(&self, tenant_id: &str) {
        let mem = self.mem_tenant(tenant_id);
        let mut replay = mem.replay.write().await;
        for ev in replay.iter_mut() {
            ev.time_ms = now_ms() - REPLAY_KEEP_MS - 1_000;
        }
    }
}

/// Match a `StoredLiveEvent` against a subscriber's active `topics` and user/team context,
/// producing at most ONE deduplicated `RenderedSseEvent` with `topics` = matched subset.
pub fn render_event_for_subscriber(
    event: &StoredLiveEvent,
    client_topics: &[String],
    user_id: &str,
    team_ids: &[String],
) -> Option<RenderedSseEvent> {
    if client_topics.is_empty() {
        return None;
    }

    let mut matched_topics: Vec<String> = Vec::new();
    let mut first_matched_scope: Option<Scope> = None;

    match &event.payload {
        LiveBusEventPayload::Resync => {
            matched_topics = client_topics.to_vec();
        }
        LiveBusEventPayload::RollupChanged { rollup } => {
            let expected = format!("rollup:{}", scope_key(&rollup.scope));
            for t in client_topics {
                if *t == expected {
                    matched_topics.push(t.clone());
                }
            }
        }
        LiveBusEventPayload::SpaceCreated {
            space,
            parent_ancestors,
        } => {
            for t in client_topics {
                match parse_topic(t) {
                    Some(ParsedTopic::Contents(scope)) if scope.cut.is_none() => {
                        if space.parent_id.as_deref() == Some(scope.space_id.as_str()) {
                            matched_topics.push(t.clone());
                        }
                    }
                    Some(ParsedTopic::ContentsDeep(scope))
                        if scope.cut.is_none()
                            && parent_ancestors.iter().any(|a| a == &scope.space_id) =>
                    {
                        matched_topics.push(t.clone());
                    }
                    _ => {}
                }
            }
        }
        LiveBusEventPayload::SpaceChanged {
            space,
            ancestors,
            prev_parent_id,
            prev_ancestors,
        } => {
            for t in client_topics {
                match parse_topic(t) {
                    Some(ParsedTopic::Contents(scope)) if scope.cut.is_none() => {
                        if space.id == scope.space_id
                            || space.parent_id.as_deref() == Some(scope.space_id.as_str())
                            || prev_parent_id.as_deref() == Some(scope.space_id.as_str())
                        {
                            matched_topics.push(t.clone());
                        }
                    }
                    Some(ParsedTopic::ContentsDeep(scope))
                        if scope.cut.is_none()
                            && (ancestors.iter().any(|a| a == &scope.space_id)
                                || prev_ancestors.iter().any(|a| a == &scope.space_id)) =>
                    {
                        matched_topics.push(t.clone());
                    }
                    _ => {}
                }
            }
        }
        LiveBusEventPayload::SpaceDeleted {
            space_id,
            parent_id,
            ancestors,
        } => {
            // A view of the space, or cut by it, is gone with it, cut or not;
            // a view of its parent or an ancestor lists it no more.
            for t in client_topics {
                let (scope, deep) = match parse_topic(t) {
                    Some(ParsedTopic::Contents(scope)) => (scope, false),
                    Some(ParsedTopic::ContentsDeep(scope)) => (scope, true),
                    _ => continue,
                };
                let of_it =
                    *space_id == scope.space_id || scope.cut.as_deref() == Some(space_id.as_str());
                let above_it = scope.cut.is_none()
                    && (*parent_id == scope.space_id
                        || (deep && ancestors.iter().any(|a| a == &scope.space_id)));
                if of_it || above_it {
                    matched_topics.push(t.clone());
                }
            }
        }
        LiveBusEventPayload::WorkflowChanged { scope_ctx, .. }
        | LiveBusEventPayload::WorkflowDeleted { scope_ctx, .. }
        | LiveBusEventPayload::ConnectionChanged { scope_ctx, .. }
        | LiveBusEventPayload::ConnectionDeleted { scope_ctx, .. } => {
            for t in client_topics {
                match parse_topic(t) {
                    Some(ParsedTopic::Contents(scope)) => {
                        if scope_ctx.matches_direct_contents(&scope.space_id, scope.cut.as_deref())
                        {
                            if first_matched_scope.is_none() {
                                first_matched_scope = Some(scope);
                            }
                            matched_topics.push(t.clone());
                        }
                    }
                    Some(ParsedTopic::ContentsDeep(scope))
                        if scope_ctx.in_scope(&scope.space_id, scope.cut.as_deref()) =>
                    {
                        if first_matched_scope.is_none() {
                            first_matched_scope = Some(scope);
                        }
                        matched_topics.push(t.clone());
                    }
                    _ => {}
                }
            }
        }
        LiveBusEventPayload::RunStarted { scope_ctx, .. } => {
            for t in client_topics {
                if let Some(ParsedTopic::Activity(scope)) = parse_topic(t)
                    && scope_ctx.in_scope(&scope.space_id, scope.cut.as_deref())
                {
                    matched_topics.push(t.clone());
                }
            }
        }
        LiveBusEventPayload::RunChanged { run, scope_ctx } => {
            for t in client_topics {
                match parse_topic(t) {
                    Some(ParsedTopic::Run(rid)) if rid == run.id => {
                        matched_topics.push(t.clone());
                    }
                    Some(ParsedTopic::Activity(scope))
                        if scope_ctx.in_scope(&scope.space_id, scope.cut.as_deref()) =>
                    {
                        matched_topics.push(t.clone());
                    }
                    _ => {}
                }
            }
        }
        LiveBusEventPayload::RunStep { run_id, .. }
        | LiveBusEventPayload::RunOutput { run_id, .. } => {
            for t in client_topics {
                if let Some(ParsedTopic::Run(rid)) = parse_topic(t)
                    && rid == *run_id
                {
                    matched_topics.push(t.clone());
                }
            }
        }
        LiveBusEventPayload::DecisionCreated { decision }
        | LiveBusEventPayload::DecisionAnswered { decision }
        | LiveBusEventPayload::DecisionClosed { decision } => {
            for t in client_topics {
                match parse_topic(t) {
                    Some(ParsedTopic::DecisionsMe) => {
                        if matches!(
                            &decision.assignee,
                            Some(DecisionAssigneeDto::Person { person_id, .. }) if person_id == user_id
                        ) {
                            matched_topics.push(t.clone());
                        }
                    }
                    Some(ParsedTopic::DecisionsTeam) => {
                        let matches_team = match &decision.assignee {
                            None => true,
                            Some(DecisionAssigneeDto::Team { team_id, .. }) => {
                                team_ids.iter().any(|tid| tid == team_id)
                            }
                            Some(DecisionAssigneeDto::Person { .. }) => false,
                        };
                        if matches_team {
                            matched_topics.push(t.clone());
                        }
                    }
                    Some(ParsedTopic::DecisionsAll) => {
                        matched_topics.push(t.clone());
                    }
                    _ => {}
                }
            }
        }
        LiveBusEventPayload::WaitingCount { .. } => {
            for t in client_topics {
                if matches!(parse_topic(t), Some(ParsedTopic::WaitingCount)) {
                    matched_topics.push(t.clone());
                }
            }
        }
        LiveBusEventPayload::AiToolConnected { .. } => {
            for t in client_topics {
                if matches!(parse_topic(t), Some(ParsedTopic::OnboardingAiTool)) {
                    matched_topics.push(t.clone());
                }
            }
        }
        LiveBusEventPayload::StartReceived { start } => {
            for t in client_topics {
                if let Some(ParsedTopic::Start(sid)) = parse_topic(t)
                    && sid == start.id
                {
                    matched_topics.push(t.clone());
                }
            }
        }
    }

    if matched_topics.is_empty() {
        return None;
    }

    let (event_type, data_value): (&'static str, Value) = match &event.payload {
        LiveBusEventPayload::Resync => ("resync", json!({ "topics": matched_topics })),
        LiveBusEventPayload::RollupChanged { rollup } => {
            ("rollup.changed", json!({ "rollup": rollup }))
        }
        LiveBusEventPayload::SpaceCreated { space, .. } => {
            ("space.created", json!({ "space": space }))
        }
        LiveBusEventPayload::SpaceChanged { space, .. } => {
            ("space.changed", json!({ "space": space }))
        }
        LiveBusEventPayload::SpaceDeleted {
            space_id,
            parent_id,
            ..
        } => (
            "space.deleted",
            json!({ "spaceId": space_id, "parentId": parent_id }),
        ),
        LiveBusEventPayload::WorkflowChanged {
            workflow,
            space_paths,
            ..
        } => {
            let mut wf = workflow.clone();
            if let Some(scope) = first_matched_scope.as_ref()
                && let Some(path) = space_paths.get(&scope.space_id)
            {
                wf.space_path = path.clone();
            }
            ("workflow.changed", json!({ "workflow": wf }))
        }
        LiveBusEventPayload::WorkflowDeleted { workflow_id, .. } => {
            ("workflow.deleted", json!({ "workflowId": workflow_id }))
        }
        LiveBusEventPayload::ConnectionChanged {
            connection,
            space_paths,
            used_by_placements,
            ..
        } => {
            let mut conn = connection.clone();
            if let Some(scope) = first_matched_scope.as_ref() {
                if let Some(path) = space_paths.get(&scope.space_id) {
                    conn.space_path = path.clone();
                }
                conn.used_by = used_by_placements
                    .iter()
                    .filter(|wf| wf.in_scope(&scope.space_id, scope.cut.as_deref()))
                    .count() as i64;
            }
            ("connection.changed", json!({ "connection": conn }))
        }
        LiveBusEventPayload::ConnectionDeleted { connection_id, .. } => (
            "connection.deleted",
            json!({ "connectionId": connection_id }),
        ),
        LiveBusEventPayload::RunStarted { run, .. } => ("run.started", json!({ "run": run })),
        LiveBusEventPayload::RunChanged { run, .. } => ("run.changed", json!({ "run": run })),
        LiveBusEventPayload::RunStep { run_id, step } => {
            ("run.step", json!({ "runId": run_id, "step": step }))
        }
        LiveBusEventPayload::RunOutput { run_id, output } => {
            ("run.output", json!({ "runId": run_id, "output": output }))
        }
        LiveBusEventPayload::DecisionCreated { decision } => {
            ("decision.created", json!({ "decision": decision }))
        }
        LiveBusEventPayload::DecisionAnswered { decision } => {
            ("decision.answered", json!({ "decision": decision }))
        }
        LiveBusEventPayload::DecisionClosed { decision } => {
            ("decision.closed", json!({ "decision": decision }))
        }
        LiveBusEventPayload::WaitingCount { snapshot } => (
            "waiting.count",
            json!({
                "me": snapshot.me(user_id),
                "team": snapshot.team(team_ids),
                "all": snapshot.all(),
            }),
        ),
        LiveBusEventPayload::AiToolConnected { state } => {
            ("onboarding.ai_tool.connected", json!({ "state": state }))
        }
        LiveBusEventPayload::StartReceived { start } => {
            ("start.received", json!({ "start": start }))
        }
    };

    let envelope = json!({
        "cursor": event.cursor,
        "type": event_type,
        "at": event.at.to_rfc3339(),
        "topics": matched_topics,
        "data": data_value,
    });
    let data_json = serde_json::to_string(&envelope).unwrap_or_default();

    Some(RenderedSseEvent {
        cursor: event.cursor.clone(),
        event_type,
        data_json,
    })
}

#[cfg(test)]
impl LiveEventBus {
    async fn set_client_disconnected_at_for_test(
        &self,
        tenant_id: &str,
        owner_key: &str,
        client_id: &str,
        disconnected_at_ms: i64,
    ) {
        let mem = self.mem_tenant(tenant_id);
        let mut clients = mem.clients.write().await;
        if let Some(rec) = clients.get_mut(&(owner_key.to_string(), client_id.to_string())) {
            rec.active_gen = None;
            rec.disconnected_at_ms = Some(disconnected_at_ms);
        }
    }

    async fn age_replay_events_for_test(&self, tenant_id: &str, age_ms: i64) {
        let mem = self.mem_tenant(tenant_id);
        let mut replay = mem.replay.write().await;
        for ev in replay.iter_mut() {
            ev.time_ms -= age_ms;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::dto::executions::{RunStatus, RunSummary};
    use crate::api::dto::onboarding::{AiTool, AiToolState, AiToolStatus};
    use crate::api::dto::spaces::{
        ConnectionSummary, Rollup, SpaceRef, StatusLabel, Tone, WorkflowSummary,
    };
    use crate::api::dto::triggers::PendingStart;
    use crate::api::services::workflow_runtime::{DecisionAnswerDto, DecisionDto, DecisionFactDto};

    fn make_scope_ctx(space_id: &str, ancestors: &[&str], tags: &[&str]) -> ScopeMatchInfo {
        let mut belongs_set: BTreeSet<String> = ancestors.iter().map(|s| s.to_string()).collect();
        belongs_set.insert(space_id.to_string());
        for t in tags {
            belongs_set.insert(t.to_string());
        }
        ScopeMatchInfo {
            space_id: space_id.to_string(),
            tags: tags.iter().map(|s| s.to_string()).collect(),
            belongs_set,
            prev_space_id: None,
            prev_belongs_set: BTreeSet::new(),
        }
    }

    fn dummy_status(text: &str) -> StatusLabel {
        StatusLabel {
            tone: Tone::Ok,
            text: text.to_string(),
        }
    }

    fn dummy_space(id: &str, parent_id: Option<&str>) -> Space {
        Space {
            id: id.to_string(),
            name: id.to_string(),
            slug: id.to_string(),
            parent_id: parent_id.map(str::to_string),
            dimension_id: None,
            path: vec![SpaceRef {
                id: id.to_string(),
                name: id.to_string(),
                slug: id.to_string(),
            }],
            icon: None,
            created_at: Utc::now(),
        }
    }

    fn dummy_workflow(id: &str, space_id: &str) -> WorkflowSummary {
        WorkflowSummary {
            id: id.to_string(),
            name: id.to_string(),
            slug: None,
            published_agent: None,
            space_id: space_id.to_string(),
            space_path: String::new(),
            tags: vec![],
            shares: vec![],
            owner: None,
            start: None,
            step_count: 1,
            needs_connection: None,
            samples_received: 0,
            last_run: None,
            latest_failed_run_id: None,
            status: dummy_status("Idle"),
            needs_attention: false,
            runs_today: 0,
            updated: Utc::now(),
        }
    }

    fn dummy_connection(id: &str, space_id: &str) -> ConnectionSummary {
        ConnectionSummary {
            id: id.to_string(),
            title: id.to_string(),
            app: "slack".to_string(),
            space_id: space_id.to_string(),
            space_path: String::new(),
            tags: vec![],
            shares: vec![],
            owner: None,
            used_by: 0,
            credentials: "ok".to_string(),
            health: dummy_status("Healthy"),
            needs_attention: false,
            status: "active".to_string(),
            valid_until: None,
        }
    }

    fn dummy_rollup(space_id: &str, cut: Option<&str>) -> Rollup {
        Rollup {
            scope: Scope {
                space_id: space_id.to_string(),
                cut: cut.map(str::to_string),
            },
            runs_today: 1,
            failing: 0,
            waiting: 0,
            running: 0,
            handoffs_today: 0,
            handoffs_since: None,
            workflows: 1,
            connections: 0,
            spaces: 1,
            series24h: vec![0; 24],
            hands_work_to: vec![],
            status: dummy_status("Idle"),
        }
    }

    fn dummy_run(id: &str, status: RunStatus) -> RunSummary {
        RunSummary {
            id: id.to_string(),
            workflow_id: "wf-1".to_string(),
            workflow_name: "WF 1".to_string(),
            space_id: Some("billing".to_string()),
            space_path: "Ops / Billing".to_string(),
            started_by: "manual".to_string(),
            started_by_user: None,
            started_at: Utc::now(),
            duration_ms: None,
            status,
            status_text: None,
            decision_id: None,
            run_label: None,
            termination_type: None,
        }
    }

    fn dummy_decision(id: &str, assignee: Option<DecisionAssigneeDto>) -> DecisionDto {
        DecisionDto {
            id: id.to_string(),
            request_id: id.to_string(),
            run_id: "run-1".to_string(),
            workflow_id: "wf-1".to_string(),
            workflow_name: "WF 1".to_string(),
            space_id: "billing".to_string(),
            space_path: "Ops / Billing".to_string(),
            question: "Approve?".to_string(),
            why: None,
            facts: vec![DecisionFactDto {
                label: "Amount".to_string(),
                value: "10".to_string(),
            }],
            question_key: "approve".to_string(),
            fact_values: BTreeMap::new(),
            warning: None,
            answer: DecisionAnswerDto::Choice {
                field: "choice".to_string(),
                options: vec![],
                default: json!("yes"),
            },
            bulk: false,
            assignee,
            deadline: None,
            asked_at: Utc::now(),
            status: "open".to_string(),
            answered: None,
            run_label: None,
            closure_reason: None,
        }
    }

    #[tokio::test]
    async fn monotonic_12_digit_cursors_isolated_per_tenant() {
        let bus = LiveEventBus::new(None);
        assert_eq!(bus.current_cursor("t-a").await, "000000000000");
        assert_eq!(bus.current_cursor("t-b").await, "000000000000");

        let a1 = bus.publish("t-a", LiveBusEventPayload::Resync).await;
        let a2 = bus.publish("t-a", LiveBusEventPayload::Resync).await;
        let b1 = bus.publish("t-b", LiveBusEventPayload::Resync).await;

        assert_eq!(a1, "000000000001");
        assert_eq!(a2, "000000000002");
        assert_eq!(b1, "000000000001");
        assert_eq!(bus.current_cursor("t-a").await, "000000000002");
        assert_eq!(bus.current_cursor("t-b").await, "000000000001");
    }

    #[test]
    fn parses_all_9_topic_families_plus_start_and_rejects_malformed() {
        let cases = [
            ("rollup:top", true),
            ("rollup:top~cut1", true),
            ("contents:ops", true),
            ("contents:ops~cut1", true),
            ("contents-deep:top", true),
            ("contents-deep:top~cut1", true),
            ("activity:ops~cut1", true),
            ("run:run-123", true),
            ("decisions:me", true),
            ("decisions:team", true),
            ("waiting-count", true),
            ("onboarding:ai-tool", true),
            ("start:trig-1", true),
            ("", false),
            ("rollup:", false),
            ("contents:a~b~c", false),
            ("unknown:top", false),
            ("run:", false),
            ("start:", false),
        ];
        for (raw, valid) in cases {
            assert_eq!(parse_topic(raw).is_some(), valid, "topic={raw}");
        }
    }

    #[test]
    fn ancestor_cut_fanout_dedup_and_scope_relative_fields() {
        let mut wf_paths = BTreeMap::new();
        wf_paths.insert("top".to_string(), "Ops / Billing".to_string());
        wf_paths.insert("ops".to_string(), "Billing".to_string());
        wf_paths.insert("billing".to_string(), "".to_string());

        let scope_ctx = make_scope_ctx("billing", &["top", "ops"], &["tag-eu"]);
        let wf_ev = StoredLiveEvent {
            seq: 1,
            cursor: "000000000001".to_string(),
            at: Utc::now(),
            time_ms: now_ms(),
            payload: LiveBusEventPayload::WorkflowChanged {
                workflow: dummy_workflow("wf-1", "billing"),
                space_paths: wf_paths,
                scope_ctx,
            },
        };

        // Client subscribed to BOTH contents:billing and contents-deep:top receives ONE event
        // with BOTH topics listed.
        let rendered = render_event_for_subscriber(
            &wf_ev,
            &[
                "contents-deep:top".to_string(),
                "contents:billing".to_string(),
                "contents:ops".to_string(),
            ],
            "u1",
            &[],
        )
        .expect("should match");
        assert_eq!(rendered.event_type, "workflow.changed");
        let json_val: Value = serde_json::from_str(&rendered.data_json).unwrap();
        assert_eq!(
            json_val["topics"],
            json!(["contents-deep:top", "contents:billing"])
        );
        // Scope-relative path for contents-deep:top (first sorted matching topic):
        assert_eq!(json_val["data"]["workflow"]["spacePath"], "Ops / Billing");

        // Connection with 2 usedBy workflows: one tagged tag-eu, one without tag-eu.
        let mut conn_paths = BTreeMap::new();
        conn_paths.insert("top".to_string(), "Ops".to_string());
        let conn_ev = StoredLiveEvent {
            seq: 2,
            cursor: "000000000002".to_string(),
            at: Utc::now(),
            time_ms: now_ms(),
            payload: LiveBusEventPayload::ConnectionChanged {
                connection: dummy_connection("c-1", "ops"),
                space_paths: conn_paths,
                used_by_placements: vec![
                    make_scope_ctx("billing", &["top", "ops"], &["tag-eu"]),
                    make_scope_ctx("billing", &["top", "ops"], &[]),
                ],
                scope_ctx: make_scope_ctx("ops", &["top"], &["tag-eu"]),
            },
        };
        let uncut =
            render_event_for_subscriber(&conn_ev, &["contents-deep:top".to_string()], "u1", &[])
                .unwrap();
        let cut = render_event_for_subscriber(
            &conn_ev,
            &["contents-deep:top~tag-eu".to_string()],
            "u1",
            &[],
        )
        .unwrap();
        let uncut_v: Value = serde_json::from_str(&uncut.data_json).unwrap();
        let cut_v: Value = serde_json::from_str(&cut.data_json).unwrap();
        assert_eq!(uncut_v["data"]["connection"]["usedBy"], 2);
        assert_eq!(cut_v["data"]["connection"]["usedBy"], 1);
    }

    #[test]
    fn per_subscriber_filtering_for_decisions_and_waiting_count() {
        let dec_me = StoredLiveEvent {
            seq: 1,
            cursor: "000000000001".to_string(),
            at: Utc::now(),
            time_ms: now_ms(),
            payload: LiveBusEventPayload::DecisionCreated {
                decision: dummy_decision(
                    "d1",
                    Some(DecisionAssigneeDto::Person {
                        person_id: "u1".to_string(),
                        name: "Alice".to_string(),
                    }),
                ),
            },
        };
        assert!(
            render_event_for_subscriber(&dec_me, &["decisions:me".to_string()], "u1", &[],)
                .is_some()
        );
        assert!(
            render_event_for_subscriber(&dec_me, &["decisions:me".to_string()], "u2", &[],)
                .is_none()
        );

        let dec_team = StoredLiveEvent {
            seq: 2,
            cursor: "000000000002".to_string(),
            at: Utc::now(),
            time_ms: now_ms(),
            payload: LiveBusEventPayload::DecisionAnswered {
                decision: dummy_decision(
                    "d2",
                    Some(DecisionAssigneeDto::Team {
                        team_id: "ops".to_string(),
                        team_name: "Ops".to_string(),
                    }),
                ),
            },
        };
        assert!(
            render_event_for_subscriber(
                &dec_team,
                &["decisions:team".to_string()],
                "u1",
                &["ops".to_string()],
            )
            .is_some()
        );
        assert!(
            render_event_for_subscriber(
                &dec_team,
                &["decisions:team".to_string()],
                "u1",
                &["sales".to_string()],
            )
            .is_none()
        );
        assert!(
            render_event_for_subscriber(
                &dec_team,
                &["decisions:all".to_string()],
                "u1",
                &["sales".to_string()],
            )
            .is_some()
        );

        let mut by_person = BTreeMap::new();
        by_person.insert("u1".to_string(), 2);
        let mut by_team = BTreeMap::new();
        by_team.insert("ops".to_string(), 3);
        let wc = StoredLiveEvent {
            seq: 3,
            cursor: "000000000003".to_string(),
            at: Utc::now(),
            time_ms: now_ms(),
            payload: LiveBusEventPayload::WaitingCount {
                snapshot: WaitingCountSnapshot {
                    unassigned: 4,
                    by_person,
                    by_team,
                },
            },
        };
        let rendered_u1 = render_event_for_subscriber(
            &wc,
            &["waiting-count".to_string()],
            "u1",
            &["ops".to_string()],
        )
        .unwrap();
        let v1: Value = serde_json::from_str(&rendered_u1.data_json).unwrap();
        assert_eq!(v1["data"], json!({ "me": 2, "team": 7, "all": 9 }));

        let rendered_u2 = render_event_for_subscriber(
            &wc,
            &["waiting-count".to_string()],
            "u2",
            &["sales".to_string()],
        )
        .unwrap();
        let v2: Value = serde_json::from_str(&rendered_u2.data_json).unwrap();
        assert_eq!(v2["data"], json!({ "me": 0, "team": 4, "all": 9 }));
    }

    #[test]
    fn a_closed_decision_reaches_whoever_it_was_asked_of() {
        let mut decision = dummy_decision(
            "d3",
            Some(DecisionAssigneeDto::Team {
                team_id: "ops".to_string(),
                team_name: "Ops".to_string(),
            }),
        );
        decision.status = "closed".to_string();
        decision.closure_reason = Some("expired".to_string());
        let closed = StoredLiveEvent {
            seq: 1,
            cursor: "000000000001".to_string(),
            at: Utc::now(),
            time_ms: now_ms(),
            payload: LiveBusEventPayload::DecisionClosed { decision },
        };
        let rendered = render_event_for_subscriber(
            &closed,
            &["decisions:team".to_string()],
            "u1",
            &["ops".to_string()],
        )
        .unwrap();
        let v: Value = serde_json::from_str(&rendered.data_json).unwrap();
        assert_eq!(v["type"], json!("decision.closed"));
        assert_eq!(v["data"]["decision"]["closureReason"], json!("expired"));
        assert!(
            render_event_for_subscriber(
                &closed,
                &["decisions:team".to_string()],
                "u1",
                &["sales".to_string()],
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn client_grace_60s_replay_5m_and_reconnect_detach() {
        let bus = LiveEventBus::new(None);
        let mut open1 = bus.open_stream("t1", "owner-1", "c1", None).await;
        assert!(!open1.resumed);

        bus.set_topics(
            "t1",
            "owner-1",
            "c1",
            vec!["onboarding:ai-tool".to_string()],
        )
        .await
        .unwrap();

        // Reconnect with same clientId immediately -> detaches open1!
        let open2 = bus
            .open_stream("t1", "owner-1", "c1", Some("000000000000"))
            .await;
        assert!(open2.resumed);
        assert_eq!(open2.topics, vec!["onboarding:ai-tool"]);
        assert!(open1.detach_rx.try_recv().is_ok());

        bus.disconnect_stream("t1", "owner-1", "c1", open2.gen_id);
        let c1 = bus
            .publish(
                "t1",
                LiveBusEventPayload::AiToolConnected {
                    state: AiToolState {
                        tool: Some(AiTool::Claude),
                        mcp_address: "https://example.test/mcp".to_string(),
                        status: AiToolStatus::Connected,
                        connected_at: None,
                    },
                },
            )
            .await;
        assert_eq!(c1, "000000000001");

        // Within 60s grace & 5m replay -> resumes!
        let open3 = bus
            .open_stream("t1", "owner-1", "c1", Some("000000000000"))
            .await;
        assert!(open3.resumed);
        assert_eq!(open3.replay_events.len(), 1);
        bus.disconnect_stream("t1", "owner-1", "c1", open3.gen_id);

        // Expire 60s grace -> resumed = false, topics wiped.
        bus.set_client_disconnected_at_for_test(
            "t1",
            "owner-1",
            "c1",
            now_ms() - CLIENT_GRACE_MS - 1,
        )
        .await;
        let open4 = bus
            .open_stream("t1", "owner-1", "c1", Some("000000000001"))
            .await;
        assert!(!open4.resumed);
        assert!(open4.topics.is_empty());

        // Subscribe again, age replay buffer beyond 5 minutes, and check stale cursor -> resumed = false.
        bus.set_topics(
            "t1",
            "owner-1",
            "c1",
            vec!["onboarding:ai-tool".to_string()],
        )
        .await
        .unwrap();
        let _c2 = bus
            .publish(
                "t1",
                LiveBusEventPayload::AiToolConnected {
                    state: AiToolState {
                        tool: Some(AiTool::Chatgpt),
                        mcp_address: "https://example.test/mcp".to_string(),
                        status: AiToolStatus::Connected,
                        connected_at: None,
                    },
                },
            )
            .await;
        bus.age_replay_events_for_test("t1", REPLAY_KEEP_MS + 1000)
            .await;
        let _c3 = bus
            .publish(
                "t1",
                LiveBusEventPayload::AiToolConnected {
                    state: AiToolState {
                        tool: Some(AiTool::Other),
                        mcp_address: "https://example.test/mcp".to_string(),
                        status: AiToolStatus::Connected,
                        connected_at: None,
                    },
                },
            )
            .await;
        bus.disconnect_stream("t1", "owner-1", "c1", open4.gen_id);

        let open5 = bus
            .open_stream("t1", "owner-1", "c1", Some("000000000001"))
            .await;
        assert!(!open5.resumed, "stale cursor outside 5m replay must reset");
        assert!(open5.topics.is_empty());
    }

    #[test]
    fn renders_remaining_sse_event_types_with_required_envelope_keys() {
        let scope = make_scope_ctx("top", &[], &[]);
        let payloads: Vec<(&'static str, Vec<String>, LiveBusEventPayload)> = vec![
            (
                "resync",
                vec!["rollup:top".into()],
                LiveBusEventPayload::Resync,
            ),
            (
                "rollup.changed",
                vec!["rollup:top".into()],
                LiveBusEventPayload::RollupChanged {
                    rollup: dummy_rollup("top", None),
                },
            ),
            (
                "space.created",
                vec!["contents:top".into()],
                LiveBusEventPayload::SpaceCreated {
                    space: dummy_space("sub", Some("top")),
                    parent_ancestors: vec!["top".into()],
                },
            ),
            (
                "space.changed",
                vec!["contents:top".into()],
                LiveBusEventPayload::SpaceChanged {
                    space: dummy_space("top", None),
                    ancestors: vec!["top".into()],
                    prev_parent_id: None,
                    prev_ancestors: vec![],
                },
            ),
            (
                "space.deleted",
                vec!["contents:top".into()],
                LiveBusEventPayload::SpaceDeleted {
                    space_id: "sub".into(),
                    parent_id: "top".into(),
                    ancestors: vec!["top".into()],
                },
            ),
            (
                "run.started",
                vec!["activity:top".into(), "run:r1".into()],
                LiveBusEventPayload::RunStarted {
                    run: dummy_run("r1", RunStatus::Running),
                    scope_ctx: scope.clone(),
                },
            ),
            (
                "run.changed",
                vec!["run:r1".into()],
                LiveBusEventPayload::RunChanged {
                    run: dummy_run("r1", RunStatus::Completed),
                    scope_ctx: scope,
                },
            ),
            (
                "run.step",
                vec!["run:r1".into()],
                LiveBusEventPayload::RunStep {
                    run_id: "r1".into(),
                    step: json!({"stepId": "s1", "status": "succeeded"}),
                },
            ),
            (
                "start.received",
                vec!["start:trig-1".into()],
                LiveBusEventPayload::StartReceived {
                    start: PendingStart {
                        id: "trig-1".into(),
                        space_id: "top".into(),
                        tags: vec![],
                        source: "webhook".into(),
                        name: "Order hook".into(),
                        app: None,
                        suggestion_id: None,
                        status: "received".into(),
                        payload: Some(json!({"hello": "world"})),
                        received_via: Some("https://example.test/hook".into()),
                        heading: "Sample received".into(),
                        value: "Order hook".into(),
                        value_action: None,
                        waiting_line: "Ready".into(),
                        secondary_action: None,
                        configuration: None,
                        created_at: Utc::now(),
                        updated_at: Utc::now(),
                    },
                },
            ),
        ];

        for (idx, (expected_type, topics, payload)) in payloads.into_iter().enumerate() {
            let ev = StoredLiveEvent {
                seq: (idx + 1) as u64,
                cursor: format_cursor((idx + 1) as u64),
                at: Utc::now(),
                time_ms: now_ms(),
                payload,
            };
            let rendered = render_event_for_subscriber(&ev, &topics, "u1", &[]).unwrap();
            assert_eq!(rendered.event_type, expected_type);
            let parsed: Value = serde_json::from_str(&rendered.data_json).unwrap();
            assert_eq!(parsed["type"], expected_type);
            assert_eq!(parsed["cursor"], format_cursor((idx + 1) as u64));
            assert!(parsed["at"].is_string());
            assert!(parsed["topics"].is_array());
            assert!(parsed["data"].is_object());
        }
    }

    /// The topics of `topics` that `payload` reaches.
    fn reached(payload: LiveBusEventPayload, topics: &[&str]) -> Vec<String> {
        let ev = StoredLiveEvent {
            seq: 1,
            cursor: format_cursor(1),
            at: Utc::now(),
            time_ms: now_ms(),
            payload,
        };
        let topics: Vec<String> = topics.iter().map(|t| t.to_string()).collect();
        render_event_for_subscriber(&ev, &topics, "u1", &[])
            .map(|rendered| {
                let parsed: Value = serde_json::from_str(&rendered.data_json).unwrap();
                serde_json::from_value(parsed["topics"].clone()).unwrap()
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_moved_space_reaches_the_views_it_left() {
        // `sub` moved from under `old` (below `top`) to under `new`.
        let topics = [
            "contents:old",
            "contents:new",
            "contents-deep:top",
            "contents-deep:old",
            "contents:elsewhere",
        ];
        let moved = LiveBusEventPayload::SpaceChanged {
            space: dummy_space("sub", Some("new")),
            ancestors: vec!["sub".into(), "new".into(), "top".into()],
            prev_parent_id: Some("old".into()),
            prev_ancestors: vec!["old".into(), "top".into()],
        };
        assert_eq!(
            reached(moved, &topics),
            vec![
                "contents:old",
                "contents:new",
                "contents-deep:top",
                "contents-deep:old"
            ]
        );
    }

    #[test]
    fn a_deleted_space_reaches_its_views_and_its_parents() {
        let topics = [
            "contents:sub",
            "contents:parent",
            "contents-deep:sub",
            "contents-deep:top",
            "contents:top",
            "contents:sub~x",
            "contents:other~sub",
            "contents:parent~x",
        ];
        let deleted = LiveBusEventPayload::SpaceDeleted {
            space_id: "sub".into(),
            parent_id: "parent".into(),
            ancestors: vec!["parent".into(), "top".into()],
        };
        assert_eq!(
            reached(deleted, &topics),
            vec![
                "contents:sub",
                "contents:parent",
                "contents-deep:sub",
                "contents-deep:top",
                "contents:sub~x",
                "contents:other~sub",
            ]
        );
    }

    #[tokio::test]
    async fn open_stream_assigns_unique_gen_ids_across_bus_instances() {
        let bus_a = LiveEventBus::new(None);
        let bus_b = LiveEventBus::new(None);

        let mut open_a = bus_a.open_stream("t1", "owner-1", "c1", None).await;
        let open_b = bus_b.open_stream("t1", "owner-1", "c1", None).await;
        assert_ne!(open_a.gen_id, open_b.gen_id);

        bus_a.detach_local_if_older("t1", "owner-1", "c1", open_b.gen_id);
        assert!(
            open_a.detach_rx.try_recv().is_ok(),
            "first stream on process A must detach when process B opens first stream"
        );
    }

    #[tokio::test]
    async fn cross_owner_same_tenant_client_id_is_isolated() {
        let bus = LiveEventBus::new(None);

        // Owner A opens stream "c1" and subscribes to onboarding:ai-tool.
        let mut open_a = bus.open_stream("t1", "owner-a", "c1", None).await;
        bus.set_topics(
            "t1",
            "owner-a",
            "c1",
            vec!["onboarding:ai-tool".to_string()],
        )
        .await
        .unwrap();

        // Owner B calling set_topics on Owner A's client_id must fail with UnknownClient.
        let err = bus
            .set_topics("t1", "owner-b", "c1", vec![])
            .await
            .expect_err("owner-b must not mutate owner-a's stream");
        assert!(matches!(err, LiveBusError::UnknownClient));

        // Owner A's topics remain intact.
        assert_eq!(
            open_a.active_topics.read().await.clone(),
            vec!["onboarding:ai-tool".to_string()]
        );

        // Owner B opening stream with the exact same client_id "c1" must NOT detach Owner A
        // and must NOT inherit Owner A's topics or resume state.
        let mut open_b = bus
            .open_stream("t1", "owner-b", "c1", Some("000000000000"))
            .await;
        assert!(!open_b.resumed);
        assert!(open_b.topics.is_empty());
        assert!(
            open_a.detach_rx.try_recv().is_err(),
            "owner-b opening c1 must not detach owner-a's c1"
        );

        // Owner B can manage its own stream independently.
        bus.set_topics("t1", "owner-b", "c1", vec!["waiting-count".to_string()])
            .await
            .unwrap();
        assert_eq!(
            open_a.active_topics.read().await.clone(),
            vec!["onboarding:ai-tool".to_string()]
        );
        assert_eq!(
            open_b.active_topics.read().await.clone(),
            vec!["waiting-count".to_string()]
        );

        // Stale disconnect for an older generation must not clobber a newer open stream.
        let open_a2 = bus.open_stream("t1", "owner-a", "c1", None).await;
        bus.disconnect_stream_async("t1", "owner-a", "c1", open_a.gen_id)
            .await;
        bus.set_topics(
            "t1",
            "owner-a",
            "c1",
            vec!["onboarding:ai-tool".to_string()],
        )
        .await
        .expect("disconnect of superseded gen must not clobber open_a2");
        assert!(open_b.detach_rx.try_recv().is_err());
        bus.disconnect_stream_async("t1", "owner-a", "c1", open_a2.gen_id)
            .await;
        bus.disconnect_stream_async("t1", "owner-b", "c1", open_b.gen_id)
            .await;
    }

    #[tokio::test]
    async fn has_live_clients_tracks_active_and_grace_clients() {
        let bus = LiveEventBus::new(None);
        assert!(!bus.has_live_clients("t1").await);
        assert!(!bus.has_live_clients("t2").await);

        let open = bus.open_stream("t1", "owner-a", "c1", None).await;
        assert!(bus.has_live_clients("t1").await);
        assert!(!bus.has_live_clients("t2").await);

        // Immediately after disconnect the client is still inside the 60s grace window.
        bus.disconnect_stream_async("t1", "owner-a", "c1", open.gen_id)
            .await;
        assert!(bus.has_live_clients("t1").await);

        // Expire the grace window and confirm the tenant reports no live clients.
        {
            let mem = bus.mem_tenant("t1");
            let mut guard = mem.clients.write().await;
            if let Some(rec) = guard.get_mut(&("owner-a".to_string(), "c1".to_string())) {
                rec.disconnected_at_ms = Some(now_ms() - CLIENT_GRACE_MS - 1_000);
            }
        }
        assert!(!bus.has_live_clients("t1").await);
    }

    #[tokio::test]
    async fn schedule_workflow_changed_coalesces_burst_with_trailing_edge() {
        use std::sync::atomic::AtomicUsize;

        let bus = LiveEventBus::new(None);
        let calls = Arc::new(AtomicUsize::new(0));
        let interval = Duration::from_millis(40);

        // Burst of 25 rapid run events for the same (tenant, workflow).
        for _ in 0..25 {
            let c = Arc::clone(&calls);
            bus.schedule_workflow_changed("t1", "wf-1", interval, move || {
                let c = Arc::clone(&c);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
        }

        // Wait long enough for leading + trailing edge to complete.
        tokio::time::sleep(Duration::from_millis(120)).await;
        let count = calls.load(Ordering::SeqCst);
        assert!(
            (1..=2).contains(&count),
            "expected burst of 25 events to coalesce into 1–2 projections, got {count}"
        );

        // Once idle past min_interval, a new event triggers another projection.
        let c = Arc::clone(&calls);
        bus.schedule_workflow_changed("t1", "wf-1", interval, move || {
            let c = Arc::clone(&c);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(calls.load(Ordering::SeqCst), count + 1);
    }

    #[test]
    fn workflow_and_connection_deleted_match_contents_and_emit_expected_payloads() {
        let wf_deleted = StoredLiveEvent {
            seq: 1,
            cursor: "000000000001".to_string(),
            at: Utc::now(),
            time_ms: now_ms(),
            payload: LiveBusEventPayload::WorkflowDeleted {
                workflow_id: "wf-gone".to_string(),
                scope_ctx: make_scope_ctx("billing", &["top", "ops"], &["tag-eu"]),
            },
        };

        let rendered_wf = render_event_for_subscriber(
            &wf_deleted,
            &[
                "contents-deep:top".to_string(),
                "contents:billing".to_string(),
                "contents:ops".to_string(),
                "contents-deep:top~tag-eu".to_string(),
                "contents:other".to_string(),
            ],
            "u1",
            &[],
        )
        .expect("workflow.deleted should match contents and contents-deep");
        assert_eq!(rendered_wf.event_type, "workflow.deleted");
        let wf_json: Value = serde_json::from_str(&rendered_wf.data_json).unwrap();
        assert_eq!(
            wf_json["topics"],
            json!([
                "contents-deep:top",
                "contents:billing",
                "contents-deep:top~tag-eu"
            ])
        );
        assert_eq!(wf_json["data"], json!({ "workflowId": "wf-gone" }));

        let conn_deleted = StoredLiveEvent {
            seq: 2,
            cursor: "000000000002".to_string(),
            at: Utc::now(),
            time_ms: now_ms(),
            payload: LiveBusEventPayload::ConnectionDeleted {
                connection_id: "conn-gone".to_string(),
                scope_ctx: make_scope_ctx("ops", &["top"], &[]),
            },
        };

        assert!(
            render_event_for_subscriber(
                &conn_deleted,
                &["contents:billing".to_string()],
                "u1",
                &[]
            )
            .is_none()
        );
        let rendered_conn = render_event_for_subscriber(
            &conn_deleted,
            &["contents-deep:top".to_string(), "contents:ops".to_string()],
            "u1",
            &[],
        )
        .expect("connection.deleted should match contents and contents-deep");
        assert_eq!(rendered_conn.event_type, "connection.deleted");
        let conn_json: Value = serde_json::from_str(&rendered_conn.data_json).unwrap();
        assert_eq!(
            conn_json["topics"],
            json!(["contents-deep:top", "contents:ops"])
        );
        assert_eq!(conn_json["data"], json!({ "connectionId": "conn-gone" }));
    }
}
