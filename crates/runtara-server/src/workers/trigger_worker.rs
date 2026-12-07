//! Trigger Worker
//!
//! Consumes trigger events from Valkey streams and executes workflows.
//! This replaces the DB-polling native_worker with stream-based execution.

use std::sync::Arc;
use std::time::{Duration, Instant};

use opentelemetry::KeyValue;
use sqlx::PgPool;
use tracing::{debug, error, info, instrument, warn};
use uuid::Uuid;

use crate::api::dto::trigger_event::TriggerEvent;
use crate::api::repositories::workflows::WorkflowRepository;
use crate::observability::metrics;
use crate::product_events::{ActorType, EventSource, EventType, ProductEvent, ProductEventSink};
use crate::runtime_client::RuntimeClient;
use crate::shutdown::ShutdownSignal;
use crate::valkey::ValkeyConfig;
use crate::valkey::client::ValkeyClient;
use crate::valkey::events::ValkeyEvent;
use crate::valkey::stream::{StreamAcker, StreamConsumer};
use crate::workers::execution_engine::{DetachedExecution, ExecutionEngine, ExecutionError};
use crate::workers::execution_outbox::{DurableLaunchClaim, ExecutionOutbox};

/// Operational per-worker concurrency pools, observed as a single process
/// total. A pool is added for each worker as it starts ([`Self::add`]), and
/// counted while the worker holds it: one whose tenant is removed drops out.
#[derive(Debug, Clone)]
pub struct TriggerPermits {
    per_worker_limit: usize,
    pools: Arc<std::sync::Mutex<Vec<std::sync::Weak<tokio::sync::Semaphore>>>>,
}

impl TriggerPermits {
    pub fn new(per_worker_limit: usize) -> Self {
        let permits = Self {
            per_worker_limit,
            pools: Arc::default(),
        };
        if let Some(metrics) = metrics() {
            observe_trigger_pools(metrics.meter(), permits.pools.clone(), per_worker_limit);
        }
        permits
    }

    /// A pool for one more worker.
    pub fn add(&self) -> Arc<tokio::sync::Semaphore> {
        let pool = Arc::new(tokio::sync::Semaphore::new(self.per_worker_limit));
        let mut pools = self
            .pools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pools.retain(|pool| pool.strong_count() > 0);
        pools.push(Arc::downgrade(&pool));
        pool
    }
}

fn observe_trigger_pools(
    meter: &opentelemetry::metrics::Meter,
    pools: Arc<std::sync::Mutex<Vec<std::sync::Weak<tokio::sync::Semaphore>>>>,
    per_worker_limit: usize,
) {
    for (name, capacity) in [
        ("runtara.pipeline.pool.usage", false),
        ("runtara.pipeline.pool.capacity", true),
    ] {
        let pools = pools.clone();
        meter
            .i64_observable_up_down_counter(name)
            .with_unit("{permit}")
            .with_callback(move |observer| {
                let mut total = 0;
                let mut active = false;
                let pools = pools
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                for pool in pools.iter().filter_map(|pool| pool.upgrade()) {
                    active = true;
                    total += if capacity {
                        per_worker_limit
                    } else {
                        per_worker_limit.saturating_sub(pool.available_permits())
                    };
                }
                if active {
                    observer.observe(total as i64, &[KeyValue::new("pool", "trigger")]);
                }
            })
            .build();
    }
}

/// Stable terminal reason for a stream entry that predates durable source
/// admission, or was written by a producer that bypassed it.
const MISSING_DURABLE_REQUEST_ID: &str = "missing_durable_request_id";

/// Result of processing a trigger event
#[derive(Debug)]
enum ProcessResult {
    /// Event processed successfully - ACK it
    Success,
    /// A prior delivery already started this instance - ACK without repeating
    /// start/fired analytics.
    Deduplicated,
    /// Event failed permanently - ACK it to prevent infinite retries
    PermanentFailure(String),
    /// The workflow cannot run as authored, or calls an agent the tenant may
    /// not use. ACKed like a permanent failure, but recorded as an
    /// author-facing outcome rather than a system fault so it does not raise
    /// alerts every time someone runs an unfinished workflow.
    NotRunnable(String),
    /// Event should be retried later - DON'T ACK (stays in PEL). When the
    /// reason is a compile the event is waiting on, that compile is named so
    /// the event can be retried as soon as it finishes.
    RetryLater(String, Option<PendingCompile>),
    /// A different trigger worker owns the durable Environment handoff. Keep
    /// this PEL entry without applying the ordinary retry cap: its short lease
    /// will either complete, expire and recover, or become an accepted launch.
    HandoffInProgress(String),
}

/// The compile a not-yet-runnable event is waiting on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingCompile {
    workflow_id: String,
    version: i32,
}

/// Retrying an event as soon as the compile it waits on finishes, rather
/// than only when its stream entry has idled for `pending_retry_delay_ms`.
#[derive(Debug, Clone)]
struct CompileWake {
    redis_url: String,
    /// How long one wake waits for the compile. It stays well inside the
    /// ordinary retry delay, so the woken attempt is over before XAUTOCLAIM
    /// would hand the same entry out again; a compile that takes longer is
    /// left to that ordinary retry.
    budget: Duration,
}

impl CompileWake {
    fn new(redis_url: String, pending_retry_delay_ms: u64) -> Option<Self> {
        let budget = Duration::from_millis(pending_retry_delay_ms / 2);
        (!budget.is_zero()).then_some(Self { redis_url, budget })
    }
}

/// What every event task of one worker shares.
#[derive(Clone)]
struct EventContext {
    acker: StreamAcker,
    engine: Arc<ExecutionEngine>,
    outbox: Arc<ExecutionOutbox>,
    handoff_owner: String,
    max_retries: u64,
    event_sink: ProductEventSink,
    permits: Arc<tokio::sync::Semaphore>,
    compile_wake: Option<CompileWake>,
}

impl EventContext {
    /// Processes one event under a permit of the worker's pool.
    async fn process(&self, entry_id: &str, event: &ValkeyEvent, is_retry: bool, woken: bool) {
        // The semaphore is never closed, so acquire cannot fail.
        let _permit = self
            .permits
            .clone()
            .acquire_owned()
            .await
            .expect("trigger event semaphore closed");
        let _hold = runtara_environment::pipeline_metrics::PipelineMetrics::global()
            .map(|metrics| metrics.hold("trigger"));
        process_event(self, entry_id, event, is_retry, woken).await;
    }

    /// Retries `entry_id` once `compile` finishes, if it finishes within the
    /// wake's budget. Each delivery is woken at most once: an event that is
    /// still not runnable after its wake waits for the ordinary retry.
    fn wake_after_compile(
        &self,
        tenant_id: &str,
        compile: PendingCompile,
        entry_id: &str,
        event: &ValkeyEvent,
    ) {
        let Some(wake) = self.compile_wake.clone() else {
            return;
        };
        let context = self.clone();
        let tenant_id = tenant_id.to_string();
        let entry_id = entry_id.to_string();
        let event = event.clone();
        tokio::spawn(runtara_store_postgres::tenant_scope::inherit(async move {
            match crate::workers::compilation_worker::wait_for_compilation(
                &wake.redis_url,
                &tenant_id,
                &compile.workflow_id,
                compile.version,
                wake.budget,
            )
            .await
            {
                Ok(true) => {
                    // Boxed: this future is part of `process_event`'s own.
                    let retry: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
                        Box::pin(
                            async move { context.process(&entry_id, &event, true, true).await },
                        );
                    retry.await;
                }
                // Not done within the budget: the ordinary retry has it.
                Ok(false) => {}
                Err(e) => {
                    debug!(entry_id = %entry_id, error = %e, "Could not wait for the compile; leaving the event to the ordinary retry");
                }
            }
        }));
    }
}

/// Configuration for the trigger worker
#[derive(Debug, Clone)]
pub struct TriggerWorkerConfig {
    /// Tenant ID (from TENANT_ID env var)
    pub tenant_id: String,
    /// Maximum events to read per batch
    pub batch_size: usize,
    /// Block timeout in milliseconds when waiting for events
    pub block_timeout_ms: usize,
    /// Minimum idle time (ms) before pending events can be reclaimed for retry.
    /// Events that fail with NotCompiled will be retried after this delay.
    /// Default: 10000 (10 seconds)
    pub pending_retry_delay_ms: u64,
    /// Maximum pending events to claim per iteration
    /// Default: 5
    pub pending_batch_size: usize,
    /// Maximum number of retries before giving up on an event
    /// Default: 5 (5 retries * 10s = ~50 seconds)
    pub max_retries: u64,
}

impl Default for TriggerWorkerConfig {
    fn default() -> Self {
        Self {
            tenant_id: std::env::var("TENANT_ID").unwrap_or_else(|_| "default".to_string()),
            batch_size: 10,
            block_timeout_ms: 5000,
            pending_retry_delay_ms: std::env::var("TRIGGER_PENDING_RETRY_DELAY_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10_000), // 10 seconds
            pending_batch_size: std::env::var("TRIGGER_PENDING_BATCH_SIZE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(5),
            max_retries: std::env::var("TRIGGER_MAX_RETRIES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(5), // 5 retries = ~50 seconds at 10s interval
        }
    }
}

/// Background worker that consumes trigger events from Valkey streams
/// and executes workflows using the ExecutionEngine.
#[instrument(skip(pool, runtime_client, valkey_config, shutdown, event_sink))]
#[allow(clippy::too_many_arguments)]
pub async fn run(
    pool: PgPool,
    runtime_client: Option<Arc<RuntimeClient>>,
    valkey_config: ValkeyConfig,
    worker_config: TriggerWorkerConfig,
    shutdown: ShutdownSignal,
    event_sink: ProductEventSink,
    event_permits: Arc<tokio::sync::Semaphore>,
) {
    let worker_id = format!("trigger-worker-{}", Uuid::new_v4());
    let tenant_id = worker_config.tenant_id.clone();

    info!(
        worker_id = %worker_id,
        tenant_id = %tenant_id,
        "Starting trigger worker"
    );

    // Connect to Valkey
    let client = match ValkeyClient::new(valkey_config.clone()).await {
        Ok(client) => client,
        Err(e) => {
            error!(error = %e, "Failed to connect to Valkey, trigger worker will not start");
            return;
        }
    };

    // Create stream consumer for trigger events
    let connection = client.get_connection();
    let stream_key = valkey_config.trigger_stream_key(&tenant_id);

    info!(
        worker_id = %worker_id,
        tenant_id = %tenant_id,
        stream_key = %stream_key,
        consumer_group = %valkey_config.trigger_consumer_group,
        "Trigger worker consuming from stream"
    );

    let mut consumer = StreamConsumer::new(
        connection,
        stream_key.clone(),
        valkey_config.trigger_consumer_group.clone(),
        worker_id.clone(),
    );

    // Initialize consumer group
    if let Err(e) = consumer.initialize_consumer_group().await {
        error!(error = %e, "Failed to initialize consumer group, trigger worker will not start");
        return;
    }

    // Shared so a batch can be processed concurrently. Starting an instance is
    // almost entirely waiting — roughly eighteen database round trips — so a
    // serial loop over a batch leaves the machine idle between them. The
    // consumer itself is only touched for short Valkey calls (ack, delivery
    // count), so it sits behind a mutex held for microseconds while the slow
    // part of each event runs outside it.
    let consumer = Arc::new(tokio::sync::Mutex::new(consumer));
    // Each worker owns its operational semaphore; OTEL observes the aggregate.

    info!(
        worker_id = %worker_id,
        stream_key = %stream_key,
        consumer_group = %valkey_config.trigger_consumer_group,
        pending_retry_delay_ms = worker_config.pending_retry_delay_ms,
        max_retries = worker_config.max_retries,
        "Trigger worker listening for events"
    );

    // Create execution engine (wrapped in Arc for sharing across spawned tasks)
    let workflow_repo = Arc::new(WorkflowRepository::new(pool.clone()));
    let engine = Arc::new(ExecutionEngine::new(
        pool.clone(),
        workflow_repo,
        runtime_client,
        None, // trigger_stream not needed for the trigger worker
        event_sink.clone(),
    ));
    // The worker fences every new stream event against the server-owned
    // deadline before it can ask Environment for a durable launch. This is a
    // separate database from Environment, so source admission stays here
    // until Environment's lifecycle observer releases it.
    let outbox = Arc::new(ExecutionOutbox::new(pool.clone()));

    // Acknowledging through the consumer would hold its mutex across the XACK
    // round trip, serialising every event in a fanned-out batch on one lock.
    // This handle shares the same multiplexed connection and needs no lock.
    let acker = consumer.lock().await.acker();

    let context = EventContext {
        acker,
        engine,
        outbox,
        handoff_owner: worker_id.clone(),
        max_retries: worker_config.max_retries,
        event_sink,
        permits: event_permits,
        compile_wake: CompileWake::new(
            valkey_config.connection_url(),
            worker_config.pending_retry_delay_ms,
        ),
    };

    // Track the start ID for XAUTOCLAIM pagination
    let mut autoclaim_start_id = "0-0".to_string();

    // Main event processing loop - two phases:
    // 1. Process pending events (retries) using XAUTOCLAIM
    // 2. Process new events using XREADGROUP
    loop {
        if shutdown.is_shutting_down() {
            info!(worker_id = %worker_id, "Trigger worker exiting on shutdown signal");
            return;
        }

        // PHASE 1: Process pending events (retries)
        // These are events that weren't ACKed (e.g., NotCompiled errors)
        let claimed = {
            let mut guard = consumer.lock().await;
            guard
                .claim_pending_events(
                    worker_config.pending_retry_delay_ms,
                    worker_config.pending_batch_size,
                    &autoclaim_start_id,
                )
                .await
        };
        match claimed {
            Ok((pending_events, next_start_id)) => {
                autoclaim_start_id = next_start_id;

                let mut tasks = tokio::task::JoinSet::new();
                for (entry_id, valkey_event) in pending_events {
                    let context = context.clone();
                    tasks.spawn(runtara_store_postgres::tenant_scope::inherit(async move {
                        context.process(&entry_id, &valkey_event, true, false).await;
                    }));
                }
                while let Some(joined) = tasks.join_next().await {
                    if let Err(e) = joined {
                        error!(error = %e, "Trigger retry task panicked");
                    }
                }
            }
            Err(e) if is_consumer_group_missing(&e) => {
                warn!(error = %e, "Trigger consumer group missing (Valkey restarted?)");
                recreate_consumer_group(&mut *consumer.lock().await, &mut autoclaim_start_id).await;
            }
            Err(e) => {
                // Log but continue to process new events
                warn!(error = %e, "Failed to claim pending events");
            }
        }

        // PHASE 2: Process new events
        // Bind before matching: a guard held in the match scrutinee lives for the
        // whole match, so the spawned tasks below would wait on a lock this loop
        // is still holding while it waits for them — a deadlock.
        //
        // The read also races shutdown. `block_timeout_ms` defaults to the same
        // 5s as the intake grace, so a worker that only noticed the flag at the
        // top of the loop would routinely still be inside this call when the
        // grace expired.
        //
        // Abandoning an in-flight XREADGROUP is safe here in a way it would not
        // be for a destructive pop: anything the server had already delivered is
        // in this consumer's PEL, and PHASE 1 above reclaims it via XAUTOCLAIM
        // on the next process. No event is lost, only delayed.
        let read = {
            let mut guard = consumer.lock().await;
            tokio::select! {
                biased;
                _ = shutdown.clone().wait() => None,
                read = guard.read_events(worker_config.block_timeout_ms, worker_config.batch_size) => Some(read),
            }
        };
        let Some(read) = read else {
            info!(worker_id = %worker_id, "Trigger worker exiting on shutdown signal");
            return;
        };
        match read {
            Ok(events) => {
                let mut tasks = tokio::task::JoinSet::new();
                for (entry_id, valkey_event) in events {
                    let context = context.clone();
                    tasks.spawn(runtara_store_postgres::tenant_scope::inherit(async move {
                        context
                            .process(&entry_id, &valkey_event, false, false)
                            .await;
                    }));
                }
                while let Some(joined) = tasks.join_next().await {
                    if let Err(e) = joined {
                        error!(error = %e, "Trigger event task panicked");
                    }
                }
            }
            Err(e) if is_consumer_group_missing(&e) => {
                warn!(error = %e, "Trigger consumer group missing (Valkey restarted?)");
                recreate_consumer_group(&mut *consumer.lock().await, &mut autoclaim_start_id).await;
            }
            Err(e) => {
                error!(error = %e, "Error reading from Valkey stream, retrying in 5 seconds");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

/// How long a consumer with nothing pending may be idle before it is taken
/// to be a worker that is gone, and removed from the group.
pub const CONSUMER_IDLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(60 * 60);
/// How often the group's consumers are looked at.
const CONSUMERS_LOOKED_AT_EVERY: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Removes from `group` on `stream` the consumers that hold nothing pending
/// and have been idle past `idle_limit`: workers that stopped, whose names
/// are never used again (each worker has a new one). One with entries
/// pending is left; another worker claims them, and then it goes.
pub async fn forget_dead_consumers(
    manager: &redis::aio::ConnectionManager,
    stream: &str,
    group: &str,
    idle_limit: std::time::Duration,
) -> Result<usize, redis::RedisError> {
    let mut conn = manager.clone();
    let consumers: Vec<std::collections::HashMap<String, redis::Value>> = redis::cmd("XINFO")
        .arg("CONSUMERS")
        .arg(stream)
        .arg(group)
        .query_async(&mut conn)
        .await?;
    let number = |value: Option<&redis::Value>| match value {
        Some(redis::Value::Int(n)) => *n,
        _ => -1,
    };
    let mut forgotten = 0;
    for consumer in consumers {
        let Some(redis::Value::BulkString(name)) = consumer.get("name") else {
            continue;
        };
        let name = String::from_utf8_lossy(name).into_owned();
        // `inactive` (Valkey 7.2+) is since its last successful read, -1 for
        // one that never read anything; `idle` since its last interaction of
        // any kind.
        let idle = match number(consumer.get("inactive")) {
            -1 => number(consumer.get("idle")),
            inactive => inactive,
        };
        if number(consumer.get("pending")) == 0 && idle >= idle_limit.as_millis() as i64 {
            let _: i64 = redis::cmd("XGROUP")
                .arg("DELCONSUMER")
                .arg(stream)
                .arg(group)
                .arg(&name)
                .query_async(&mut conn)
                .await?;
            forgotten += 1;
        }
    }
    Ok(forgotten)
}

/// Removes the trigger groups' dead consumers, every ten minutes, on one
/// engine at a time (`trigger-consumers:<tenant>`), until shutdown.
pub async fn keep_consumers_tidy(
    manager: redis::aio::ConnectionManager,
    streams: Vec<(String, String)>,
    group: String,
    shutdown: ShutdownSignal,
) {
    let leases: Vec<(String, crate::peers::singleton::Singleton)> = streams
        .into_iter()
        .map(|(tenant, stream)| {
            let lease = crate::peers::singleton::Singleton::start(
                manager.clone(),
                format!("trigger-consumers:{tenant}"),
                crate::peers::engine_id(),
                std::time::Duration::from_secs(60),
                shutdown.clone(),
            );
            (stream, lease)
        })
        .collect();
    loop {
        tokio::select! {
            _ = tokio::time::sleep(CONSUMERS_LOOKED_AT_EVERY) => {}
            _ = shutdown.clone().wait() => return,
        }
        for (stream, lease) in &leases {
            if !lease.is_held() {
                continue;
            }
            match forget_dead_consumers(&manager, stream, &group, CONSUMER_IDLE_LIMIT).await {
                Ok(0) => {}
                Ok(forgotten) => {
                    info!(stream = %stream, forgotten, "Removed trigger consumers of workers that are gone")
                }
                Err(e) => {
                    warn!(stream = %stream, error = %e, "Could not look at the trigger consumers")
                }
            }
        }
    }
}

/// `true` when Valkey replied `NOGROUP` — the stream/consumer group is gone, as after a restart that lost its dataset.
fn is_consumer_group_missing(err: &redis::RedisError) -> bool {
    err.code() == Some("NOGROUP")
}

/// Rebuilds the consumer group after a Valkey restart dropped it; the cursor resets because the new group's PEL is empty.
async fn recreate_consumer_group(consumer: &mut StreamConsumer, autoclaim_start_id: &mut String) {
    match consumer.initialize_consumer_group().await {
        Ok(()) => {
            *autoclaim_start_id = "0-0".to_string();
            info!("Trigger consumer group re-established after Valkey restart");
        }
        Err(e) => {
            error!(error = %e, "Failed to re-create consumer group, retrying in 5 seconds");
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}

/// How many events of one batch a trigger worker starts at once.
///
/// Starting an instance is dominated by waiting — the trigger lookup, the
/// compilation check, then creating and launching the instance, roughly
/// eighteen database round trips. Doing that one event at a time leaves the
/// machine idle between round trips, which is what capped intake. This is the
/// same shape of fix the wake scheduler already carries.
///
/// `RUNTARA_TRIGGER_CONCURRENCY`, defaulting to eight per core within sane
/// bounds. Raising the *worker* count instead does not help: workers share one
/// consumer group and contend, and the pending-entry autoclaim between them
/// makes it actively worse.
pub fn trigger_concurrency() -> usize {
    std::env::var("RUNTARA_TRIGGER_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get().saturating_mul(8))
                .unwrap_or(8)
        })
        .clamp(1, 512)
}

/// Process a single event from the stream. `woken` marks the attempt a
/// [`EventContext::wake_after_compile`] made, which does not wake again.
async fn process_event(
    context: &EventContext,
    entry_id: &str,
    valkey_event: &ValkeyEvent,
    is_retry: bool,
    woken: bool,
) {
    let EventContext {
        acker,
        engine,
        outbox,
        handoff_owner,
        max_retries,
        event_sink,
        ..
    } = context;
    let max_retries = *max_retries;
    // Parse TriggerEvent from the stream data
    let trigger_event = match parse_trigger_event(valkey_event) {
        Ok(event) => event,
        Err(e) => {
            warn!(
                entry_id = %entry_id,
                error = %e,
                "Failed to parse trigger event, acknowledging and skipping"
            );
            // Acknowledge malformed events to prevent reprocessing
            if let Err(ack_err) = acker.acknowledge_event(entry_id).await {
                error!(entry_id = %entry_id, error = %ack_err, "Failed to ACK malformed event");
            }
            return;
        }
    };

    let retry_suffix = if is_retry { " (retry)" } else { "" };
    info!(
        entry_id = %entry_id,
        instance_id = %trigger_event.instance_id,
        workflow_id = %trigger_event.workflow_id,
        trigger_type = %trigger_event.trigger_type(),
        is_retry = is_retry,
        "Processing trigger event{}",
        retry_suffix
    );

    let telemetry = metrics().map(|metrics| (metrics, Instant::now()));

    // Process the trigger event
    let process_result =
        process_trigger_event(engine.clone(), outbox, handoff_owner, &trigger_event).await;

    let duration_ms = telemetry
        .as_ref()
        .map(|(_, start)| start.elapsed().as_millis() as u64);

    // Record metrics
    if let Some((m, process_start)) = telemetry {
        let duration = process_start.elapsed().as_secs_f64();
        let tenant = crate::observability::tenant_attribute(&trigger_event.tenant_id);
        let mut attributes = vec![KeyValue::new("trigger_type", trigger_event.trigger_type())];
        attributes.extend(tenant.clone());
        m.trigger_events_total.add(1, &attributes);
        // Duration is a histogram: workflow_id would multiply its buckets per
        // workflow, exploding series count. Keep only low-cardinality labels;
        // per-workflow timing belongs in traces. The tenant is added only
        // where an operator asked for it (`RUNTARA_METRICS_TENANT_LABEL`).
        let status = match &process_result {
            ProcessResult::Success => "success",
            ProcessResult::Deduplicated => "deduplicated",
            ProcessResult::PermanentFailure(_) => "permanent_failure",
            ProcessResult::NotRunnable(_) => "not_runnable",
            ProcessResult::RetryLater(..) => "retry_later",
            ProcessResult::HandoffInProgress(_) => "handoff_in_progress",
        };
        let mut duration_attributes = vec![
            KeyValue::new("trigger_type", trigger_event.trigger_type().to_string()),
            KeyValue::new("status", status),
        ];
        duration_attributes.extend(tenant);
        m.trigger_processing_duration
            .record(duration, &duration_attributes);
        match &process_result {
            ProcessResult::PermanentFailure(_) => {
                m.trigger_events_failed.add(1, &attributes);
            }
            ProcessResult::NotRunnable(_) => {
                // Counted under its own status label above, not as a failure -
                // the workflow needs editing, nothing is wrong with the system.
            }
            ProcessResult::RetryLater(..) => {
                // Don't count as failed yet - it will be retried
            }
            ProcessResult::HandoffInProgress(_) => {
                // The worker that owns the durable handoff will emit the
                // terminal outcome. This delivery intentionally remains PEL.
            }
            ProcessResult::Success | ProcessResult::Deduplicated => {}
        }
    }

    // Product analytics: emit `trigger.fired` once per firing, at its terminal outcome. Only
    // real triggers (those with a trigger_id) count — manual/ad-hoc runs have none and are
    // skipped, which is the "real-world usage vs test runs" distinction the event captures.
    // Non-terminal RetryLater (will be retried) does not emit; the eventual terminal pass does.
    let emit_fired = |outcome: &str| {
        if let Some(trigger_id) = trigger_event.trigger_id() {
            event_sink.emit(
                ProductEvent::for_tenant(EventType::TriggerFired, &trigger_event.tenant_id)
                    .no_user_actor(trigger_id, ActorType::Trigger)
                    .resource(trigger_id, "trigger")
                    .source(EventSource::Worker)
                    .properties(serde_json::json!({
                        "trigger_type": trigger_event.trigger_type(),
                        "outcome": outcome,
                        "workflow_id": trigger_event.workflow_id,
                    })),
            );
        }
    };

    // Handle the result
    match process_result {
        ProcessResult::Success => {
            emit_fired("success");
            // Acknowledge successful processing
            if let Err(e) = acker.acknowledge_event(entry_id).await {
                error!(
                    entry_id = %entry_id,
                    error = %e,
                    "Failed to acknowledge event"
                );
            } else {
                info!(
                    entry_id = %entry_id,
                    instance_id = %trigger_event.instance_id,
                    duration_ms = duration_ms,
                    "Event processed and acknowledged"
                );
            }
        }
        ProcessResult::Deduplicated => {
            // The original delivery owns execution and analytics. This replay
            // only closes the at-least-once delivery loop.
            if let Err(ack_err) = acker.acknowledge_event(entry_id).await {
                error!(entry_id = %entry_id, error = %ack_err, "Failed to ACK deduplicated event");
            } else {
                info!(
                    entry_id = %entry_id,
                    instance_id = %trigger_event.instance_id,
                    duration_ms = duration_ms,
                    "Event start was already accepted; acknowledged replay"
                );
            }
        }
        ProcessResult::PermanentFailure(ref error_msg) => {
            emit_fired("failed");
            // ACK to prevent infinite retry loops
            error!(
                entry_id = %entry_id,
                instance_id = %trigger_event.instance_id,
                error = %error_msg,
                duration_ms = duration_ms,
                "Event processing failed permanently"
            );
            if let Err(ack_err) = acker.acknowledge_event(entry_id).await {
                error!(entry_id = %entry_id, error = %ack_err, "Failed to ACK failed event");
            }
        }
        ProcessResult::NotRunnable(ref reason) => {
            emit_fired("failed");
            // ACKed like a permanent failure. Logged at WARN because the graph
            // needs editing - running an unfinished workflow is a normal thing
            // for a user to do and must not read as a system fault.
            warn!(
                entry_id = %entry_id,
                instance_id = %trigger_event.instance_id,
                reason = %reason,
                duration_ms = duration_ms,
                "Workflow cannot run as authored"
            );
            if let Err(ack_err) = acker.acknowledge_event(entry_id).await {
                error!(entry_id = %entry_id, error = %ack_err, "Failed to ACK unrunnable event");
            }
        }
        ProcessResult::RetryLater(ref reason, ref pending_compile) => {
            // Check delivery count to enforce max retries
            let delivery_count = acker.get_delivery_count(entry_id).await.unwrap_or(1); // Default to 1 if query fails

            if delivery_count >= max_retries {
                emit_fired("failed");
                // Exceeded max retries - give up and ACK to prevent infinite loop
                error!(
                    entry_id = %entry_id,
                    instance_id = %trigger_event.instance_id,
                    reason = %reason,
                    delivery_count = delivery_count,
                    max_retries = max_retries,
                    "Event exceeded max retries, giving up"
                );
                // Record as failed
                if let Some(m) = metrics() {
                    let mut attributes =
                        vec![KeyValue::new("trigger_type", trigger_event.trigger_type())];
                    attributes.extend(crate::observability::tenant_attribute(
                        &trigger_event.tenant_id,
                    ));
                    m.trigger_events_failed.add(1, &attributes);
                }
                // ACK to remove from PEL
                if let Err(ack_err) = acker.acknowledge_event(entry_id).await {
                    error!(entry_id = %entry_id, error = %ack_err, "Failed to ACK exhausted event");
                }
            } else if is_retry {
                warn!(
                    entry_id = %entry_id,
                    instance_id = %trigger_event.instance_id,
                    reason = %reason,
                    delivery_count = delivery_count,
                    max_retries = max_retries,
                    "Event will be retried later ({}/{} attempts)",
                    delivery_count, max_retries
                );
                // DON'T ACK - event stays in PEL for retry
            } else {
                info!(
                    entry_id = %entry_id,
                    instance_id = %trigger_event.instance_id,
                    reason = %reason,
                    delivery_count = delivery_count,
                    "Event will be retried later (not compiled)"
                );
                // DON'T ACK - event stays in PEL for retry
            }
            if delivery_count < max_retries
                && !woken
                && let Some(compile) = pending_compile
            {
                context.wake_after_compile(
                    &trigger_event.tenant_id,
                    compile.clone(),
                    entry_id,
                    valkey_event,
                );
            }
        }
        ProcessResult::HandoffInProgress(ref reason) => {
            warn!(
                entry_id = %entry_id,
                instance_id = %trigger_event.instance_id,
                reason = %reason,
                "Durable launch handoff is still owned elsewhere; retaining trigger event"
            );
            // Do not apply the generic retry cap here. A capped ACK could
            // lose the only PEL copy while the other worker dies just before
            // Environment records the launch; the short DB lease makes the
            // next reclaim safe instead.
        }
    }
}

/// Parse a TriggerEvent from a ValkeyEvent
fn parse_trigger_event(
    valkey_event: &crate::valkey::events::ValkeyEvent,
) -> Result<TriggerEvent, String> {
    // The TriggerEvent is stored as JSON in the "data" field
    let data = valkey_event
        .raw_data
        .get("data")
        .ok_or_else(|| "Missing 'data' field in stream event".to_string())?;

    serde_json::from_str(data).map_err(|e| format!("Failed to parse TriggerEvent JSON: {}", e))
}

/// Process a single trigger event
///
/// Launches the workflow via runtara-environment in detached mode.
/// All execution state is stored in runtara-environment, not in the local database.
/// Use the /api/runtime/executions endpoint to query execution status (proxies to runtara).
///
/// Returns:
/// - `ProcessResult::Success` if the instance was started successfully (or skipped due to single_instance)
/// - `ProcessResult::RetryLater` if the workflow is not compiled (will be retried)
/// - `ProcessResult::PermanentFailure` for other errors that won't benefit from retry
async fn process_trigger_event(
    engine: Arc<ExecutionEngine>,
    outbox: &ExecutionOutbox,
    handoff_owner: &str,
    event: &TriggerEvent,
) -> ProcessResult {
    // The stream is only a delivery mechanism. A launch is authorized by the
    // durable source request it carries, not by the presence of an arbitrary
    // stream entry. Deserialize old entries so they can be ACKed, but never
    // let them bypass source admission, its deadline, or handoff ownership.
    let source_request_id = match durable_source_request_id(event) {
        Ok(request_id) => request_id,
        Err(rejection) => {
            warn!(
                instance_id = %event.instance_id,
                tenant_id = %event.tenant_id,
                workflow_id = %event.workflow_id,
                reason = MISSING_DURABLE_REQUEST_ID,
                "Rejecting trigger event without durable source request ID"
            );
            return rejection;
        }
    };

    let single_instance = match event.trigger_id() {
        Some(trigger_id) => match engine.get_trigger_single_instance(trigger_id).await {
            Ok(Some(enabled)) => enabled,
            Ok(None) => false,
            Err(e) => {
                // Preserve the trigger-config lookup's established fail-open
                // behavior. The guarded engine path below still protects the
                // normal enabled case from local check-then-start races.
                warn!(
                    instance_id = %event.instance_id,
                    trigger_id = %trigger_id,
                    error = %e,
                    "Failed to get trigger config, proceeding with execution"
                );
                false
            }
        },
        None => false,
    };

    // A durable source record remains subject to its absolute deadline even
    // after XADD. Claim the final cross-database handoff before Environment
    // can create an instance, otherwise an old PEL entry could start long
    // after its intake request timed out.
    match outbox
        .claim_for_launch(
            source_request_id,
            &event.tenant_id,
            &event.instance_id,
            handoff_owner,
        )
        .await
    {
        Ok(DurableLaunchClaim::Claimed) => {}
        Ok(DurableLaunchClaim::AlreadyAccepted) => {
            return ProcessResult::Deduplicated;
        }
        Ok(DurableLaunchClaim::InProgress) => {
            return ProcessResult::HandoffInProgress(
                "another worker owns the durable launch handoff".to_string(),
            );
        }
        Ok(DurableLaunchClaim::Expired) => {
            return ProcessResult::PermanentFailure(
                "durable execution request expired before launch handoff".to_string(),
            );
        }
        Ok(DurableLaunchClaim::Rejected) => {
            return ProcessResult::PermanentFailure(
                "durable execution request is no longer launchable".to_string(),
            );
        }
        Err(error) => {
            return ProcessResult::HandoffInProgress(format!(
                "failed to claim durable launch handoff: {error}"
            ));
        }
    };

    // Launch instance via runtara-environment (fire-and-forget). The guarded
    // branch atomically reserves the short start handoff, then treats only
    // runtime `pending` and `running` instances as active. A suspended
    // approval has no runner slot or single-instance lease, so it never
    // blocks the next trigger.
    let launch = if single_instance {
        match engine.execute_single_instance_detached(event).await {
            Ok(Some(launch)) => Ok(launch),
            Ok(None) => {
                info!(
                    instance_id = %event.instance_id,
                    workflow_id = %event.workflow_id,
                    trigger_id = ?event.trigger_id(),
                    trigger_type = %event.trigger_type(),
                    "Skipping execution: single_instance workflow already has active or starting work"
                );
                match outbox
                    .terminalize_launch_claim(
                        source_request_id,
                        handoff_owner,
                        "single_instance_active",
                        None,
                    )
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        return ProcessResult::HandoffInProgress(
                            "lost durable launch handoff while recording single-instance skip"
                                .to_string(),
                        );
                    }
                    Err(error) => {
                        return ProcessResult::HandoffInProgress(format!(
                            "failed to record single-instance skip: {error}"
                        ));
                    }
                }
                return ProcessResult::Success;
            }
            Err(error) => Err(error),
        }
    } else {
        engine.execute_detached(event).await
    };

    match launch {
        Ok(DetachedExecution::Started(started_instance_id)) => {
            if !mark_source_launch_accepted(outbox, source_request_id, handoff_owner).await {
                return ProcessResult::HandoffInProgress(
                    "Environment accepted start but source handoff confirmation is pending"
                        .to_string(),
                );
            }
            info!(
                instance_id = %event.instance_id,
                runtara_instance_id = %started_instance_id,
                "Instance started via runtara-environment"
            );
            ProcessResult::Success
        }
        Ok(DetachedExecution::Deduplicated(instance_id)) => {
            if !mark_source_launch_accepted(outbox, source_request_id, handoff_owner).await {
                return ProcessResult::HandoffInProgress(
                    "Environment deduplicated start but source handoff confirmation is pending"
                        .to_string(),
                );
            }
            info!(
                instance_id,
                workflow_id = %event.workflow_id,
                "Trigger delivery deduplicated by runtara-environment"
            );
            ProcessResult::Deduplicated
        }
        Err(ExecutionError::NotCompiled {
            workflow_id,
            version,
            compilation_queued,
        }) => {
            if !release_source_launch_claim(
                outbox,
                source_request_id,
                handoff_owner,
                "workflow_not_compiled",
            )
            .await
            {
                return ProcessResult::HandoffInProgress(
                    "source launch handoff retry state is pending".to_string(),
                );
            }
            // Workflow not compiled yet - this is retryable
            // Compilation has been queued (or was already pending)
            info!(
                instance_id = %event.instance_id,
                workflow_id = %workflow_id,
                version = version,
                compilation_queued = compilation_queued,
                "Workflow not compiled, will retry after compilation"
            );
            ProcessResult::RetryLater(
                format!(
                    "Workflow '{}' v{} not compiled (queued: {})",
                    workflow_id, version, compilation_queued
                ),
                Some(PendingCompile {
                    workflow_id,
                    version,
                }),
            )
        }
        Err(e @ ExecutionError::WorkflowNotRunnable { .. }) => {
            if !terminalize_source_launch_claim(
                outbox,
                source_request_id,
                handoff_owner,
                "workflow_not_runnable",
                Some(&e.to_string()),
            )
            .await
            {
                return ProcessResult::HandoffInProgress(
                    "source terminalization is pending for unrunnable workflow".to_string(),
                );
            }
            // Permanent, but the workflow needs editing rather than attention.
            warn!(
                instance_id = %event.instance_id,
                error = %e,
                "Workflow cannot run as authored"
            );
            ProcessResult::NotRunnable(e.to_string())
        }
        Err(ExecutionError::LabelRefused(reason)) => {
            // A deliberate skip, as for single_instance: the workflow does
            // not start another run for this label (labelConcurrency).
            if !terminalize_source_launch_claim(
                outbox,
                source_request_id,
                handoff_owner,
                "label_refused",
                Some(&reason),
            )
            .await
            {
                return ProcessResult::HandoffInProgress(
                    "source terminalization is pending for a refused label".to_string(),
                );
            }
            info!(
                instance_id = %event.instance_id,
                workflow_id = %event.workflow_id,
                reason = %reason,
                "Skipping execution: the workflow refuses a run for this label"
            );
            ProcessResult::Success
        }
        Err(ExecutionError::LabelRequired(reason)) => {
            // Permanent refusal: the workflow requires a run label and this
            // delivery carried none (e.g., compiled after queueing).
            if !terminalize_source_launch_claim(
                outbox,
                source_request_id,
                handoff_owner,
                "label_refused",
                Some(&reason),
            )
            .await
            {
                return ProcessResult::HandoffInProgress(
                    "source terminalization is pending for a missing required label".to_string(),
                );
            }
            warn!(
                instance_id = %event.instance_id,
                workflow_id = %event.workflow_id,
                reason = %reason,
                "Refusing execution: the workflow requires a run label"
            );
            ProcessResult::NotRunnable(reason)
        }
        Err(e @ ExecutionError::Refused(_)) => {
            if !terminalize_source_launch_claim(
                outbox,
                source_request_id,
                handoff_owner,
                "refused",
                Some(&e.to_string()),
            )
            .await
            {
                return ProcessResult::HandoffInProgress(
                    "source terminalization is pending for a denied run".to_string(),
                );
            }
            // The tenant is not served now, or is at its limit; nothing is
            // wrong with the system.
            warn!(
                instance_id = %event.instance_id,
                error = %e,
                "Run refused for the tenant"
            );
            ProcessResult::NotRunnable(e.to_string())
        }
        Err(e) => {
            if !terminalize_source_launch_claim(
                outbox,
                source_request_id,
                handoff_owner,
                "environment_launch_failed",
                Some(&e.to_string()),
            )
            .await
            {
                return ProcessResult::HandoffInProgress(
                    "source terminalization is pending after launch failure".to_string(),
                );
            }
            // Other errors are permanent failures
            error!(
                instance_id = %event.instance_id,
                error = %e,
                "Failed to start instance via runtara-environment"
            );
            ProcessResult::PermanentFailure(format!("Failed to start instance: {}", e))
        }
    }
}

fn durable_source_request_id(event: &TriggerEvent) -> Result<Uuid, ProcessResult> {
    event
        .request_id
        .ok_or_else(|| ProcessResult::PermanentFailure(MISSING_DURABLE_REQUEST_ID.to_string()))
}

async fn mark_source_launch_accepted(
    outbox: &ExecutionOutbox,
    request_id: Uuid,
    handoff_owner: &str,
) -> bool {
    match outbox.mark_launch_accepted(request_id, handoff_owner).await {
        Ok(true) => true,
        Ok(false) => false,
        Err(error) => {
            warn!(request_id = %request_id, error = %error, "Failed to confirm durable launch handoff");
            false
        }
    }
}

async fn release_source_launch_claim(
    outbox: &ExecutionOutbox,
    request_id: Uuid,
    handoff_owner: &str,
    reason: &str,
) -> bool {
    match outbox
        .release_launch_claim(request_id, handoff_owner, reason)
        .await
    {
        Ok(true) => true,
        Ok(false) => false,
        Err(error) => {
            warn!(request_id = %request_id, error = %error, "Failed to release durable launch handoff");
            false
        }
    }
}

async fn terminalize_source_launch_claim(
    outbox: &ExecutionOutbox,
    request_id: Uuid,
    handoff_owner: &str,
    reason: &str,
    detail: Option<&str>,
) -> bool {
    match outbox
        .terminalize_launch_claim(request_id, handoff_owner, reason, detail)
        .await
    {
        Ok(true) => true,
        Ok(false) => false,
        Err(error) => {
            warn!(request_id = %request_id, error = %error, "Failed to terminalize durable launch handoff");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn redis_err(resp: &[u8]) -> redis::RedisError {
        match redis::parse_redis_value(resp) {
            Ok(redis::Value::ServerError(se)) => se.into(),
            Err(e) => e,
            Ok(other) => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn nogroup_reply_is_detected() {
        let err = redis_err(b"-NOGROUP dummy error text\r\n");
        assert!(is_consumer_group_missing(&err));
    }

    #[test]
    fn unrelated_replies_are_not_treated_as_missing_group() {
        let err = redis_err(b"-WRONGTYPE dummy error text\r\n");
        assert!(!is_consumer_group_missing(&err));
        let io: redis::RedisError = (redis::ErrorKind::IoError, "broken pipe").into();
        assert!(!is_consumer_group_missing(&io));
    }

    #[test]
    fn test_trigger_worker_config_struct() {
        // Test explicit configuration (don't rely on env vars due to Rust 2024 safety)
        let config = TriggerWorkerConfig {
            tenant_id: "test-tenant".to_string(),
            batch_size: 20,
            block_timeout_ms: 3000,
            pending_retry_delay_ms: 5000,
            pending_batch_size: 10,
            max_retries: 50,
        };

        assert_eq!(config.tenant_id, "test-tenant");
        assert_eq!(config.batch_size, 20);
        assert_eq!(config.block_timeout_ms, 3000);
        assert_eq!(config.pending_retry_delay_ms, 5000);
        assert_eq!(config.pending_batch_size, 10);
        assert_eq!(config.max_retries, 50);
    }

    #[test]
    fn test_trigger_worker_config_clone() {
        let config = TriggerWorkerConfig {
            tenant_id: "clone-test".to_string(),
            batch_size: 5,
            block_timeout_ms: 1000,
            pending_retry_delay_ms: 2000,
            pending_batch_size: 3,
            max_retries: 10,
        };

        let cloned = config.clone();
        assert_eq!(cloned.tenant_id, "clone-test");
        assert_eq!(cloned.pending_retry_delay_ms, 2000);
    }

    #[test]
    fn a_compile_wake_waits_half_the_retry_delay() {
        let wake = CompileWake::new("redis://localhost".to_string(), 10_000).unwrap();
        assert_eq!(wake.budget, Duration::from_secs(5));
    }

    #[test]
    fn no_compile_wake_without_a_retry_delay_to_stay_inside() {
        assert!(CompileWake::new("redis://localhost".to_string(), 0).is_none());
        assert!(CompileWake::new("redis://localhost".to_string(), 1).is_none());
    }

    #[test]
    fn test_process_result_debug() {
        // Test that ProcessResult implements Debug correctly
        let success = ProcessResult::Success;
        let failure = ProcessResult::PermanentFailure("test error".to_string());
        let retry = ProcessResult::RetryLater("not compiled".to_string(), None);
        let deduplicated = ProcessResult::Deduplicated;

        assert!(format!("{:?}", success).contains("Success"));
        assert!(format!("{:?}", failure).contains("PermanentFailure"));
        assert!(format!("{:?}", failure).contains("test error"));
        assert!(format!("{:?}", retry).contains("RetryLater"));
        assert!(format!("{:?}", retry).contains("not compiled"));
        assert!(format!("{:?}", deduplicated).contains("Deduplicated"));
    }

    #[test]
    fn test_parse_trigger_event_success() {
        let mut raw_data = HashMap::new();
        // Full TriggerEvent structure with all required fields
        raw_data.insert(
            "data".to_string(),
            r#"{
                "instance_id": "inst-123",
                "tenant_id": "tenant-1",
                "workflow_id": "workflow-abc",
                "version": 1,
                "inputs": {},
                "trigger": {"type": "http_api", "correlation_id": null},
                "requested_at": 1234567890000,
                "track_events": false
            }"#
            .to_string(),
        );

        let valkey_event = crate::valkey::events::ValkeyEvent {
            event_id: Some("1234-0".to_string()),
            event_type: Some("trigger_workflow".to_string()),
            workflow_id: Some("workflow-abc".to_string()),
            inputs: None,
            metadata: None,
            raw_data,
        };

        let result = parse_trigger_event(&valkey_event);
        assert!(result.is_ok(), "Parse failed: {:?}", result);

        let trigger = result.unwrap();
        assert_eq!(trigger.instance_id, "inst-123");
        assert_eq!(trigger.tenant_id, "tenant-1");
        assert_eq!(trigger.workflow_id, "workflow-abc");
        assert_eq!(trigger.version, Some(1));
        assert_eq!(trigger.trigger_type(), "http_api");
    }

    #[test]
    fn trigger_event_without_durable_request_id_is_rejected_before_launch() {
        let event = TriggerEvent::http_api(
            "inst-legacy".to_string(),
            "tenant-1".to_string(),
            "workflow-abc".to_string(),
            Some(1),
            serde_json::json!({}),
            false,
            None,
            false,
        );

        match durable_source_request_id(&event) {
            Err(ProcessResult::PermanentFailure(reason)) => {
                assert_eq!(reason, MISSING_DURABLE_REQUEST_ID);
            }
            other => panic!("expected permanent missing-ID rejection, got {other:?}"),
        }
    }

    #[test]
    fn trigger_event_with_durable_request_id_is_launchable() {
        let request_id = Uuid::new_v4();
        let mut event = TriggerEvent::http_api(
            "inst-current".to_string(),
            "tenant-1".to_string(),
            "workflow-abc".to_string(),
            Some(1),
            serde_json::json!({}),
            false,
            None,
            false,
        );
        event.request_id = Some(request_id);

        match durable_source_request_id(&event) {
            Ok(actual_request_id) => assert_eq!(actual_request_id, request_id),
            other => panic!("expected durable request ID, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_trigger_event_no_version() {
        let mut raw_data = HashMap::new();
        // TriggerEvent with version = null (None)
        raw_data.insert(
            "data".to_string(),
            r#"{
                "instance_id": "inst-456",
                "tenant_id": "tenant-2",
                "workflow_id": "workflow-xyz",
                "version": null,
                "inputs": {"key": "value"},
                "trigger": {"type": "cron", "trigger_id": "cron-1", "schedule": "0 * * * *", "scheduled_at": 1234567890000},
                "requested_at": 1234567890000,
                "track_events": true
            }"#.to_string(),
        );

        let valkey_event = crate::valkey::events::ValkeyEvent {
            event_id: Some("1234-1".to_string()),
            event_type: Some("trigger_workflow".to_string()),
            workflow_id: Some("workflow-xyz".to_string()),
            inputs: None,
            metadata: None,
            raw_data,
        };

        let result = parse_trigger_event(&valkey_event);
        assert!(result.is_ok(), "Parse failed: {:?}", result);

        let trigger = result.unwrap();
        assert_eq!(trigger.instance_id, "inst-456");
        assert_eq!(trigger.version, None); // No version specified
        assert_eq!(trigger.trigger_type(), "cron");
        assert!(trigger.track_events);
    }

    #[test]
    fn test_parse_trigger_event_missing_data() {
        let valkey_event = crate::valkey::events::ValkeyEvent {
            event_id: Some("1234-0".to_string()),
            event_type: Some("trigger_workflow".to_string()),
            workflow_id: Some("workflow-abc".to_string()),
            inputs: None,
            metadata: None,
            raw_data: HashMap::new(), // No "data" field
        };

        let result = parse_trigger_event(&valkey_event);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Missing 'data' field"));
    }

    #[test]
    fn test_parse_trigger_event_invalid_json() {
        let mut raw_data = HashMap::new();
        raw_data.insert("data".to_string(), "not valid json".to_string());

        let valkey_event = crate::valkey::events::ValkeyEvent {
            event_id: Some("1234-0".to_string()),
            event_type: None,
            workflow_id: None,
            inputs: None,
            metadata: None,
            raw_data,
        };

        let result = parse_trigger_event(&valkey_event);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .contains("Failed to parse TriggerEvent JSON")
        );
    }
}
