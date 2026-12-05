pub mod db;
pub mod trace_context;

use opentelemetry::KeyValue;
use opentelemetry::global;
use opentelemetry::metrics::{Counter, Histogram, Meter, UpDownCounter};
use opentelemetry::trace::TracerProvider;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::SdkLoggerProvider;
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider};
use opentelemetry_sdk::trace::SdkTracerProvider;
use opentelemetry_semantic_conventions as semconv;
use std::sync::OnceLock;
use std::time::Duration;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

/// Production-default `EnvFilter` directives.
///
/// Two things matter here. First, our own crates run at INFO so workflow
/// lifecycle events (`workflow.execute`, `step.*`) are visible. Second,
/// `tracing_subscriber::fmt::FmtSpan::NEW` logs every span CREATION — and
/// wasmtime emits one `compile` + one `translate-to-CLIF` span per wasm
/// function. A single workflow startup has hundreds of these, which floods
/// journald / Datadog with `wasm[0]::function[N] compiled in 0ns` lines that
/// carry no signal. Mute the wasmtime/cranelift targets below WARN so the
/// per-function span fires never reach the formatter.
///
/// Broad `RUST_LOG=debug` style settings still get these mutes appended. Anyone
/// needing the compile traces back can set an explicit target override such as
/// `RUST_LOG=debug,wasmtime=trace`.
pub(super) const DEFAULT_LOG_FILTER: &str = "info,sqlx=warn,wasmtime=warn,\
     wasmtime_cache=warn,wasmtime_cranelift=warn,wasmtime_environ=warn,\
     wasmtime_jit=warn,wasmtime_runtime=warn,wasmtime_wasi=warn,\
     wasmtime_wasi_http=warn,cranelift_codegen=warn,cranelift_control=warn,\
     cranelift_frontend=warn,cranelift_native=warn,cranelift_wasm=warn,\
     regalloc2=warn";

const NOISY_LOG_TARGETS: &[&str] = &[
    "sqlx",
    "wasmtime",
    "wasmtime_cache",
    "wasmtime_cranelift",
    "wasmtime_environ",
    "wasmtime_jit",
    "wasmtime_runtime",
    "wasmtime_wasi",
    "wasmtime_wasi_http",
    "cranelift_codegen",
    "cranelift_control",
    "cranelift_frontend",
    "cranelift_native",
    "cranelift_wasm",
    "regalloc2",
];

fn default_env_filter() -> EnvFilter {
    let filter = std::env::var("RUST_LOG")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|value| effective_log_filter(Some(&value)))
        .unwrap_or_else(|| effective_log_filter(None));

    EnvFilter::try_new(filter).unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER))
}

fn effective_log_filter(rust_log: Option<&str>) -> String {
    match rust_log.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => append_noisy_target_mutes(value),
        None => DEFAULT_LOG_FILTER.to_string(),
    }
}

fn append_noisy_target_mutes(rust_log: &str) -> String {
    let mut filter = rust_log.trim().to_string();
    if !has_broad_directive_at_warn_or_more_verbose(rust_log) {
        return filter;
    }
    for target in NOISY_LOG_TARGETS {
        if filter_mentions_target(rust_log, target) {
            continue;
        }
        if !filter.is_empty() {
            filter.push(',');
        }
        filter.push_str(target);
        filter.push_str("=warn");
    }
    filter
}

fn filter_mentions_target(filter: &str, target: &str) -> bool {
    filter
        .split(',')
        .filter_map(directive_target)
        .any(|directive| directive == target)
}

fn directive_target(directive: &str) -> Option<&str> {
    let directive = directive.trim();
    if directive.is_empty() {
        return None;
    }

    let before_level = directive
        .split_once('=')
        .map_or(directive, |(target, _)| target);
    let target = before_level
        .split_once("[{")
        .map_or(before_level, |(target, _)| target)
        .trim();

    if target.is_empty()
        || matches!(
            target.to_ascii_lowercase().as_str(),
            "off" | "error" | "warn" | "info" | "debug" | "trace"
        )
    {
        None
    } else {
        Some(target)
    }
}

fn has_broad_directive_at_warn_or_more_verbose(filter: &str) -> bool {
    filter.split(',').any(|directive| {
        matches!(
            directive.trim().to_ascii_lowercase().as_str(),
            "warn" | "info" | "debug" | "trace"
        )
    })
}

/// Global metrics instruments
static METRICS: OnceLock<Metrics> = OnceLock::new();

// Keep providers alive and explicitly flush them during coordinated shutdown.
static PROVIDERS: OnceLock<TelemetryProviders> = OnceLock::new();

#[derive(Clone)]
struct TelemetryProviders {
    traces: SdkTracerProvider,
    metrics: SdkMeterProvider,
    logs: SdkLoggerProvider,
}

/// Application metrics instruments
pub struct Metrics {
    /// Source admissions, including replay and failure outcomes.
    pub admission_requests: Counter<u64>,
    /// Source admission latency in seconds.
    pub admission_duration: Histogram<f64>,
    meter: Meter,

    // Local pipeline capacity and lifecycle metrics are owned by the runner,
    // launch repository and trigger workers. Historical Usage is a separate API.

    // Compilation metrics
    pub compilations_total: Counter<u64>,
    pub compilations_active: UpDownCounter<i64>,
    pub compilation_duration: Histogram<f64>,
    // No `compilation_queue_size`: the queue's truth lives in Valkey and
    // outlives this process, so a delta-maintained UpDownCounter would reset to
    // zero on every restart while the backlog was still there. Compilation
    // backlog belongs sampled from the queue itself, the way the trigger queue
    // is, not counted locally.
    pub direct_compilations_total: Counter<u64>,
    pub direct_compilation_duration: Histogram<f64>,

    // Trigger worker metrics
    pub trigger_events_total: Counter<u64>,
    pub trigger_events_failed: Counter<u64>,
    pub trigger_processing_duration: Histogram<f64>,

    // HTTP request metrics
    pub http_requests_total: Counter<u64>,
    pub http_request_duration: Histogram<f64>,

    // Database metrics
    pub db_queries_total: Counter<u64>,
    pub db_query_duration: Histogram<f64>,
    pub db_pool_connections_active: UpDownCounter<i64>,

    // Agent test metrics. Labeled by `engine` (components|legacy), `agent`,
    // and `capability` so dashboards can compare per-engine latency and
    // throughput during the migration.
    pub agent_test_total: Counter<u64>,
    pub agent_test_failed: Counter<u64>,
    pub agent_test_duration: Histogram<f64>,

    // Auth / authorization metrics. Six conceptual signals (membership lookup
    // latency / failures / missing-member / revoked-token / permission denials
    // by permission / Valkey unavailable) collapse into three instruments
    // because OTEL attributes carry the low-cardinality breakdowns the others
    // would be separate counters for:
    //   - lookup latency                  -> auth_membership_lookup_duration
    //   - lookup failures, missing member,
    //     revoked token, Valkey unavailable-> auth_membership_denials_total{code}
    //   - permission denial by permission -> auth_permission_denials_total{permission}
    // `enforced` distinguishes a real `Required`-mode block from a `Logging`-mode
    // shadow denial; `auth_method` separates the JWT and API-key paths.
    pub auth_membership_lookup_duration: Histogram<f64>,
    pub auth_membership_denials_total: Counter<u64>,
    pub auth_permission_denials_total: Counter<u64>,
}

impl Metrics {
    pub(crate) fn new(meter: Meter) -> Self {
        // Compilation metrics
        let compilations_total = meter
            .u64_counter("runtara.compilation.total")
            .with_description("Total number of workflow compilations")
            .build();

        let compilations_active = meter
            .i64_up_down_counter("runtara.compilation.active")
            .with_description("Currently active compilations")
            .build();

        let compilation_duration = meter
            .f64_histogram("runtara.compilation.duration")
            .with_description("Compilation duration in seconds")
            .with_unit("s")
            .build();

        let direct_compilations_total = meter
            .u64_counter("runtara.compilation.direct.total")
            .with_description("Direct workflow compile attempts by outcome")
            .build();

        let direct_compilation_duration = meter
            .f64_histogram("runtara.compilation.direct.duration")
            .with_description("Direct workflow compile attempt duration in seconds")
            .with_unit("s")
            .build();

        let admission_requests = meter
            .u64_counter("runtara.admission.requests")
            .with_description("Source admission results, including idempotent replays")
            .build();
        let admission_duration = meter
            .f64_histogram("runtara.admission.duration")
            .with_description("Source admission latency")
            .with_unit("s")
            .with_boundaries(runtara_environment::pipeline_metrics::duration_boundaries())
            .build();

        // Trigger worker metrics
        let trigger_events_total = meter
            .u64_counter("runtara.trigger.events.total")
            .with_description("Total trigger events processed")
            .build();

        let trigger_events_failed = meter
            .u64_counter("runtara.trigger.events.failed")
            .with_description("Failed trigger events")
            .build();

        let trigger_processing_duration = meter
            .f64_histogram("runtara.trigger.processing.duration")
            .with_description("Trigger event processing duration in seconds")
            .with_unit("s")
            .build();

        // HTTP request metrics
        let http_requests_total = meter
            .u64_counter("runtara.http.requests.total")
            .with_description("Total HTTP requests")
            .build();

        let http_request_duration = meter
            .f64_histogram("runtara.http.request.duration")
            .with_description("HTTP request duration in seconds")
            .with_unit("s")
            .build();

        // Database metrics
        let db_queries_total = meter
            .u64_counter("runtara.db.queries.total")
            .with_description("Total database queries")
            .build();

        let db_query_duration = meter
            .f64_histogram("runtara.db.query.duration")
            .with_description("Database query duration in seconds")
            .with_unit("s")
            .build();

        let db_pool_connections_active = meter
            .i64_up_down_counter("runtara.db.pool.connections.active")
            .with_description("Active database pool connections")
            .build();

        // Agent test metrics
        let agent_test_total = meter
            .u64_counter("runtara.agent_test.total")
            .with_description("Total agent test invocations")
            .build();

        let agent_test_failed = meter
            .u64_counter("runtara.agent_test.failed")
            .with_description("Failed agent test invocations")
            .build();

        let agent_test_duration = meter
            .f64_histogram("runtara.agent_test.duration")
            .with_description("Agent test invocation duration in seconds")
            .with_unit("s")
            .build();

        // Auth / authorization metrics
        let auth_membership_lookup_duration = meter
            .f64_histogram("runtara.auth.membership.lookup.duration")
            .with_description("Per-tenant Valkey membership/revocation lookup duration in seconds")
            .with_unit("s")
            .build();

        let auth_membership_denials_total = meter
            .u64_counter("runtara.auth.membership.denials.total")
            .with_description(
                "Membership/revocation denials by `code` (NOT_A_MEMBER, TOKEN_REVOKED, \
                 AUTH_MEMBERSHIP_UNAVAILABLE, ...), `auth_method`, and whether `enforced`",
            )
            .build();

        let auth_permission_denials_total = meter
            .u64_counter("runtara.auth.permission.denials.total")
            .with_description("Route-level authorization denials by `permission`")
            .build();

        Self {
            admission_requests,
            admission_duration,
            meter,
            compilations_total,
            compilations_active,
            compilation_duration,
            direct_compilations_total,
            direct_compilation_duration,
            trigger_events_total,
            trigger_events_failed,
            trigger_processing_duration,
            http_requests_total,
            http_request_duration,
            db_queries_total,
            db_query_duration,
            db_pool_connections_active,
            agent_test_total,
            agent_test_failed,
            agent_test_duration,
            auth_membership_lookup_duration,
            auth_membership_denials_total,
            auth_permission_denials_total,
        }
    }

    /// Get the underlying meter for creating additional instruments
    pub fn meter(&self) -> &Meter {
        &self.meter
    }
}

/// Get the global metrics instance
pub fn metrics() -> Option<&'static Metrics> {
    METRICS.get()
}

/// The `tenant` attribute for a metric recorded for `tenant`, when
/// `RUNTARA_METRICS_TENANT_LABEL` is on and this process serves `tenant`.
/// Anything else (the setting off, an empty or unserved tenant) leaves the
/// series unlabelled, so the label is bounded by the served tenants.
pub fn tenant_attribute(tenant: &str) -> Option<KeyValue> {
    tenant_attribute_for(
        runtara_environment::pipeline_metrics::tenant_label_enabled(),
        tenant,
        crate::config::is_served_tenant,
    )
}

pub(crate) fn tenant_attribute_for(
    enabled: bool,
    tenant: &str,
    served: impl Fn(&str) -> bool,
) -> Option<KeyValue> {
    if !enabled || !served(tenant) {
        return None;
    }
    runtara_environment::pipeline_metrics::tenant_attribute(enabled, tenant)
}

/// Record the duration of a per-tenant membership/revocation lookup. `outcome` is `"allow"`
/// (a role resolved) or `"deny"` (any denial code), `auth_method` the stable identifier from
/// [`crate::auth::AuthMethod::as_str`]. No-op when telemetry is disabled (tests, OTEL off).
pub fn record_membership_lookup(
    duration_secs: f64,
    auth_method: &'static str,
    outcome: &'static str,
) {
    if let Some(m) = metrics() {
        m.auth_membership_lookup_duration.record(
            duration_secs,
            &[
                KeyValue::new("auth_method", auth_method),
                KeyValue::new("outcome", outcome),
            ],
        );
    }
}

/// Count a membership/revocation denial, keyed by its stable `code` (see
/// [`crate::middleware::auth`]), the `auth_method`, and whether enforcement actually blocked
/// the request (`enforced=false` is a `Logging`-mode shadow denial). No-op when telemetry is off.
pub fn record_membership_denial(code: &'static str, auth_method: &'static str, enforced: bool) {
    if let Some(m) = metrics() {
        m.auth_membership_denials_total.add(
            1,
            &[
                KeyValue::new("code", code),
                KeyValue::new("auth_method", auth_method),
                KeyValue::new("enforced", enforced),
            ],
        );
    }
}

/// Count an authorization denial, keyed by the colon-form `permission` that was refused,
/// which `gate` refused it (`"route"` for the role × permission route gate, `"ownership"`
/// for the handler-level `Own`-scope resource check), and whether enforcement actually
/// blocked the request (`enforced=false` is a `Logging`-mode shadow denial). No-op when
/// telemetry is disabled.
pub fn record_permission_denial(permission: &'static str, gate: &'static str, enforced: bool) {
    if let Some(m) = metrics() {
        m.auth_permission_denials_total.add(
            1,
            &[
                KeyValue::new("permission", permission),
                KeyValue::new("gate", gate),
                KeyValue::new("enforced", enforced),
            ],
        );
    }
}

/// Count a credential-scope denial on the same counter, tagged `gate="api_key_scope"` plus the
/// `scope` that refused it. `permission` is `"<ungated>"` for a route the permission map does not
/// cover (metadata, API-key management), which the scope blocks on method alone.
///
/// Separate from [`record_permission_denial`] only so the extra `scope` attribute does not have
/// to be threaded through the role-gate call sites, where it is always absent. Scope denials are
/// always enforced — there is no shadow stage — so `enforced` is fixed at `true`.
pub fn record_scope_denial(permission: &'static str, scope: &'static str) {
    if let Some(m) = metrics() {
        m.auth_permission_denials_total.add(
            1,
            &[
                KeyValue::new("permission", permission),
                KeyValue::new("gate", "api_key_scope"),
                KeyValue::new("scope", scope),
                KeyValue::new("enforced", true),
            ],
        );
    }
}

/// Plain stderr logging for one-shot maintenance commands, which exit before
/// any spans would reach an exporter. Honors `RUST_LOG` like the server does.
pub fn init_cli_logging() {
    tracing_subscriber::fmt()
        .with_env_filter(default_env_filter())
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
}

/// Initialize OpenTelemetry with OTLP exporter
///
/// Uses environment variables:
/// - OTEL_EXPORTER_OTLP_ENDPOINT (default: http://localhost:4317)
/// - OTEL_SERVICE_NAME (default: runtara-server)
/// - DD_ENV, DD_SERVICE, DD_VERSION
pub fn init_telemetry() -> Result<(), Box<dyn std::error::Error>> {
    // Check if disabled
    if std::env::var("OTEL_SDK_DISABLED")
        .unwrap_or_else(|_| "false".to_string())
        .to_lowercase()
        == "true"
    {
        tracing_subscriber::fmt()
            .with_env_filter(default_env_filter())
            .with_target(true)
            .with_thread_ids(false)
            .with_file(false)
            .with_line_number(false)
            .with_ansi(false) // Disable colors for journald/Datadog
            .with_span_events(FmtSpan::NEW) // Log when spans are created (shows tenant_id, version)
            .init();
        tracing::info!("OpenTelemetry disabled");
        return Ok(());
    }

    // Get service name from environment
    let service_name = std::env::var("OTEL_SERVICE_NAME")
        .or_else(|_| std::env::var("DD_SERVICE"))
        .unwrap_or_else(|_| "runtara-server".to_string());

    let service_version = std::env::var("DD_VERSION")
        .unwrap_or_else(|_| crate::release_version::version().to_string());

    let environment = std::env::var("DD_ENV").unwrap_or_else(|_| "development".to_string());

    // Create resource with service metadata
    let resource = Resource::builder()
        .with_service_name(service_name.clone())
        .with_attributes([
            KeyValue::new(semconv::resource::SERVICE_VERSION, service_version),
            KeyValue::new(semconv::resource::DEPLOYMENT_ENVIRONMENT_NAME, environment),
            KeyValue::new("service.instance.id", uuid::Uuid::new_v4().to_string()),
        ])
        .build();

    // Create OTLP span exporter for traces
    let trace_exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_tonic()
        .build()?;

    // Create tracer provider with resource
    let trace_provider = SdkTracerProvider::builder()
        .with_batch_exporter(trace_exporter)
        .with_resource(resource.clone())
        .build();

    // Set global trace provider
    global::set_tracer_provider(trace_provider.clone());

    // Get tracer
    let tracer = trace_provider.tracer("runtara-server");

    // Create OTLP metrics exporter
    let metrics_exporter = opentelemetry_otlp::MetricExporter::builder()
        .with_tonic()
        .build()?;

    // The SDK honors OTEL_METRIC_EXPORT_INTERVAL, defaulting to 60 seconds.
    let metrics_reader = PeriodicReader::builder(metrics_exporter).build();

    let meter_provider = SdkMeterProvider::builder()
        .with_reader(metrics_reader)
        .with_resource(resource.clone())
        .build();

    // Set global meter provider
    global::set_meter_provider(meter_provider.clone());

    // Create and initialize global metrics instruments
    let meter = global::meter("runtara-server");
    let _ = METRICS.set(Metrics::new(meter));

    // Create OTLP log exporter
    let log_exporter = opentelemetry_otlp::LogExporter::builder()
        .with_tonic()
        .build()?;

    let logger_provider = SdkLoggerProvider::builder()
        .with_batch_exporter(log_exporter)
        .with_resource(resource.clone())
        .build();

    let _ = PROVIDERS.set(TelemetryProviders {
        traces: trace_provider,
        metrics: meter_provider,
        logs: logger_provider.clone(),
    });

    // Bridge tracing events to OTLP logs
    let otel_log_layer = OpenTelemetryTracingBridge::new(&logger_provider);

    // Setup OpenTelemetry tracing layer
    let otel_trace_layer = tracing_opentelemetry::layer().with_tracer(tracer);

    let env_filter = default_env_filter();

    tracing_subscriber::registry()
        .with(env_filter)
        .with(otel_trace_layer)
        .with(otel_log_layer)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_thread_ids(false)
                .with_file(false)
                .with_line_number(false)
                .with_ansi(false) // Disable colors for journald/Datadog
                .with_span_events(FmtSpan::NEW), // Log when spans are created (shows tenant_id, version)
        )
        .init();

    tracing::info!("OpenTelemetry initialized (traces + metrics + logs)");

    Ok(())
}

pub async fn shutdown_telemetry() {
    let Some(providers) = PROVIDERS.get().cloned() else {
        return;
    };
    // SDK 0.32's metric provider does not forward its timeout to readers.
    // Bound our wait independently, and never block the async executor on an
    // exporter that needs that executor to finish an outstanding request.
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let timeout = Duration::from_secs(2);
        let results = [
            providers.metrics.shutdown_with_timeout(timeout),
            providers.traces.shutdown_with_timeout(timeout),
            providers.logs.shutdown_with_timeout(timeout),
        ];
        let _ = tx.send(results);
    });
    match tokio::time::timeout(Duration::from_secs(5), rx).await {
        Ok(Ok(results)) => {
            for error in results.into_iter().filter_map(Result::err) {
                tracing::warn!(%error, "OpenTelemetry shutdown did not flush all data");
            }
        }
        _ => tracing::warn!("OpenTelemetry shutdown exceeded five seconds"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tracing::Subscriber;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::layer::{Context, Layer};

    /// Records every event that makes it past the filter so we can assert
    /// what the production fallback `EnvFilter` admits vs. mutes.
    struct CaptureLayer {
        events: Arc<Mutex<Vec<(String, tracing::Level)>>>,
    }

    impl<S: Subscriber> Layer<S> for CaptureLayer {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
            let m = event.metadata();
            self.events
                .lock()
                .unwrap()
                .push((m.target().to_string(), *m.level()));
        }
    }

    fn capture_events(filter: EnvFilter, emit: impl FnOnce()) -> Vec<(String, tracing::Level)> {
        let captured = Arc::new(Mutex::new(Vec::<(String, tracing::Level)>::new()));
        let layer = CaptureLayer {
            events: captured.clone(),
        };
        let subscriber = tracing_subscriber::registry().with(filter).with(layer);

        tracing::subscriber::with_default(subscriber, emit);

        captured.lock().unwrap().clone()
    }

    /// Asserts that the production-default `EnvFilter` mutes wasmtime/cranelift
    /// noise below WARN while letting our own targets through at INFO.
    ///
    /// Regression for the prod incident where `FmtSpan::NEW` + wasmtime's
    /// per-function compile spans flooded journald (hundreds of
    /// `wasm[0]::function[N] compiled in 0ns` lines per workflow startup).
    /// Without this test, any future change to `DEFAULT_LOG_FILTER` that drops
    /// the wasmtime/cranelift mute directives would silently reintroduce the
    /// flood.
    #[test]
    fn default_filter_mutes_wasmtime_below_warn() {
        let events = capture_events(EnvFilter::new(DEFAULT_LOG_FILTER), || {
            // Wasmtime / cranelift at TRACE/DEBUG/INFO — must be muted.
            tracing::trace!(target: "wasmtime", "compile in 0ns");
            tracing::debug!(target: "wasmtime", "translate to CLIF");
            tracing::info!(target: "wasmtime_cranelift", "function 473");
            tracing::info!(target: "wasmtime_jit", "compiled");
            tracing::info!(target: "wasmtime_wasi", "stdio");
            tracing::info!(target: "cranelift_codegen", "regalloc");
            tracing::info!(target: "cranelift_frontend", "lowering");
            tracing::info!(target: "cranelift_wasm", "translating");
            tracing::debug!(target: "regalloc2", "allocation");
            // At WARN — must pass.
            tracing::warn!(target: "wasmtime", "real wasmtime warning");
            // sqlx at INFO — must be muted (query spam).
            tracing::info!(target: "sqlx", "query result");
            tracing::warn!(target: "sqlx", "slow query");
            // Our crates at INFO — must pass.
            tracing::info!(target: "runtara_server", "server started");
            tracing::info!(target: "runtara_environment", "instance running");
            tracing::info!(target: "runtara_workflows", "compiled workflow");
        });

        let targets: Vec<_> = events.iter().map(|(t, l)| (t.as_str(), *l)).collect();

        // Things that MUST NOT be in the captured set
        for (target, level) in &[
            ("wasmtime", tracing::Level::TRACE),
            ("wasmtime", tracing::Level::DEBUG),
            ("wasmtime", tracing::Level::INFO),
            ("wasmtime_cranelift", tracing::Level::INFO),
            ("wasmtime_jit", tracing::Level::INFO),
            ("wasmtime_wasi", tracing::Level::INFO),
            ("cranelift_codegen", tracing::Level::INFO),
            ("cranelift_frontend", tracing::Level::INFO),
            ("cranelift_wasm", tracing::Level::INFO),
            ("regalloc2", tracing::Level::DEBUG),
            ("sqlx", tracing::Level::INFO),
        ] {
            assert!(
                !targets.contains(&(*target, *level)),
                "{} at {} should be filtered out by DEFAULT_LOG_FILTER, but it passed: {:?}",
                target,
                level,
                targets
            );
        }

        // Things that MUST be in the captured set
        for (target, level) in &[
            ("wasmtime", tracing::Level::WARN),
            ("sqlx", tracing::Level::WARN),
            ("runtara_server", tracing::Level::INFO),
            ("runtara_environment", tracing::Level::INFO),
            ("runtara_workflows", tracing::Level::INFO),
        ] {
            assert!(
                targets.contains(&(*target, *level)),
                "{} at {} should pass DEFAULT_LOG_FILTER, but it was filtered: {:?}",
                target,
                level,
                targets
            );
        }
    }

    #[test]
    fn broad_rust_log_still_mutes_wasmtime_below_warn() {
        let filter = EnvFilter::new(effective_log_filter(Some("debug")));
        let events = capture_events(filter, || {
            tracing::debug!(target: "runtara_server", "app debug should pass");
            tracing::debug!(target: "wasmtime", "wasmtime debug should be muted");
            tracing::debug!(target: "cranelift_codegen", "cranelift debug should be muted");
            tracing::warn!(target: "wasmtime", "wasmtime warn should pass");
        });

        let targets: Vec<_> = events.iter().map(|(t, l)| (t.as_str(), *l)).collect();
        assert!(targets.contains(&("runtara_server", tracing::Level::DEBUG)));
        assert!(!targets.contains(&("wasmtime", tracing::Level::DEBUG)));
        assert!(!targets.contains(&("cranelift_codegen", tracing::Level::DEBUG)));
        assert!(targets.contains(&("wasmtime", tracing::Level::WARN)));
    }

    #[test]
    fn targeted_rust_log_is_not_broadened() {
        assert_eq!(
            effective_log_filter(Some("runtara_server=debug")),
            "runtara_server=debug"
        );
        assert_eq!(effective_log_filter(Some("error")), "error");
        assert_eq!(effective_log_filter(Some("off")), "off");
    }

    /// Sanity-check that explicit target overrides still work — support
    /// requires being able to escalate wasmtime to trace for one-off debugging
    /// without code changes.
    #[test]
    fn explicit_rust_log_target_override_allows_wasmtime_trace() {
        let filter = EnvFilter::new(effective_log_filter(Some("debug,wasmtime=trace")));
        let events = capture_events(filter, || {
            tracing::trace!(target: "wasmtime", "should pass under wasmtime=trace");
            tracing::debug!(target: "wasmtime_cranelift", "still muted without explicit override");
        });
        let targets: Vec<_> = events.iter().map(|(t, l)| (t.as_str(), *l)).collect();

        assert!(targets.contains(&("wasmtime", tracing::Level::TRACE)));
        assert!(!targets.contains(&("wasmtime_cranelift", tracing::Level::DEBUG)));
    }

    /// Every declared instrument must actually be written to.
    ///
    /// Four instruments here — worker executions total, active and duration,
    /// and the compilation queue size — were declared, constructed and exported
    /// with no write site anywhere in the workspace. They shipped a flat zero to
    /// whatever collector was configured, which is worse than exporting nothing:
    /// a dashboard reading "0 executions" looks like an answer, and nobody
    /// double-checks an answer. The same defect then recurred in
    /// step counters, which is how it earned a test rather than
    /// a note.
    ///
    /// No unit test can catch this from the inside: an instrument with no writer
    /// satisfies every assertion made about the instrument. So this reads the
    /// crate source and asserts each field of [`Metrics`] is reachable — either
    /// written directly from outside this module, or written inside a `record_*`
    /// helper here that itself has an outside caller.
    #[test]
    fn every_declared_instrument_is_written_somewhere() {
        use std::path::Path;

        let this_file = include_str!("mod.rs");

        // Field names, straight from the struct that declares them, so adding
        // an instrument enrolls it in this check automatically.
        let fields: Vec<String> = this_file
            .split(
                "pub struct Metrics {
    /// Source admissions, including replay and failure outcomes.
    pub admission_requests: Counter<u64>,
    /// Source admission latency in seconds.
    pub admission_duration: Histogram<f64>,",
            )
            .nth(1)
            .expect("Metrics struct")
            .split("\n}")
            .next()
            .expect("struct body")
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                let name = line.strip_prefix("pub ")?.split(':').next()?;
                (!name.is_empty() && name != "meter").then(|| name.to_string())
            })
            .collect();
        assert!(
            fields.len() > 5,
            "expected to parse the Metrics fields, got {fields:?}"
        );

        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut sources = Vec::new();
        collect_rs(&src, &mut sources);

        // Helpers defined here that reach an instrument on someone's behalf,
        // paired with whether anything outside actually calls them.
        let helper_has_caller = |helper: &str| -> bool {
            sources.iter().any(|(path, body)| {
                !path.ends_with("observability/mod.rs")
                    && body.lines().any(|l| {
                        !l.trim_start().starts_with("//") && l.contains(&format!("{helper}("))
                    })
            })
        };

        for field in &fields {
            let needle = format!(".{field}");

            let written_outside = sources.iter().any(|(path, body)| {
                !path.ends_with("observability/mod.rs")
                    && body
                        .lines()
                        .any(|l| !l.trim_start().starts_with("//") && l.contains(&needle))
            });
            if written_outside {
                continue;
            }

            // Otherwise it must be written by a helper here that is itself
            // called from outside — the shape the auth instruments use.
            let reached_via_live_helper = this_file
                .split("pub fn ")
                .skip(1)
                .filter(|block| block.contains(&needle))
                .filter_map(|block| block.split(['(', '<']).next())
                .any(|helper| helper_has_caller(helper.trim()));

            assert!(
                reached_via_live_helper,
                "instrument `{field}` is declared, constructed and exported, but \
                 nothing writes to it — it will publish a flat zero forever, \
                 which reads as an answer rather than as an absence. Wire it or \
                 delete the declaration."
            );
        }
    }

    /// Walk a directory collecting `.rs` sources as (path, contents).
    fn collect_rs(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs")
                && let Ok(body) = std::fs::read_to_string(&path)
            {
                out.push((path.display().to_string(), body));
            }
        }
    }
}
