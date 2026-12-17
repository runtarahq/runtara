// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The workflow API the server serves its runs.
//!
//! A run on the workflow API ABI (`wasi:cli/run`) runs on a runner and
//! reaches the server's `/v1` router over the run channel, each request with
//! the run's binding, derived from its launch's credential. This module is
//! what the router serves them from: [`ApiLaunches`] holds every launch
//! currently serving the API in this process, registered by its runtime host
//! when the run is placed and removed when the host takes the posted outcome
//! back.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use crate::blob_host::{BlobHost, blobs_for_run};
use crate::connection_resolver_host::{
    ConnectionResolverHost, ConnectionScopeHost, RunConnectionResolver, resolver_for_run,
};
use crate::control_host::{self, ControlAuthority, ControlHost};
use crate::database_host::{Operation, database_for_run};
use crate::instance_wait_host::{
    InstanceWaitAuthority, InstanceWaitError, InstanceWaitPoll, InstanceWaitRequest,
    InstanceWaitResolution, wait_instances_id,
};
use crate::operation_scope_host::{OperationIdentity, parse_agent_operation_key};
use crate::outbound_http::{ConnectionDestination, Destination, RequestOptions, send_bounded};
use crate::run_state_host::{
    RunStateAuthority, RunStateError, RunStateErrorCode, RunStateHost, check_state_read_key,
    state_operation_id,
};
use crate::runtime_host::{RuntimeHost, WorkflowApiControls};
use crate::sftp_host::sftp_for_run;
use crate::{
    DatabaseHost, InstanceWaitHost, OutboundHttpHost, PresignError, PresignErrorKind, PresignHost,
    SftpHost,
};
use async_trait::async_trait;
use axum::body::to_bytes;
use bytes::Bytes;
use runtara_workflow_api::server::OutboundReply;
use runtara_workflow_api::server::{
    CheckpointWrite, CustomSignalNotice, Event, LaunchState, LifecycleSignal, MemoryReceiptStore,
    ReceiptStore, WorkflowApiBackend, WorkflowApiState, router,
};
use runtara_workflow_api::{
    ApiError, Binding, Caps, ControlCall, ErrorCode, InputRead, OutboundDestination,
    OutboundFailure, OutboundMeta, PostedOutcome, RunInfo, SqlOperation,
};

/// One launch serving the workflow API.
pub struct LaunchSlot {
    binding: Binding,
    info: RunInfo,
    input: Vec<u8>,
    outcome: Mutex<Option<PostedOutcome>>,
    /// The run's runtime host, which serves its run services with the lease
    /// fencing it already applies. Weak: the host's drop releases the slot.
    runtime: Weak<dyn RuntimeHost>,
    controls: WorkflowApiControls,
    /// Connection resolution of this launch, with its per-run cache.
    resolver: std::sync::OnceLock<Arc<RunConnectionResolver>>,
    /// Operations this launch entered and has not left, by operation id.
    operations: Mutex<HashMap<String, OperationIdentity>>,
    /// A failure the run may not recover from, which ends it as trapped
    /// whatever it does next.
    fault: Mutex<Option<String>>,
    /// A launch outside any run (an agent test call, an isolated child): it
    /// is served the connection, HTTP, SQL and presign endpoints, and nothing
    /// that needs a run. `None` for a run's launch.
    standalone: Option<StandaloneControl>,
    /// Optional per-launch in-memory state host override (for ephemeral REPL calls).
    run_state_override: Option<Arc<dyn RunStateHost>>,
    /// Optional per-launch read-only blob host override (for dry runs).
    blob_host_override: Option<Arc<dyn BlobHost>>,
    /// A compile run on a compiler elsewhere (M7.15): the components it may
    /// fetch and what it made. `None` for every other launch.
    compile: Option<CompileWork>,
    /// A connection type's hook: what answers its requests, and how many it
    /// may still make. `None` for every other launch.
    hook: Option<HookWork>,
    /// True when this launch is an upgrade check's shadow replay. Stored
    /// immutably on the slot so the shadow allowlist fails closed even if
    /// `runtime` is dropped on cancellation before `finish` runs.
    shadow: bool,
    /// True when this launch was created with a live [`RuntimeHost`]. If its
    /// `Weak` later expires, `launch_state` fences the launch rather than
    /// treating it as active.
    had_runtime: bool,
    /// Instance waits this launch registered whose last read was pending.
    /// A suspension it posts wakes on them too, as the old ABI's host
    /// attached them to the run's result.
    pending_waits: Mutex<Vec<String>>,
    /// When this launch's lease was last read from the store.
    lease_checked: Mutex<Option<std::time::Instant>>,
    /// What this launch may still append through `POST /v1/events`.
    events: Mutex<crate::event_budget::EventBudget>,
    /// Immutable within-tenant permission set attached to this launch.
    permissions: Arc<runtara_dsl::run_permissions::RunPermissions>,
    /// Per-launch cache of space/tag connection scope evaluations, keyed by
    /// `connection_id`. Only used when `permissions.connections` references
    /// `spaces` or `tags`.
    connection_scope_cache: Mutex<HashMap<String, bool>>,
    /// Woken when the launch posts its outcome: its runner waits on this
    /// rather than polling for the outcome.
    posted: tokio::sync::Notify,
}

/// What answers a connection hook's `/v1/http` (`begin_connection_hook`):
/// the engine's, which sends each request through seal with the connection's
/// parameters and the authorization just granted, held for the hook alone
/// and never stored. The hook names no connection: it has the one.
#[async_trait]
pub trait ConnectionHookHttp: Send + Sync {
    async fn send(
        &self,
        meta: OutboundMeta,
        body: Option<Vec<u8>>,
    ) -> Result<OutboundReply, (OutboundFailure, Vec<u8>)>;
}

/// A connection hook's launch: where its requests go, and how many it may
/// still make.
struct HookWork {
    http: Arc<dyn ConnectionHookHttp>,
    remaining: Mutex<u32>,
}

/// What a connection hook's launch is served: its input, its outcome and
/// the requests it makes for its connection.
fn hook_path(path: &str) -> bool {
    matches!(
        path,
        "/v1/run" | "/v1/run/input" | "/v1/run/outcome" | "/v1/http"
    )
}

/// A compile launch's components, which it may fetch by SHA-256, and the
/// composed component it made.
struct CompileWork {
    components: std::collections::BTreeMap<String, std::path::PathBuf>,
    made: Mutex<Made>,
}

/// What a compile launch is handing back: its parts so far, by index, of the
/// component whose SHA-256 and part count its first part named, and the
/// whole once every part is in and its SHA-256 checked.
#[derive(Default)]
struct Made {
    expected: Option<(String, u32)>,
    parts: std::collections::BTreeMap<u32, Vec<u8>>,
    whole: Option<Vec<u8>>,
}

/// How often a launch's lease is read again while it calls the workflow API.
const LEASE_RECHECK: std::time::Duration = std::time::Duration::from_secs(1);

impl LaunchSlot {
    fn track_wait(&self, wait_id: &str, poll: &InstanceWaitPoll) {
        let mut pending = self.pending_waits.lock().expect("pending waits poisoned");
        pending.retain(|id| id != wait_id);
        if poll.resolution.is_none() {
            pending.push(wait_id.to_string());
        }
    }
}

/// The launches of this process that currently serve the workflow API, by
/// launch id, and their idempotency receipts.
pub struct ApiLaunches {
    slots: Mutex<HashMap<String, Arc<LaunchSlot>>>,
    /// In memory by default: an embedded launch lives in one process.
    receipts: Arc<dyn ReceiptStore>,
    /// The published-state service the runner gives the old ABI as well.
    run_state: std::sync::OnceLock<Arc<dyn RunStateHost>>,
    /// The instance-wait service, once the runner is given one.
    instance_waits: std::sync::OnceLock<Arc<dyn InstanceWaitHost>>,
    /// The connection services the runner gives the old ABI as well.
    pub(crate) outbound_http: std::sync::OnceLock<Arc<dyn OutboundHttpHost>>,
    /// Per-runner override for streamed outbound HTTP timeouts (falls back to
    /// [`crate::outbound_http::StreamLimits::from_env`] when unset).
    stream_limits: std::sync::OnceLock<crate::outbound_http::StreamLimits>,
    pub(crate) database: std::sync::OnceLock<Arc<dyn DatabaseHost>>,
    pub(crate) sftp: std::sync::OnceLock<Arc<dyn SftpHost>>,
    pub(crate) blobs: std::sync::OnceLock<Arc<dyn BlobHost>>,
    pub(crate) connection_resolver: std::sync::OnceLock<Arc<dyn ConnectionResolverHost>>,
    pub(crate) connection_scope: std::sync::OnceLock<Arc<dyn ConnectionScopeHost>>,
    /// The control service the runner gives the old ABI as well.
    pub(crate) control: std::sync::OnceLock<Arc<dyn ControlHost>>,
    /// Host-side presigned URL service backed by seal.
    pub(crate) presign: std::sync::OnceLock<Arc<dyn PresignHost>>,
    /// Paces each tenant's calls that start external work, once given one.
    limiter: std::sync::OnceLock<Arc<dyn runtara_workflow_api::server::CallLimiter>>,
    /// Compiles queued for each tenant's warm compiler (SYN-930).
    compiles: crate::compile_worker::CompileQueues,
    /// The run channel's per-launch credentials ([`crate::run_channel`]).
    credentials: Arc<crate::run_channel::RunCredentials>,
}

impl Default for ApiLaunches {
    fn default() -> Self {
        Self {
            slots: Mutex::default(),
            receipts: Arc::new(MemoryReceiptStore::default()),
            run_state: std::sync::OnceLock::new(),
            instance_waits: std::sync::OnceLock::new(),
            outbound_http: std::sync::OnceLock::new(),
            stream_limits: std::sync::OnceLock::new(),
            limiter: std::sync::OnceLock::new(),
            database: std::sync::OnceLock::new(),
            sftp: std::sync::OnceLock::new(),
            blobs: std::sync::OnceLock::new(),
            connection_resolver: std::sync::OnceLock::new(),
            connection_scope: std::sync::OnceLock::new(),
            control: std::sync::OnceLock::new(),
            presign: std::sync::OnceLock::new(),
            compiles: Default::default(),
            credentials: Default::default(),
        }
    }
}

impl ApiLaunches {
    /// Launches whose published state is served by `run_state`.
    pub fn with_run_state(run_state: Arc<dyn RunStateHost>) -> Self {
        let launches = Self::default();
        let _ = launches.run_state.set(run_state);
        launches
    }

    /// Serve published state with `run_state`, for launches made before the
    /// host had it (a runner built after the router was mounted).
    pub fn set_run_state(&self, run_state: Arc<dyn RunStateHost>) -> Result<(), String> {
        self.run_state
            .set(run_state)
            .map_err(|_| "run state already configured for the workflow API".to_string())
    }

    /// Pace each tenant's calls that start external work with `limiter`,
    /// including through routers made before it was given.
    pub fn set_call_limiter(
        &self,
        limiter: Arc<dyn runtara_workflow_api::server::CallLimiter>,
    ) -> Result<(), String> {
        self.limiter
            .set(limiter)
            .map_err(|_| "a call limiter is already configured".to_string())
    }

    /// Keep idempotency receipts in `receipts` instead of in memory, for
    /// launches that outlive the serving process.
    pub fn with_receipts(mut self, receipts: Arc<dyn ReceiptStore>) -> Self {
        self.receipts = receipts;
        self
    }

    /// Start serving `binding`'s launch. A launch begins once.
    pub fn begin(
        &self,
        binding: Binding,
        info: RunInfo,
        input: Vec<u8>,
        runtime: Weak<dyn RuntimeHost>,
        controls: WorkflowApiControls,
    ) -> Result<(), String> {
        self.begin_with_permissions(binding, info, input, runtime, controls, None)
    }

    /// Start serving `binding`'s launch with an immutable within-tenant
    /// permission set (`None` = unrestricted tenant authority).
    pub fn begin_with_permissions(
        &self,
        binding: Binding,
        info: RunInfo,
        input: Vec<u8>,
        runtime: Weak<dyn RuntimeHost>,
        controls: WorkflowApiControls,
        permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
    ) -> Result<(), String> {
        let mut slots = self.slots.lock().expect("workflow API launches poisoned");
        if slots.contains_key(&binding.launch_id) {
            return Err(format!(
                "launch {} already serves the workflow API",
                binding.launch_id
            ));
        }
        let upgraded = runtime.upgrade();
        let run_state_override = upgraded.as_ref().and_then(|r| r.run_state_override());
        let blob_host_override = upgraded.as_ref().and_then(|r| r.blob_host_override());
        let shadow = upgraded.as_ref().is_some_and(|r| r.is_shadow());
        let had_runtime = upgraded.is_some();
        drop(upgraded);
        let permissions = Arc::new(permissions.unwrap_or_default());
        slots.insert(
            binding.launch_id.clone(),
            Arc::new(LaunchSlot {
                binding,
                info,
                input,
                outcome: Mutex::new(None),
                runtime,
                controls,
                resolver: std::sync::OnceLock::new(),
                operations: Mutex::default(),
                fault: Mutex::default(),
                standalone: None,
                run_state_override,
                blob_host_override,
                compile: None,
                hook: None,
                shadow,
                had_runtime,
                pending_waits: Mutex::default(),
                lease_checked: Mutex::default(),
                events: Mutex::new(crate::event_budget::EventBudget::new(
                    std::time::Instant::now(),
                )),
                permissions,
                connection_scope_cache: Mutex::default(),
                posted: tokio::sync::Notify::new(),
            }),
        );
        Ok(())
    }

    /// Start serving `binding` as a standalone launch: a call outside any run,
    /// such as an agent's test invocation, which reaches only the endpoints
    /// that need no run.
    pub fn begin_standalone(
        &self,
        binding: Binding,
        control: StandaloneControl,
    ) -> Result<(), String> {
        self.begin_standalone_with_alarm(binding, control, None)
    }

    /// [`Self::begin_standalone`] for a workflow store without a run, which
    /// still owns its cleanup alarm (`POST /v1/run/alarm`).
    pub(crate) fn begin_standalone_with_alarm(
        &self,
        binding: Binding,
        control: StandaloneControl,
        cleanup_alarm: Option<crate::cleanup_alarm::CleanupAlarmState>,
    ) -> Result<(), String> {
        let mut slots = self.slots.lock().expect("workflow API launches poisoned");
        if slots.contains_key(&binding.launch_id) {
            return Err(format!(
                "launch {} already serves the workflow API",
                binding.launch_id
            ));
        }
        let info = RunInfo {
            instance_id: binding.instance_id.clone(),
            tenant_id: binding.tenant_id.clone(),
            workflow_id: None,
            version: None,
            attempt: None,
            launch_kind: "standalone".into(),
            debug: false,
            dry_run: false,
            deadline_ms: None,
            api_version: runtara_workflow_api::api_version(),
            capability_id: None,
        };
        slots.insert(
            binding.launch_id.clone(),
            Arc::new(LaunchSlot {
                binding,
                info,
                input: Vec::new(),
                outcome: Mutex::new(None),
                runtime: Weak::<NoRun>::new(),
                controls: WorkflowApiControls {
                    shorten_deadline: Arc::new(|_| {}),
                    cleanup_alarm,
                    alarm_shortens_deadline: false,
                },
                resolver: std::sync::OnceLock::new(),
                operations: Mutex::default(),
                fault: Mutex::default(),
                standalone: Some(control),
                run_state_override: None,
                blob_host_override: None,
                compile: None,
                hook: None,
                shadow: false,
                had_runtime: false,
                pending_waits: Mutex::default(),
                lease_checked: Mutex::default(),
                events: Mutex::new(crate::event_budget::EventBudget::new(
                    std::time::Instant::now(),
                )),
                permissions: Arc::new(runtara_dsl::run_permissions::RunPermissions::unrestricted()),
                connection_scope_cache: Mutex::default(),
                posted: tokio::sync::Notify::new(),
            }),
        );
        Ok(())
    }

    /// Start serving `binding` as a compile on a compiler elsewhere (M7.15): a
    /// standalone launch with no trusted execution or control, whose input
    /// is the compile request and which may fetch `components` (each file by
    /// its SHA-256) and hand back one composed component, which
    /// [`Self::made`] takes.
    pub fn begin_compile(
        &self,
        binding: Binding,
        request: Vec<u8>,
        components: std::collections::BTreeMap<String, std::path::PathBuf>,
    ) -> Result<(), String> {
        let launch_id = binding.launch_id.clone();
        self.begin_standalone(binding, StandaloneControl::Denied)?;
        let mut slots = self.slots.lock().expect("workflow API launches poisoned");
        let slot = slots
            .get_mut(&launch_id)
            .and_then(Arc::get_mut)
            .ok_or_else(|| format!("launch {launch_id} is already in use"))?;
        slot.input = request;
        slot.info.launch_kind = "compile".into();
        slot.compile = Some(CompileWork {
            components,
            made: Mutex::default(),
        });
        Ok(())
    }

    /// Start serving `binding` as a call of one agent's capability with no
    /// run behind it (a test of it): a standalone launch whose input is
    /// `input`, with the trusted execution and control a test call is given,
    /// and `runtime` for what a run would ask of its own
    /// ([`crate::runtime_host::CallWithNoRun`]). What it posts as its outcome
    /// [`Self::finish`] answers.
    pub fn begin_test(
        &self,
        binding: Binding,
        input: Vec<u8>,
        control: StandaloneControl,
        runtime: Weak<dyn RuntimeHost>,
    ) -> Result<(), String> {
        self.begin_test_with_permissions(binding, input, control, runtime, None)
    }

    /// [`Self::begin_test`] with an immutable within-tenant permission ceiling
    /// (for restricted API keys or explicit caller narrowing).
    pub fn begin_test_with_permissions(
        &self,
        binding: Binding,
        input: Vec<u8>,
        control: StandaloneControl,
        runtime: Weak<dyn RuntimeHost>,
        permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
    ) -> Result<(), String> {
        let launch_id = binding.launch_id.clone();
        self.begin_standalone(binding, control)?;
        let mut slots = self.slots.lock().expect("workflow API launches poisoned");
        let slot = slots
            .get_mut(&launch_id)
            .and_then(Arc::get_mut)
            .ok_or_else(|| format!("launch {launch_id} is already in use"))?;
        slot.input = input;
        slot.info.launch_kind = "test".into();
        // A guest that is a workflow of one step asks what a run asks (its
        // checkpoints, whether it was told to stop): a call has a runtime of
        // its own for that, which keeps nothing.
        let upgraded = runtime.upgrade();
        slot.run_state_override = upgraded.as_ref().and_then(|r| r.run_state_override());
        slot.blob_host_override = upgraded.as_ref().and_then(|r| r.blob_host_override());
        slot.shadow = upgraded.as_ref().is_some_and(|r| r.is_shadow());
        slot.had_runtime = upgraded.is_some();
        drop(upgraded);
        slot.runtime = runtime;
        if let Some(permissions) = permissions {
            slot.permissions = Arc::new(permissions);
        }
        Ok(())
    }

    /// Start serving `binding` as a connection type's hook: a standalone
    /// launch with no trusted execution or control, whose input is `input`,
    /// served its run, input, outcome and `/v1/http`, which `http` answers,
    /// at most `max_requests` times. What it posts as its outcome
    /// [`Self::finish`] answers.
    pub fn begin_connection_hook(
        &self,
        binding: Binding,
        input: Vec<u8>,
        http: Arc<dyn ConnectionHookHttp>,
        max_requests: u32,
    ) -> Result<(), String> {
        let launch_id = binding.launch_id.clone();
        self.begin_standalone(binding, StandaloneControl::Denied)?;
        let mut slots = self.slots.lock().expect("workflow API launches poisoned");
        let slot = slots
            .get_mut(&launch_id)
            .and_then(Arc::get_mut)
            .ok_or_else(|| format!("launch {launch_id} is already in use"))?;
        slot.input = input;
        slot.info.launch_kind = "connection-hook".into();
        slot.hook = Some(HookWork {
            http,
            remaining: Mutex::new(max_requests),
        });
        Ok(())
    }

    /// Start serving `binding` as its tenant's warm compiler (SYN-930): a
    /// compile launch whose input is `settings` and which takes its tenant's
    /// compiles from [`Self::submit_compile`], one after another, over
    /// `/v1/compiles/*`, and is served nothing else of the API.
    pub fn begin_compile_worker(&self, binding: Binding, settings: Vec<u8>) -> Result<(), String> {
        let launch_id = binding.launch_id.clone();
        self.begin_compile(binding, settings, Default::default())?;
        let mut slots = self.slots.lock().expect("workflow API launches poisoned");
        let slot = slots
            .get_mut(&launch_id)
            .and_then(Arc::get_mut)
            .ok_or_else(|| format!("launch {launch_id} is already in use"))?;
        slot.info.launch_kind = COMPILE_WORKER.into();
        Ok(())
    }

    /// Queues `tenant`'s compile of `request` for its warm compiler, which may
    /// fetch `components` (each file by its SHA-256): its id, and its result.
    pub fn submit_compile(
        &self,
        tenant: &str,
        request: Vec<u8>,
        components: std::collections::BTreeMap<String, std::path::PathBuf>,
    ) -> (
        String,
        tokio::sync::oneshot::Receiver<crate::compile_worker::CompileResult>,
    ) {
        self.compiles.submit(tenant, request, components)
    }

    /// Forgets a queued compile: its result ends with an error.
    pub fn cancel_compile(&self, id: &str) {
        self.compiles.cancel(id);
    }

    /// The warm compiler `binding` serves, if it is one: its tenant and launch.
    fn compile_worker(&self, binding: &Binding) -> Option<(String, String)> {
        self.slot(binding)
            .filter(|slot| slot.info.launch_kind == COMPILE_WORKER)
            .map(|slot| {
                (
                    slot.binding.tenant_id.clone(),
                    slot.binding.launch_id.clone(),
                )
            })
    }

    /// Takes the composed component a compile launch handed back, if it did.
    pub fn made(&self, launch_id: &str) -> Option<Vec<u8>> {
        let slot = self
            .slots
            .lock()
            .expect("workflow API launches poisoned")
            .get(launch_id)
            .cloned()?;
        slot.compile
            .as_ref()?
            .made
            .lock()
            .expect("compile output poisoned")
            .whole
            .take()
    }

    /// A run channel credential for `launch_id`, which must be serving: the
    /// bearer its runner presents on [`Self::credentialed_router`]. Calls
    /// with it wait until [`Self::open_start`]; it is revoked when the launch
    /// finishes. Never log it.
    pub fn mint_credential(&self, launch_id: &str) -> Result<String, String> {
        let binding = self
            .slots
            .lock()
            .expect("workflow API launches poisoned")
            .get(launch_id)
            .map(|slot| slot.binding.clone())
            .ok_or_else(|| format!("launch {launch_id} does not serve the workflow API"))?;
        Ok(self.credentials.mint(binding))
    }

    /// `launch_id`'s durable start is confirmed: its run channel calls are
    /// served from now on.
    pub fn open_start(&self, launch_id: &str) -> bool {
        self.credentials.open(launch_id)
    }

    /// `launch_id` will not start: its run channel calls are refused.
    pub fn refuse_start(&self, launch_id: &str) -> bool {
        self.credentials.refuse(launch_id)
    }

    /// The launch whose run channel credential `headers` carry, served or
    /// not yet started ([`crate::run_channel::RunCredentials::launch`]).
    pub fn credential_launch(&self, headers: &axum::http::HeaderMap) -> Option<Binding> {
        self.credentials.launch(headers)
    }

    /// The `/v1` router served over the run channel: each request's binding
    /// is the one its bearer credential names ([`crate::run_channel`]).
    pub fn credentialed_router(self: &Arc<Self>) -> axum::Router {
        crate::run_channel::credentialed(self.router(), Arc::clone(&self.credentials))
    }

    /// Stop serving `launch_id` and hand back the outcome it posted, if any.
    /// Later requests from that launch are `fenced`, and its run channel
    /// credential is revoked.
    pub fn finish(&self, launch_id: &str) -> Option<PostedOutcome> {
        self.credentials.revoke(launch_id);
        let slot = self
            .slots
            .lock()
            .expect("workflow API launches poisoned")
            .remove(launch_id)?;
        // Receipts go asynchronously: this runs from a host's drop, too.
        let receipts = Arc::clone(&self.receipts);
        let forgotten = launch_id.to_string();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            // Receipts are kept per launch across tenants: the platform's work.
            runtime.spawn(runtara_tenant_scope::system(async move {
                if let Err(error) = receipts.forget_launch(&forgotten).await {
                    tracing::warn!(%error, launch_id = %forgotten, "forgetting workflow API receipts");
                }
            }));
        }
        slot.outcome
            .lock()
            .expect("workflow API outcome poisoned")
            .take()
    }

    /// Serve outbound HTTP with `service`, the one the old ABI uses.
    pub fn set_outbound_http(&self, service: Arc<dyn OutboundHttpHost>) -> Result<(), String> {
        self.outbound_http
            .set(service)
            .map_err(|_| "outbound HTTP already configured for the workflow API".to_string())
    }

    /// Override streamed outbound HTTP timeouts for runs served by these
    /// launches (defaults to [`crate::outbound_http::StreamLimits::from_env`]).
    pub fn set_stream_limits(
        &self,
        limits: crate::outbound_http::StreamLimits,
    ) -> Result<(), String> {
        self.stream_limits
            .set(limits)
            .map_err(|_| "stream limits already configured for the workflow API".to_string())
    }

    /// Serve SQL with `database`, the one the old ABI uses.
    pub fn set_database(&self, database: Arc<dyn DatabaseHost>) -> Result<(), String> {
        self.database
            .set(database)
            .map_err(|_| "database already configured for the workflow API".to_string())
    }

    /// Serve SFTP operations with `sftp`.
    pub fn set_sftp(&self, sftp: Arc<dyn SftpHost>) -> Result<(), String> {
        self.sftp
            .set(sftp)
            .map_err(|_| "sftp already configured for the workflow API".to_string())
    }

    /// Serve host-mediated `BlobRef` operations (`/v1/blobs/*`) with `blobs`.
    pub fn set_blobs(&self, blobs: Arc<dyn BlobHost>) -> Result<(), String> {
        self.blobs
            .set(blobs)
            .map_err(|_| "blobs already configured for the workflow API".to_string())
    }

    /// Serve connection descriptors and resources with `resolver`.
    pub fn set_connection_resolver(
        &self,
        resolver: Arc<dyn ConnectionResolverHost>,
    ) -> Result<(), String> {
        self.connection_resolver
            .set(resolver)
            .map_err(|_| "connection resolver already configured for the workflow API".to_string())
    }

    /// Evaluate space/tag connection permission rules with `host`.
    pub fn set_connection_scope_host(
        &self,
        host: Arc<dyn ConnectionScopeHost>,
    ) -> Result<(), String> {
        self.connection_scope.set(host).map_err(|_| {
            "connection scope host already configured for the workflow API".to_string()
        })
    }

    /// Serve `/v1/instances` with `host`, the control service of the old ABI.
    pub fn set_control_host(&self, host: Arc<dyn ControlHost>) -> Result<(), String> {
        self.control
            .set(host)
            .map_err(|_| "control host already configured for the workflow API".to_string())
    }

    /// Serve `/v1/connections/{id}/presign` with `host`.
    pub fn set_presign_host(&self, host: Arc<dyn PresignHost>) -> Result<(), String> {
        self.presign
            .set(host)
            .map_err(|_| "presign host already configured for the workflow API".to_string())
    }

    /// Serve instance waits with `host`, the one the runner gives the old ABI.
    pub fn set_instance_wait_host(&self, host: Arc<dyn InstanceWaitHost>) -> Result<(), String> {
        self.instance_waits
            .set(host)
            .map_err(|_| "instance wait host already configured".to_string())
    }

    /// Enforce `slot.permissions.connections` for `connection_id` before any
    /// connection-bearing endpoint dispatches to a backend.
    ///
    /// Fast path: `any` and `ids`-only rules decide in memory with no database
    /// round-trip. Space/tag rules consult [`ConnectionScopeHost`] and cache
    /// the boolean decision per `connection_id` for the lifetime of the launch.
    /// Missing hosts or evaluation errors fail closed.
    async fn check_connection_permission(
        &self,
        binding: &Binding,
        slot: &LaunchSlot,
        operation: &str,
        connection_id: &str,
    ) -> Result<(), String> {
        let audit_denied = |reason: &str| {
            tracing::warn!(
                target: "runtara::run_permissions",
                tenant_id = %binding.tenant_id,
                instance_id = %binding.instance_id,
                launch_id = %binding.launch_id,
                operation,
                connection_id,
                reason,
                "run permission denied connection access"
            );
        };
        if let Some(allowed) = slot.permissions.connections.fast_check_id(connection_id) {
            if allowed {
                return Ok(());
            }
            audit_denied("connection_scope_denied");
            return Err(format!(
                "Run permissions do not allow access to connection '{connection_id}'"
            ));
        }
        if let Some(cached) = slot
            .connection_scope_cache
            .lock()
            .expect("connection scope cache poisoned")
            .get(connection_id)
            .copied()
        {
            if cached {
                return Ok(());
            }
            audit_denied("connection_scope_denied_cached");
            return Err(format!(
                "Run permissions do not allow access to connection '{connection_id}'"
            ));
        }
        let Some(evaluator) = self.connection_scope.get() else {
            audit_denied("connection_scope_host_missing");
            return Err(format!(
                "Run permissions cannot verify access to connection '{connection_id}'"
            ));
        };
        match evaluator
            .allows_connection(
                &binding.tenant_id,
                connection_id,
                &slot.permissions.connections,
            )
            .await
        {
            Ok(allowed) => {
                slot.connection_scope_cache
                    .lock()
                    .expect("connection scope cache poisoned")
                    .insert(connection_id.to_owned(), allowed);
                if allowed {
                    Ok(())
                } else {
                    audit_denied("connection_scope_denied");
                    Err(format!(
                        "Run permissions do not allow access to connection '{connection_id}'"
                    ))
                }
            }
            Err(_) => {
                audit_denied("connection_scope_eval_failed");
                Err(format!(
                    "Run permissions could not verify access to connection '{connection_id}'"
                ))
            }
        }
    }

    /// Enforce `slot.permissions.public_http` for an unauthenticated public
    /// HTTP URL before dispatching to [`OutboundHttpHost`].
    fn check_public_http_permission(
        binding: &Binding,
        slot: &LaunchSlot,
        raw_url: &str,
    ) -> Result<(), String> {
        if slot.permissions.public_http.is_any() {
            return Ok(());
        }
        let host = url::Url::parse(raw_url)
            .ok()
            .and_then(|parsed| parsed.host_str().map(str::to_owned));
        let allowed = host
            .as_deref()
            .is_some_and(|h| slot.permissions.public_http.allows_host(h));
        if allowed {
            return Ok(());
        }
        tracing::warn!(
            target: "runtara::run_permissions",
            tenant_id = %binding.tenant_id,
            instance_id = %binding.instance_id,
            launch_id = %binding.launch_id,
            operation = "public_http",
            host = host.as_deref().unwrap_or("<invalid>"),
            "run permission denied public HTTP access"
        );
        Err(match host {
            Some(h) => {
                format!("Run permissions do not allow unauthenticated HTTP requests to host '{h}'")
            }
            None => {
                "Run permissions do not allow unauthenticated HTTP requests to this URL".to_owned()
            }
        })
    }

    /// Stop serving `launch_id`, dropping any outcome it posted. Idempotent.
    pub fn release(&self, launch_id: &str) {
        let _ = self.finish(launch_id);
    }

    /// Whether `launch_id` posted its outcome, without finishing it: a runner
    /// whose guest exited non-zero can tell a failed workflow from a trap.
    pub fn posted(&self, launch_id: &str) -> bool {
        let slots = self.slots.lock().expect("workflow API launches poisoned");
        slots.get(launch_id).is_some_and(|slot| {
            slot.outcome
                .lock()
                .expect("workflow API outcome poisoned")
                .is_some()
        })
    }

    /// Returns once `launch_id` has posted its outcome, or no longer serves.
    /// The run's end, for a runner whose guest runs elsewhere: it waits on
    /// this, not on its provider.
    pub async fn outcome_posted(&self, launch_id: &str) {
        loop {
            let Some(slot) = self
                .slots
                .lock()
                .expect("workflow API launches poisoned")
                .get(launch_id)
                .cloned()
            else {
                return;
            };
            let notified = slot.posted.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if slot
                .outcome
                .lock()
                .expect("workflow API outcome poisoned")
                .is_some()
            {
                return;
            }
            notified.await;
        }
    }

    /// When `launch_id`'s runner first used its run channel credential: the
    /// run's start, as far as its launch knows. `None` before.
    pub fn first_used(&self, launch_id: &str) -> Option<std::time::Instant> {
        self.credentials.first_used(launch_id)
    }

    /// The fault that ends `launch_id` as trapped, if one was recorded.
    pub fn fault(&self, launch_id: &str) -> Option<String> {
        let slots = self.slots.lock().expect("workflow API launches poisoned");
        slots
            .get(launch_id)?
            .fault
            .lock()
            .expect("launch fault poisoned")
            .clone()
    }

    /// Whether `launch_id`'s cleanup alarm expired, aborting the run.
    pub fn cleanup_aborted(&self, launch_id: &str) -> bool {
        let slots = self.slots.lock().expect("workflow API launches poisoned");
        slots
            .get(launch_id)
            .and_then(|slot| slot.controls.cleanup_alarm.as_ref())
            .is_some_and(|alarm| alarm.expired())
    }

    /// How many launches currently serve the API.
    pub fn serving(&self) -> usize {
        self.slots
            .lock()
            .expect("workflow API launches poisoned")
            .len()
    }

    /// The launch `binding` names, while it serves the API. An expired
    /// cleanup alarm has selected the run's abort: from then on it is served
    /// nothing, so no new call (an outcome, a signal acknowledgement) slips
    /// in between the guest's epoch checks.
    fn slot(&self, binding: &Binding) -> Option<Arc<LaunchSlot>> {
        self.slots
            .lock()
            .expect("workflow API launches poisoned")
            .get(&binding.launch_id)
            .filter(|slot| slot.binding == *binding)
            .filter(|slot| {
                !slot
                    .controls
                    .cleanup_alarm
                    .as_ref()
                    .is_some_and(|alarm| alarm.expired())
            })
            .cloned()
    }

    /// The services themselves, for a caller in this process that holds a
    /// launch's binding: what the HTTP routes are served from.
    pub fn backend(self: &Arc<Self>) -> Arc<dyn runtara_workflow_api::server::WorkflowApiBackend> {
        Arc::new(Backend(Arc::clone(self)))
    }

    /// The `/v1` router over these launches, for a host whose guests run
    /// elsewhere (a VM behind a gateway). The caller attaches each request's
    /// [`Binding`] as an extension, derived from where the request came from,
    /// never from the request itself.
    pub fn router(self: &Arc<Self>) -> axum::Router {
        let launches = Arc::clone(self);
        router(WorkflowApiState {
            backend: Arc::new(Backend(Arc::clone(self))),
            receipts: Arc::clone(&self.receipts),
            limiter: Some(Arc::new(Paced(Arc::clone(self)))),
            caps: Caps::default(),
        })
        .merge(compile_worker_routes(Arc::clone(self)))
        // A compile launch is served its run, its input, its outcome and its
        // artifacts, and nothing else: a compiler a tenant's workflow
        // compromised reaches none of the tenant's connections, databases or
        // runs (M7.15). An upgrade check's replay is served the run's own
        // calls and nothing that reaches outside it; what else it tries is
        // recorded with the check.
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let launches = Arc::clone(&launches);
                async move {
                    let slot = request
                        .extensions()
                        .get::<Binding>()
                        .and_then(|binding| launches.slot(binding));
                    let compiling = slot.as_ref().is_some_and(|slot| slot.compile.is_some());
                    if compiling && !compile_path(request.uri().path()) {
                        return runtara_workflow_api::server::error_response(&ApiError::new(
                            ErrorCode::Denied,
                            "a compile launch is served only its run, input, outcome and artifacts",
                        ));
                    }
                    // A connection hook reaches its own connection and
                    // nothing else: no other connection, database, run or
                    // public URL.
                    let hooked = slot.as_ref().is_some_and(|slot| slot.hook.is_some());
                    if hooked && !hook_path(request.uri().path()) {
                        return runtara_workflow_api::server::error_response(&ApiError::new(
                            ErrorCode::Denied,
                            "a connection hook is served only its run, input, outcome and its connection's requests",
                        ));
                    }
                    if let Some(shadow_slot) = slot.as_ref().filter(|slot| slot.shadow) {
                        let Some(check) = shadow_slot.runtime.upgrade() else {
                            return runtara_workflow_api::server::error_response(&ApiError::new(
                                ErrorCode::Denied,
                                "the upgrade check has ended",
                            ));
                        };
                        if !crate::upgrade_check::served_to_a_check(
                            request.method(),
                            request.uri().path(),
                        ) {
                            check.shadow_violation(format!(
                                "{} {}",
                                request.method(),
                                request.uri().path()
                            ));
                            return runtara_workflow_api::server::error_response(&ApiError::new(
                                ErrorCode::Denied,
                                "an upgrade check is served only the run's own calls",
                            ));
                        }
                    }
                    next.run(request).await
                }
            },
        ))
    }
}

/// What a compile launch is served: a warm compiler's compiles among it.
fn compile_path(path: &str) -> bool {
    matches!(path, "/v1/run" | "/v1/run/input" | "/v1/run/outcome")
        || path.starts_with("/v1/artifacts/")
        || path.starts_with("/v1/compiles/")
}

/// A warm compiler's launch kind.
const COMPILE_WORKER: &str = "compile-worker";

/// A warm compiler's calls (SYN-930), each of its own tenant's compiles, and
/// only the one it took.
fn compile_worker_routes(launches: Arc<ApiLaunches>) -> axum::Router {
    use crate::compile_worker::Refusal;
    use axum::extract::{Path, Query, Request, State};
    use axum::http::{HeaderValue, StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};

    fn refused(refusal: Refusal) -> Response {
        let (code, message) = match refusal {
            Refusal::NotYours => (
                ErrorCode::Denied,
                "not a compile this worker took".to_owned(),
            ),
            Refusal::NotAComponent => (
                ErrorCode::Denied,
                "not a component of this compile".to_owned(),
            ),
            Refusal::BadPart(why) => (ErrorCode::Invalid, why.to_owned()),
            Refusal::Unavailable(why) => (ErrorCode::Unavailable, format!("artifact: {why}")),
        };
        runtara_workflow_api::server::error_response(&ApiError::new(code, message))
    }
    fn worker_of(launches: &ApiLaunches, request: &Request) -> Option<(String, String)> {
        request
            .extensions()
            .get::<Binding>()
            .and_then(|binding| launches.compile_worker(binding))
    }
    fn not_a_worker() -> Response {
        runtara_workflow_api::server::error_response(&ApiError::new(
            ErrorCode::Denied,
            "only a warm compiler takes compiles",
        ))
    }
    #[derive(serde::Deserialize)]
    struct Wait {
        wait_ms: Option<u64>,
    }
    #[derive(serde::Deserialize)]
    struct Slice {
        offset: Option<u64>,
        length: Option<u64>,
    }
    #[derive(serde::Deserialize)]
    struct Part {
        part: u32,
        parts: u32,
        encoding: Option<String>,
    }
    async fn next(
        State(launches): State<Arc<ApiLaunches>>,
        Query(wait): Query<Wait>,
        request: Request,
    ) -> Response {
        let Some((tenant, worker)) = worker_of(&launches, &request) else {
            return not_a_worker();
        };
        let wait = std::time::Duration::from_millis(wait.wait_ms.unwrap_or(0));
        match launches.compiles.next(&tenant, &worker, wait).await {
            Some((id, request)) => {
                let request: serde_json::Value = match serde_json::from_slice(&request) {
                    Ok(request) => request,
                    Err(_) => serde_json::Value::Null,
                };
                axum::Json(serde_json::json!({"id": id, "request": request})).into_response()
            }
            None => StatusCode::NO_CONTENT.into_response(),
        }
    }
    async fn fetch(
        State(launches): State<Arc<ApiLaunches>>,
        Path((id, sha256)): Path<(String, String)>,
        Query(slice): Query<Slice>,
        request: Request,
    ) -> Response {
        let Some((tenant, worker)) = worker_of(&launches, &request) else {
            return not_a_worker();
        };
        match launches
            .compiles
            .artifact(
                &id,
                &tenant,
                &worker,
                &sha256,
                slice.offset.unwrap_or(0),
                slice.length,
            )
            .await
        {
            Ok((bytes, size)) => {
                let mut response = Bytes::from(bytes).into_response();
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
                response.headers_mut().insert(
                    runtara_workflow_api::server::ARTIFACT_SIZE,
                    HeaderValue::from(size),
                );
                response
            }
            Err(refusal) => refused(refusal),
        }
    }
    async fn hand_back(
        State(launches): State<Arc<ApiLaunches>>,
        Path((id, sha256)): Path<(String, String)>,
        Query(part): Query<Part>,
        request: Request,
    ) -> Response {
        let Some((tenant, worker)) = worker_of(&launches, &request) else {
            return not_a_worker();
        };
        let Some(encoding) = crate::compile_worker::Encoding::named(part.encoding.as_deref())
        else {
            return refused(Refusal::BadPart("not an encoding of a hand-back"));
        };
        let bytes = match to_bytes(request.into_body(), 4 * 1024 * 1024).await {
            Ok(bytes) => bytes.to_vec(),
            Err(_) => return refused(Refusal::BadPart("the part is too large")),
        };
        match launches.compiles.hand_back(
            &id, &tenant, &worker, &sha256, part.part, part.parts, encoding, bytes,
        ) {
            Ok(whole) => axum::Json(serde_json::json!({"whole": whole})).into_response(),
            Err(refusal) => refused(refusal),
        }
    }
    #[derive(serde::Deserialize)]
    struct WithArtifact {
        artifact: Option<String>,
        encoding: Option<String>,
        compressed: Option<String>,
    }
    async fn outcome(
        State(launches): State<Arc<ApiLaunches>>,
        Path(id): Path<String>,
        Query(with): Query<WithArtifact>,
        request: Request,
    ) -> Response {
        let Some((tenant, worker)) = worker_of(&launches, &request) else {
            return not_a_worker();
        };
        let mut body = match to_bytes(request.into_body(), 4 * 1024 * 1024).await {
            Ok(body) => body.to_vec(),
            Err(_) => return refused(Refusal::BadPart("the outcome is too large")),
        };
        // What it made, in the same call: the outcome's length, the outcome,
        // then the component, taken whole before the outcome ends the compile;
        // the lot deflated when it says so.
        if let Some(sha256) = with.artifact {
            match with.compressed.as_deref() {
                None => {}
                Some("deflate") => {
                    use std::io::Read;
                    /// The most an outcome and what it made inflate to.
                    const INFLATED_LIMIT: u64 = 72 * 1024 * 1024;
                    let mut inflated = Vec::with_capacity(body.len() * 4);
                    let read = flate2::read::DeflateDecoder::new(body.as_slice())
                        .take(INFLATED_LIMIT + 1)
                        .read_to_end(&mut inflated);
                    if read.is_err() || inflated.len() as u64 > INFLATED_LIMIT {
                        return refused(Refusal::BadPart("the body does not inflate"));
                    }
                    body = inflated;
                }
                Some(_) => return refused(Refusal::BadPart("not a compression of a hand-back")),
            }
            let Some(encoding) = crate::compile_worker::Encoding::named(with.encoding.as_deref())
            else {
                return refused(Refusal::BadPart("not an encoding of a hand-back"));
            };
            let Some(len) = body
                .get(..4)
                .map(|len| u32::from_le_bytes(len.try_into().unwrap()) as usize)
                .filter(|len| 4 + len <= body.len())
            else {
                return refused(Refusal::BadPart("not an outcome and what it made"));
            };
            let made = body.split_off(4 + len);
            body.drain(..4);
            match launches
                .compiles
                .hand_back(&id, &tenant, &worker, &sha256, 0, 1, encoding, made)
            {
                Ok(true) => {}
                Ok(false) => return refused(Refusal::BadPart("what it made is not whole")),
                Err(refusal) => return refused(refusal),
            }
        }
        match launches.compiles.finish(&id, &tenant, &worker, body) {
            Ok(()) => StatusCode::NO_CONTENT.into_response(),
            Err(refusal) => refused(refusal),
        }
    }
    axum::Router::new()
        .route("/v1/compiles/next", get(next))
        .route(
            "/v1/compiles/{id}/artifacts/{sha256}",
            get(fetch).put(hand_back),
        )
        .route("/v1/compiles/{id}/outcome", post(outcome))
        .with_state(launches)
}

struct Backend(Arc<ApiLaunches>);

/// The limiter every registry without its own paces with.
static DEFAULT_LIMITER: std::sync::OnceLock<Arc<dyn runtara_workflow_api::server::CallLimiter>> =
    std::sync::OnceLock::new();

/// Pace the calls that start external work, in every registry not given a
/// limiter of its own, with `limiter`. Set once, at boot.
pub fn set_default_call_limiter(limiter: Arc<dyn runtara_workflow_api::server::CallLimiter>) {
    let _ = DEFAULT_LIMITER.set(limiter);
}

/// The launches' call limiter as it is when a call arrives.
struct Paced(Arc<ApiLaunches>);

#[async_trait::async_trait]
impl runtara_workflow_api::server::CallLimiter for Paced {
    async fn admit(&self, binding: &Binding) {
        if let Some(limiter) = self.0.limiter.get().or_else(|| DEFAULT_LIMITER.get()) {
            limiter.admit(binding).await;
        }
    }
}

impl Backend {
    /// The control host and the authority a child run of `binding`'s run is
    /// started and cancelled under. `operation` names the call site.
    fn child_control(
        &self,
        binding: &Binding,
        operation: Option<String>,
    ) -> Result<(Arc<dyn ControlHost>, ControlAuthority), ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.standalone.is_some() {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "child runs are not available in this context",
            ));
        }
        let host = self.0.control.get().cloned().ok_or_else(|| {
            ApiError::new(
                ErrorCode::Denied,
                "child runs are not available in this context",
            )
        })?;
        Ok((
            host,
            ControlAuthority {
                tenant: binding.tenant_id.clone(),
                caller: Some(binding.instance_id.clone()),
                operation,
                permissions: (*slot.permissions).clone(),
            },
        ))
    }

    /// Start (or, on a replay of the same call, find again) a child run.
    async fn start_child_run(
        &self,
        binding: &Binding,
        child: ChildRunBinding,
        start: runtara_workflow_api::TaskStart,
        input: Vec<u8>,
    ) -> Result<runtara_workflow_api::TaskStarted, ApiError> {
        if start.entry != runtara_workflow_api::TaskEntry::Workflow {
            return Err(ApiError::new(
                ErrorCode::Invalid,
                "a workflow child run takes the `workflow` entry",
            ));
        }
        let data: serde_json::Value = serde_json::from_slice(&input)
            .map_err(|error| ApiError::new(ErrorCode::Invalid, format!("child input: {error}")))?;
        // The child runs with the envelope every root run gets.
        let input = serde_json::to_vec(&serde_json::json!({"data": data, "variables": {}}))
            .expect("a JSON value serializes");
        let (host, authority) =
            self.child_control(binding, Some(child_operation(&start.context)))?;
        let started = host
            .start(
                &authority,
                control_host::StartRequest {
                    workflow_id: child.workflow_id,
                    version: child.version,
                    input,
                    run_label: None,
                    parent_close_policy: control_host::ParentClosePolicy::Cancel,
                    execution_timeout_ms: None,
                    permissions: None,
                },
            )
            .await
            .map_err(|error| {
                tracing::warn!(
                    instance_id = %binding.instance_id,
                    binding = %start.binding,
                    code = ?error.code,
                    message = %error.message,
                    "child run start refused"
                );
                control_host::json::api_error(&error)
            })?;
        Ok(runtara_workflow_api::TaskStarted {
            task_id: started.instance_id.clone(),
            instance_id: Some(started.instance_id),
        })
    }

    /// A child run's outcome once it has ended, waiting up to `wait_ms`.
    async fn child_run_outcome(
        &self,
        binding: &Binding,
        task_id: &str,
        wait_ms: u64,
    ) -> Result<Option<runtara_workflow_api::TaskOutcome>, ApiError> {
        use control_host::InstanceStatus;
        let (host, authority) = self.child_control(binding, None)?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        loop {
            let detail = host
                .get(&authority, task_id.to_owned())
                .await
                .map_err(|error| {
                    tracing::warn!(
                        instance_id = %binding.instance_id,
                        task_id,
                        code = ?error.code,
                        message = %error.message,
                        "child run read refused"
                    );
                    control_host::json::api_error(&error)
                })?;
            if detail.instance.parent_instance_id.as_deref() != Some(binding.instance_id.as_str()) {
                return Err(task_error("invalid-task", ErrorCode::NotFound));
            }
            let ended = match detail.instance.status {
                InstanceStatus::Completed => Some(child_completed(detail.terminal)),
                InstanceStatus::Failed => Some(child_failed(
                    detail.instance.termination_reason.as_deref(),
                    detail.terminal,
                )),
                InstanceStatus::Cancelled | InstanceStatus::NotStarted => {
                    Some(runtara_workflow_api::TaskOutcome::Cancelled)
                }
                InstanceStatus::Queued
                | InstanceStatus::Pending
                | InstanceStatus::Running
                | InstanceStatus::Suspended => None,
            };
            let now = tokio::time::Instant::now();
            if ended.is_some() || now >= deadline {
                return Ok(ended);
            }
            tokio::time::sleep((deadline - now).min(CHILD_RUN_POLL)).await;
        }
    }

    /// Request that a child run stop.
    async fn cancel_child_run(&self, binding: &Binding, task_id: &str) -> Result<(), ApiError> {
        let (host, authority) =
            self.child_control(binding, Some(format!("task-cancel:{task_id}")))?;
        host.cancel(
            &authority,
            control_host::CancelRequest {
                instance_id: task_id.to_owned(),
                reason: Some("cancelled by its parent".into()),
                grace_ms: None,
            },
        )
        .await
        .map_err(|error| control_host::json::api_error(&error))?;
        Ok(())
    }

    /// The runtime host of `binding`'s launch, while the launch is served.
    fn runtime(&self, binding: &Binding) -> Result<Arc<dyn RuntimeHost>, ApiError> {
        self.0
            .slot(binding)
            .and_then(|slot| slot.runtime.upgrade())
            .ok_or_else(not_serving)
    }
}

/// A runtime host refusal. The host's messages carry no payloads.
fn host_error(error: String) -> ApiError {
    ApiError::new(ErrorCode::Unavailable, error)
}

/// Managed-input refusals are the guest's own mistakes more often than not
/// (an unknown input, a malformed descriptor), so they are `invalid`.
fn input_error(error: String) -> ApiError {
    ApiError::new(ErrorCode::Invalid, error)
}

fn input_read(state: crate::runtime_host::RuntimeInputState) -> InputRead {
    use crate::runtime_host::RuntimeInputState;
    match state {
        RuntimeInputState::Open => InputRead::Open,
        RuntimeInputState::Accepted(accepted) => InputRead::Accepted {
            value: serde_json::from_slice(&accepted.payload).unwrap_or_else(|_| {
                serde_json::Value::String(String::from_utf8_lossy(&accepted.payload).into_owned())
            }),
            note: accepted.note,
            answered_by: accepted.answered_by,
            accepted_at: accepted.accepted_at,
        },
        RuntimeInputState::Closed(reason) => InputRead::Closed { reason },
    }
}

/// A connection service refusal; its messages carry no secrets.
fn connection_error(error: String) -> ApiError {
    ApiError::domain("connection-error", ErrorCode::Invalid, error)
}

/// A connection refusal from `RunPermissions`: permanent and non-retryable.
fn connection_denied_error(message: String) -> ApiError {
    let payload = serde_json::json!({
        "code": "CONNECTION_DENIED",
        "message": message,
    })
    .to_string();
    ApiError::domain("connection-error", ErrorCode::Denied, payload)
}

/// A SQL refusal from `RunPermissions`: serialized as a permanent
/// `DatabaseError` (`Outcome::NotStarted`, `retryable: false`).
fn database_denied_error(message: String) -> ApiError {
    let err = runtara_database_contract::DatabaseError {
        code: "CONNECTION_DENIED".into(),
        message,
        outcome: runtara_database_contract::Outcome::NotStarted,
        retryable: false,
        sqlstate: None,
        statement_index: None,
    };
    let details = serde_json::to_value(&err).expect("DatabaseError serializes");
    ApiError::domain("database-error", ErrorCode::Denied, err.message).with_details(details)
}

/// An outbound HTTP refusal from `RunPermissions` (`CONNECTION_DENIED` or
/// `HTTP_DESTINATION_DENIED`), carrying a 403 JSON envelope matching the
/// outbound proxy's error contract.
fn outbound_permission_denied(
    code: &str,
    message: &str,
    connection_id: Option<&str>,
) -> (OutboundFailure, Vec<u8>) {
    let mut body = serde_json::json!({
        "error": message,
        "code": code,
    });
    if let Some(id) = connection_id {
        body["connection_id"] = serde_json::Value::String(id.to_owned());
    }
    (
        OutboundFailure {
            code: code.to_owned(),
            message: message.to_owned(),
            status: Some(403),
            retry_after_ms: None,
        },
        serde_json::to_vec(&body).expect("JSON error body serializes"),
    )
}

/// An outbound call refused before it was sent, with the status the guest
/// sees it answered with.
fn outbound_refused(code: &str, message: &str, status: u16) -> (OutboundFailure, Vec<u8>) {
    let body = serde_json::json!({"error": message, "code": code});
    (
        OutboundFailure {
            code: code.to_owned(),
            message: message.to_owned(),
            status: Some(status),
            retry_after_ms: None,
        },
        serde_json::to_vec(&body).expect("JSON error body serializes"),
    )
}

/// The most bytes of blobs one outbound request may carry
/// (`RUNTARA_AI_DOCUMENT_MAX_BYTES`, 32 MiB by default).
fn blob_request_cap() -> u64 {
    static CAP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("RUNTARA_AI_DOCUMENT_MAX_BYTES")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(32 * 1024 * 1024)
    })
}

/// A database failure: the serialized `DatabaseError` goes in `details`.
fn database_error(error: String) -> ApiError {
    match serde_json::from_str::<serde_json::Value>(&error) {
        Ok(details) => {
            let message = details
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("database error")
                .to_string();
            ApiError::domain("database-error", ErrorCode::Invalid, message).with_details(details)
        }
        Err(_) => ApiError::domain("database-error", ErrorCode::Invalid, error),
    }
}

/// An SFTP refusal from `RunPermissions`: serialized as a permanent
/// `SftpError` (`ConnectionDenied`).
fn sftp_denied_error(message: String) -> ApiError {
    let err = runtara_sftp_contract::SftpError::new(
        runtara_sftp_contract::SftpErrorCode::ConnectionDenied,
        message,
    );
    let details = serde_json::to_value(&err).expect("SftpError serializes");
    ApiError::domain("sftp-error", ErrorCode::Denied, err.message).with_details(details)
}

/// An SFTP failure: the serialized `SftpError` goes in `details`.
fn sftp_error(error: String) -> ApiError {
    match serde_json::from_str::<serde_json::Value>(&error) {
        Ok(details) => {
            let message = details
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("SFTP error")
                .to_string();
            ApiError::domain("sftp-error", ErrorCode::Invalid, message).with_details(details)
        }
        Err(_) => ApiError::domain("sftp-error", ErrorCode::Invalid, error),
    }
}

fn wait_error(error: InstanceWaitError) -> ApiError {
    let message = error.message.clone();
    let mut api = match error.code.as_str() {
        "invalid" => ApiError::new(ErrorCode::Invalid, message),
        "denied" => ApiError::new(ErrorCode::Denied, message),
        "not-found" => ApiError::new(ErrorCode::NotFound, message),
        "too-large" => ApiError::new(ErrorCode::TooLarge, message),
        "replay-conflict" => ApiError::new(ErrorCode::ReplayConflict, message),
        "unavailable" => ApiError::new(ErrorCode::Unavailable, message),
        // `not-child`, `closed`: the request was refused as given.
        other => ApiError::domain(other, ErrorCode::Invalid, message),
    };
    api.retry_after_ms = error.retry_after_ms;
    api
}

/// A wait read as the API returns it: the old ABI's read plus its `waitId`.
fn wait_read(wait_id: &str, poll: &InstanceWaitPoll) -> Result<serde_json::Value, ApiError> {
    let mut read = serde_json::to_value(poll).map_err(|_| {
        ApiError::new(
            ErrorCode::Unavailable,
            "a finished run's result could not be read",
        )
    })?;
    read["waitId"] = serde_json::Value::String(wait_id.to_string());
    Ok(read)
}

fn state_error(error: RunStateError) -> ApiError {
    match error.code {
        RunStateErrorCode::Invalid => ApiError::new(ErrorCode::Invalid, error.message),
        RunStateErrorCode::TooLarge => ApiError::new(ErrorCode::TooLarge, error.message),
        RunStateErrorCode::NotRunning => {
            ApiError::domain("not-running", ErrorCode::Finished, error.message)
        }
        RunStateErrorCode::Unavailable => ApiError::new(ErrorCode::Unavailable, error.message),
    }
}

impl Backend {
    /// The launch's connection resolver, created on first use.
    fn resolver(&self, binding: &Binding) -> Result<Arc<RunConnectionResolver>, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if let Some(resolver) = slot.resolver.get() {
            return Ok(Arc::clone(resolver));
        }
        let resolver = resolver_for_run(self.0.connection_resolver.get(), Some(&binding.tenant_id))
            .map_err(|e| ApiError::new(ErrorCode::Unavailable, e))?;
        Ok(Arc::clone(slot.resolver.get_or_init(|| resolver)))
    }

    /// The wait service and the binding's run as the waiter, while the launch
    /// is served.
    fn wait_service(
        &self,
        binding: &Binding,
    ) -> Result<(Arc<dyn InstanceWaitHost>, InstanceWaitAuthority), ApiError> {
        self.0.slot(binding).ok_or_else(not_serving)?;
        let host = self.0.instance_waits.get().cloned().ok_or_else(|| {
            ApiError::new(
                ErrorCode::Unavailable,
                "no instance wait service is configured",
            )
        })?;
        Ok((
            host,
            InstanceWaitAuthority {
                tenant: binding.tenant_id.clone(),
                caller: binding.instance_id.clone(),
            },
        ))
    }

    /// The state service and the binding's run, while the launch is served.
    fn state_service(
        &self,
        binding: &Binding,
    ) -> Result<(Arc<dyn RunStateHost>, RunStateAuthority), ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        let host = slot
            .run_state_override
            .clone()
            .or_else(|| self.0.run_state.get().cloned())
            .ok_or_else(|| {
                ApiError::new(ErrorCode::Unavailable, "no run state service is configured")
            })?;
        Ok((
            host,
            RunStateAuthority {
                tenant: binding.tenant_id.clone(),
                instance: binding.instance_id.clone(),
            },
        ))
    }

    /// The blob service for a launch slot, preferring a dry-run override over
    /// the host's production `BlobHost`.
    fn blobs_for_slot(
        &self,
        binding: &Binding,
        slot: &LaunchSlot,
    ) -> Result<(Arc<dyn BlobHost>, crate::blob_host::BlobContext), ApiError> {
        let host = slot
            .blob_host_override
            .as_ref()
            .or_else(|| self.0.blobs.get());
        blobs_for_run(
            host,
            Some(&binding.tenant_id),
            Some(binding.instance_id.as_str()),
        )
    }

    /// The body of an outbound request with the blobs it names filled in at
    /// their markers (`docs/ai-documents.md`). Only a request to a connection
    /// carries blobs, each a readable blob of the run's tenant, together at
    /// most [`blob_request_cap`] bytes. A body that does not hold a named
    /// blob's marker is refused.
    async fn fill_blobs(
        &self,
        binding: &Binding,
        slot: &LaunchSlot,
        meta: &OutboundMeta,
        body: Option<Vec<u8>>,
    ) -> Result<Option<Vec<u8>>, (OutboundFailure, Vec<u8>)> {
        use base64::Engine as _;
        if meta.blobs.is_empty() {
            return Ok(body);
        }
        if !matches!(meta.destination, OutboundDestination::Connection(_)) {
            return Err(outbound_refused(
                "HTTP_BLOBS_DENIED",
                "a request carries blobs only to a connection",
                403,
            ));
        }
        let refused = |error: ApiError| {
            let code = match &error.code {
                ErrorCode::Domain { code, .. } => code.clone(),
                other => format!(
                    "BLOB_{}",
                    other.as_str().to_ascii_uppercase().replace('-', "_")
                ),
            };
            outbound_refused(&code, &error.message, error.code.http_status())
        };
        let (host, ctx) = self.blobs_for_slot(binding, slot).map_err(refused)?;
        let mut room = blob_request_cap();
        let mut base64_by_id = std::collections::BTreeMap::new();
        for blob_id in &meta.blobs {
            if base64_by_id.contains_key(blob_id) {
                continue;
            }
            let bytes = host.read(&ctx, blob_id, room).await.map_err(refused)?;
            room -= bytes.len() as u64;
            base64_by_id.insert(
                blob_id.clone(),
                base64::engine::general_purpose::STANDARD.encode(&bytes),
            );
        }
        runtara_dsl::blob_ref::splice_blob_base64(
            body.as_deref().unwrap_or_default(),
            &base64_by_id,
        )
        .map(Some)
        .map_err(|message| outbound_refused("BLOB_NOT_IN_BODY", &message, 422))
    }
}

/// How often a join re-reads a child run that has not ended.
const CHILD_RUN_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// A `/v1/tasks` binding naming a workflow to run as a child run of its own:
/// `workflow:<workflow id>` or `workflow:<workflow id>@<version>`.
struct ChildRunBinding {
    workflow_id: String,
    version: Option<u32>,
}

impl ChildRunBinding {
    fn parse(binding: &str) -> Result<Option<Self>, ApiError> {
        let Some(rest) = binding.strip_prefix("workflow:") else {
            return Ok(None);
        };
        let invalid = || ApiError::new(ErrorCode::Invalid, format!("child binding `{binding}`"));
        let (workflow_id, version) = match rest.split_once('@') {
            Some((id, version)) => (id, Some(version.parse().map_err(|_| invalid())?)),
            None => (rest, None),
        };
        if workflow_id.is_empty() {
            return Err(invalid());
        }
        Ok(Some(Self {
            workflow_id: workflow_id.to_owned(),
            version,
        }))
    }
}

/// The operation a child run is started under: one per call site and
/// attempt, so a replay of the parent reaching the same call finds the child
/// it started before, and a retry (a new attempt) starts a new one.
fn child_operation(context: &runtara_workflow_api::TaskContext) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"task\0");
    digest.update(context.path.as_bytes());
    digest.update(b"\0");
    digest.update(context.attempt.to_be_bytes());
    let digest = digest.finalize();
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("task:{hex}")
}

/// A completed child run's output, as the composed call returned it.
fn child_completed(terminal: control_host::TerminalResult) -> runtara_workflow_api::TaskOutcome {
    match terminal.output {
        Some(output) => runtara_workflow_api::TaskOutcome::Completed(output),
        None if terminal.output_omitted => runtara_workflow_api::TaskOutcome::Failed(child_error(
            "CHILD_OUTPUT_TOO_LARGE",
            "the child run's output is over the cap",
        )),
        None => runtara_workflow_api::TaskOutcome::Completed(b"null".to_vec()),
    }
}

/// A failed child run's error, as its own `error-info` when it posted one.
fn child_failed(
    termination_reason: Option<&str>,
    terminal: control_host::TerminalResult,
) -> runtara_workflow_api::TaskOutcome {
    if termination_reason.is_some_and(|reason| reason.contains("timeout")) {
        return runtara_workflow_api::TaskOutcome::TimedOut;
    }
    let error = terminal.error.as_deref().map(|bytes| {
        serde_json::from_slice::<runtara_workflow_api::ErrorInfo>(bytes)
            .unwrap_or_else(|_| child_error("CHILD_FAILED", &String::from_utf8_lossy(bytes)))
    });
    runtara_workflow_api::TaskOutcome::Failed(
        error.unwrap_or_else(|| child_error("CHILD_FAILED", "the child run failed")),
    )
}

fn child_error(code: &str, message: &str) -> runtara_workflow_api::ErrorInfo {
    runtara_workflow_api::ErrorInfo {
        code: code.to_owned(),
        message: message.to_owned(),
        category: "permanent".into(),
        severity: "error".into(),
        retryable: false,
        retry_after_ms: None,
        attributes: None,
        details: None,
    }
}

/// A child-run call that cannot be served, as the API's error envelope.
fn task_error(code: &'static str, like: ErrorCode) -> ApiError {
    ApiError::domain(code, like, format!("child run: {code}"))
}

fn not_serving() -> ApiError {
    ApiError::new(
        ErrorCode::Fenced,
        "this launch no longer serves the workflow API",
    )
}

#[async_trait]
impl WorkflowApiBackend for Backend {
    async fn launch_state(&self, binding: &Binding) -> Result<LaunchState, ApiError> {
        // A launch that is not registered with exactly this binding (ended,
        // replaced, or another epoch) no longer holds the run.
        let Some(slot) = self.0.slot(binding) else {
            return Ok(LaunchState::Fenced);
        };
        let runtime = slot.runtime.upgrade();
        if slot.had_runtime && runtime.is_none() {
            return Ok(LaunchState::Fenced);
        }
        // Nor does one whose writes the store refused for another owner.
        if runtime.as_ref().is_some_and(|runtime| runtime.superseded()) {
            return Ok(LaunchState::Fenced);
        }
        let posted = slot
            .outcome
            .lock()
            .expect("workflow API outcome poisoned")
            .is_some();
        if posted {
            return Ok(LaunchState::Finished);
        }
        // Nor one whose lease was revoked (recovered elsewhere, stopped)
        // while it made no write the store could refuse: an outbound call,
        // SQL or a child run is fenced too. The lease is read again at most
        // every LEASE_RECHECK.
        if let Some(runtime) = runtime {
            // One that paused the run itself has only its suspension to post.
            if runtime.paused_by_itself().await {
                return Ok(LaunchState::Released);
            }
            let due = {
                let mut checked = slot
                    .lease_checked
                    .lock()
                    .expect("workflow API lease check poisoned");
                let due = checked.is_none_or(|at| at.elapsed() >= LEASE_RECHECK);
                if due {
                    *checked = Some(std::time::Instant::now());
                }
                due
            };
            if due && !runtime.holds_run().await {
                return Ok(LaunchState::Fenced);
            }
        }
        Ok(LaunchState::Active)
    }

    async fn run_info(&self, binding: &Binding) -> Result<RunInfo, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        let mut info = slot.info.clone();
        // Debug mode, whether it is a dry run, and the instance of a run its
        // host did not bind, are the run host's to say, asked when the guest
        // asks.
        if let Some(runtime) = slot.runtime.upgrade() {
            info.debug = runtime.debug_mode_enabled().map_err(host_error)?;
            info.dry_run = runtime.is_dry_run();
            if info.instance_id.is_empty() {
                info.instance_id = runtime.instance_id().map_err(host_error)?;
            }
        }
        Ok(info)
    }

    async fn run_input(&self, binding: &Binding) -> Result<Vec<u8>, ApiError> {
        Ok(self.0.slot(binding).ok_or_else(not_serving)?.input.clone())
    }

    async fn get_artifact(
        &self,
        binding: &Binding,
        sha256: &str,
        offset: u64,
        length: Option<u64>,
    ) -> Result<(Vec<u8>, u64), ApiError> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        // Only a compile's own components, and nothing else on this host.
        let path = slot
            .compile
            .as_ref()
            .and_then(|work| work.components.get(sha256))
            .ok_or_else(|| ApiError::new(ErrorCode::Denied, "not an artifact of this launch"))?;
        let unavailable = |error: std::io::Error| {
            ApiError::new(ErrorCode::Unavailable, format!("artifact: {error}"))
        };
        // Only the slice asked for is read.
        let mut file = tokio::fs::File::open(path).await.map_err(unavailable)?;
        let size = file.metadata().await.map_err(unavailable)?.len();
        let start = offset.min(size);
        let end = length.map_or(size, |length| start.saturating_add(length).min(size));
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(unavailable)?;
        let mut bytes = Vec::with_capacity((end - start) as usize);
        file.take(end - start)
            .read_to_end(&mut bytes)
            .await
            .map_err(unavailable)?;
        Ok((bytes, size))
    }

    async fn put_artifact(
        &self,
        binding: &Binding,
        sha256: &str,
        part: u32,
        parts: u32,
        bytes: Vec<u8>,
    ) -> Result<bool, ApiError> {
        use sha2::Digest;
        /// The most a compile hands back, whatever its parts say.
        const MADE_LIMIT: usize = 64 * 1024 * 1024;
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        let work = slot
            .compile
            .as_ref()
            .ok_or_else(|| ApiError::new(ErrorCode::Denied, "this launch makes no artifact"))?;
        let mut made = work.made.lock().expect("compile output poisoned");
        // One component; its parts again are retries.
        let expected = (sha256.to_owned(), parts);
        if made.expected.get_or_insert_with(|| expected.clone()) != &expected {
            return Err(ApiError::new(
                ErrorCode::ReplayConflict,
                "this launch is handing back another artifact",
            ));
        }
        if made.whole.is_some() {
            return Ok(true);
        }
        if made.parts.values().map(Vec::len).sum::<usize>() + bytes.len() > MADE_LIMIT {
            return Err(ApiError::new(
                ErrorCode::TooLarge,
                "the artifact is over the limit",
            ));
        }
        made.parts.insert(part, bytes);
        if made.parts.len() < parts as usize {
            return Ok(false);
        }
        let whole: Vec<u8> = std::mem::take(&mut made.parts)
            .into_values()
            .flatten()
            .collect();
        let digest: String = sha2::Sha256::digest(&whole)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if digest != sha256 {
            made.expected = None;
            return Err(ApiError::new(
                ErrorCode::Invalid,
                "the parts are not the artifact they name",
            ));
        }
        made.whole = Some(whole);
        Ok(true)
    }

    async fn post_outcome(
        &self,
        binding: &Binding,
        outcome: PostedOutcome,
    ) -> Result<(), ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        // A launch that lost the run must not be told its outcome was taken.
        // One that paused the run itself still posts the suspension the pause
        // asked for, which waits only for resume; nothing else.
        if let Some(runtime) = slot.runtime.upgrade() {
            let holds = if runtime.paused_by_itself().await {
                // Only a suspension that waits for resume alone.
                matches!(
                    &outcome,
                    PostedOutcome::Suspended(suspension)
                        if suspension.wakes.iter().all(|wake| matches!(wake, runtara_workflow_api::Wake::OnResume))
                ) && slot
                    .pending_waits
                    .lock()
                    .expect("pending waits poisoned")
                    .is_empty()
            } else {
                runtime.holds_run().await
            };
            if !holds {
                return Err(ApiError::new(
                    ErrorCode::Fenced,
                    "this launch no longer holds the run's lease",
                ));
            }
        }
        let mut outcome = outcome;
        if let PostedOutcome::Suspended(suspension) = &mut outcome {
            for wait_id in slot
                .pending_waits
                .lock()
                .expect("pending waits poisoned")
                .iter()
            {
                let wake = runtara_workflow_api::Wake::Instances(wait_id.clone());
                if !suspension.wakes.contains(&wake) {
                    suspension.wakes.push(wake);
                }
            }
        }
        let mut posted = slot.outcome.lock().expect("workflow API outcome poisoned");
        if posted.is_some() {
            return Err(ApiError::new(
                ErrorCode::Finished,
                "the run already posted its outcome",
            ));
        }
        *posted = Some(outcome);
        drop(posted);
        slot.posted.notify_waiters();
        Ok(())
    }

    async fn sleep(&self, binding: &Binding, ms: u64) -> Result<(), ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        // A dry run's wait ends at once, on its own clock.
        if slot
            .runtime
            .upgrade()
            .is_some_and(|runtime| runtime.virtual_sleep(ms))
        {
            return Ok(());
        }
        // The run waits in process meanwhile; a standalone launch has none.
        let _waiting = slot
            .runtime
            .upgrade()
            .and_then(|runtime| runtime.in_process_wait());
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        Ok(())
    }

    async fn alarm(&self, binding: &Binding, ms: u64) -> Result<(), ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        let alarm = slot.controls.cleanup_alarm.clone().ok_or_else(|| {
            ApiError::new(
                ErrorCode::Denied,
                "cleanup alarms are not available for this execution",
            )
        })?;
        // The alarm never resolves on its own except by expiring, which
        // latched the abort; dropping this call disarms it.
        let _ = alarm.arm(ms).await;
        if slot.controls.alarm_shortens_deadline {
            (slot.controls.shorten_deadline)(std::time::Duration::ZERO);
        }
        Ok(())
    }

    async fn set_deadline(&self, binding: &Binding, abort_after_ms: u64) -> Result<(), ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        (slot.controls.shorten_deadline)(std::time::Duration::from_millis(abort_after_ms));
        Ok(())
    }

    async fn get_checkpoint(
        &self,
        binding: &Binding,
        id: &str,
    ) -> Result<Option<Vec<u8>>, ApiError> {
        self.runtime(binding)?
            .get_checkpoint(id.to_string())
            .await
            .map_err(host_error)
    }

    async fn put_checkpoint(
        &self,
        binding: &Binding,
        id: &str,
        state: Vec<u8>,
    ) -> Result<CheckpointWrite, ApiError> {
        let result = self
            .runtime(binding)?
            .checkpoint(id.to_string(), state.clone())
            .await
            .map_err(host_error)?;
        Ok(CheckpointWrite {
            stored: !result.found,
            // The host returns the stored state only on a hit.
            state: if result.found { result.state } else { state },
            pending_signal: result.pending_signal.map(lifecycle_signal),
            custom_signal: result.custom_signal.map(|signal| CustomSignalNotice {
                signal_id: signal.signal_id,
                checkpoint_id: signal.checkpoint_id,
            }),
        })
    }

    async fn record_retry_attempt(
        &self,
        binding: &Binding,
        id: &str,
        attempt: u32,
        error: Option<String>,
    ) -> Result<(), ApiError> {
        self.runtime(binding)?
            .record_retry_attempt(id.to_string(), attempt, error)
            .await
            .map_err(host_error)
    }

    async fn has_checkpoints(&self, binding: &Binding) -> Result<Option<bool>, ApiError> {
        self.runtime(binding)?
            .has_checkpoints()
            .await
            .map_err(host_error)
    }

    async fn poll_lifecycle_signal(
        &self,
        binding: &Binding,
    ) -> Result<Option<LifecycleSignal>, ApiError> {
        Ok(self
            .runtime(binding)?
            .poll_signal()
            .await
            .map_err(host_error)?
            .map(lifecycle_signal))
    }

    async fn ack_lifecycle_signal(
        &self,
        binding: &Binding,
        command_id: &str,
        signal_type: &str,
    ) -> Result<bool, ApiError> {
        self.runtime(binding)?
            .handle_checkpoint_signal(signal_type.to_string(), command_id.to_string())
            .await
            .map_err(host_error)
    }

    async fn check_lifecycle_signals(&self, binding: &Binding) -> Result<bool, ApiError> {
        self.runtime(binding)?
            .check_signals()
            .await
            .map_err(host_error)
    }

    async fn lifecycle_cancelled(&self, binding: &Binding) -> Result<bool, ApiError> {
        self.runtime(binding)?
            .is_cancelled()
            .await
            .map_err(host_error)
    }

    async fn now_ms(&self, binding: &Binding) -> Result<u64, ApiError> {
        self.runtime(binding)?.now_ms().map_err(host_error)
    }

    async fn heartbeat(&self, binding: &Binding) -> Result<(), ApiError> {
        self.runtime(binding)?.heartbeat().await.map_err(host_error)
    }

    async fn start_task(
        &self,
        binding: &Binding,
        start: runtara_workflow_api::TaskStart,
        input: Vec<u8>,
    ) -> Result<runtara_workflow_api::TaskStarted, ApiError> {
        if let Some(child) = ChildRunBinding::parse(&start.binding)? {
            return self.start_child_run(binding, child, start, input).await;
        }
        // A task is a `workflow:` child run; nothing else is started here.
        let _ = input;
        Err(task_error("unavailable", ErrorCode::Unavailable))
    }

    async fn task_outcome(
        &self,
        binding: &Binding,
        task_id: &str,
        wait_ms: u64,
    ) -> Result<Option<runtara_workflow_api::TaskOutcome>, ApiError> {
        self.child_run_outcome(binding, task_id, wait_ms).await
    }

    async fn release_task(&self, binding: &Binding, task_id: &str) -> Result<(), ApiError> {
        // A child run that is still going is cancelled; a finished one
        // needs nothing.
        if self.child_run_outcome(binding, task_id, 0).await?.is_none() {
            self.cancel_child_run(binding, task_id).await?;
        }
        Ok(())
    }

    /// The run parks at the breakpoint, so the pause answers at once.
    async fn breakpoint(&self, binding: &Binding, _wait_ms: u64) -> Result<(), ApiError> {
        self.runtime(binding)?
            .breakpoint_pause()
            .await
            .map_err(host_error)
    }

    async fn register_input(
        &self,
        binding: &Binding,
        descriptor: Vec<u8>,
        deadline_ms: Option<u64>,
    ) -> Result<(), ApiError> {
        self.runtime(binding)?
            .register_input(descriptor, deadline_ms)
            .await
            .map_err(input_error)
    }

    async fn poll_input(&self, binding: &Binding, signal_id: &str) -> Result<InputRead, ApiError> {
        self.runtime(binding)?
            .poll_input(signal_id.to_string())
            .await
            .map(input_read)
            .map_err(input_error)
    }

    async fn close_input(&self, binding: &Binding, signal_id: &str) -> Result<InputRead, ApiError> {
        let closed = self
            .runtime(binding)?
            .close_input(signal_id.to_string())
            .await;
        // An abandonment the host cannot confirm ends the run, so guest error
        // handling never continues with an orphaned request (the old ABI's
        // import trapped).
        if closed.is_err()
            && let Some(slot) = self.0.slot(binding)
        {
            *slot.fault.lock().expect("launch fault poisoned") =
                Some("managed input abandonment could not be confirmed".into());
        }
        closed.map(input_read).map_err(input_error)
    }

    async fn register_wait(
        &self,
        binding: &Binding,
        key: &str,
        request: serde_json::Value,
    ) -> Result<serde_json::Value, ApiError> {
        let wait_id = wait_instances_id(key).map_err(|e| ApiError::new(ErrorCode::Invalid, e))?;
        let request: InstanceWaitRequest = serde_json::from_value(request)
            .map_err(|e| ApiError::new(ErrorCode::Invalid, format!("wait request: {e}")))?;
        // No targets settle at once, without a registration.
        if request.instance_ids.is_empty() {
            let poll = InstanceWaitPoll {
                mode: request.mode,
                resolution: Some(InstanceWaitResolution::Empty),
                finished: Vec::new(),
                remaining: Vec::new(),
                deadline_ms: None,
            };
            return wait_read(&wait_id, &poll);
        }
        // A dry run answers from its mocks: no child runs exist.
        if let Some(answer) = self
            .runtime(binding)?
            .dry_run_instance_wait(&wait_id, Some(&request))
        {
            return answer.map_err(wait_error).and_then(|poll| {
                if let Some(slot) = self.0.slot(binding) {
                    slot.track_wait(&wait_id, &poll);
                }
                wait_read(&wait_id, &poll)
            });
        }
        let (host, authority) = self.wait_service(binding)?;
        match host.register(&authority, &wait_id, request).await {
            Ok(poll) => {
                if let Some(slot) = self.0.slot(binding) {
                    slot.track_wait(&wait_id, &poll);
                }
                wait_read(&wait_id, &poll)
            }
            Err(error) => {
                // A failed registration is not kept: a retry registers afresh.
                self.runtime(binding)?
                    .operation_wait_close(wait_id)
                    .await
                    .map_err(host_error)?;
                Err(wait_error(error))
            }
        }
    }

    async fn release_wait(&self, binding: &Binding, key: &str) -> Result<(), ApiError> {
        let wait_id = wait_instances_id(key).map_err(|e| ApiError::new(ErrorCode::Invalid, e))?;
        if let Some(slot) = self.0.slot(binding) {
            slot.pending_waits
                .lock()
                .expect("pending waits poisoned")
                .retain(|id| id != &wait_id);
        }
        self.runtime(binding)?
            .operation_release(wait_id)
            .await
            .map_err(host_error)
    }

    async fn enter_operation(
        &self,
        binding: &Binding,
        checkpoint_key: &str,
        attempt: u32,
        load: bool,
    ) -> Result<(String, Option<Vec<u8>>), ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        let identity = parse_agent_operation_key(checkpoint_key, attempt)
            .map_err(|e| ApiError::new(ErrorCode::Invalid, e))?;
        let operation_id = identity.op_hash.clone();
        let continuation = if load {
            self.runtime(binding)?
                .operation_continuation_load(operation_id.clone(), attempt)
                .await
                .map_err(host_error)?
        } else {
            None
        };
        let mut entered = slot.operations.lock().expect("operations poisoned");
        if entered.contains_key(&operation_id) {
            return Err(ApiError::domain(
                "already-entered",
                ErrorCode::ReplayConflict,
                "this call site's operation is already entered",
            ));
        }
        entered.insert(operation_id.clone(), identity);
        Ok((operation_id, continuation))
    }

    async fn suspend_operation(
        &self,
        binding: &Binding,
        operation_id: &str,
        state: Vec<u8>,
        wakes: Vec<runtara_workflow_api::Wake>,
    ) -> Result<(), ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        let identity = slot
            .operations
            .lock()
            .expect("operations poisoned")
            .get(operation_id)
            .cloned()
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "no such entered operation"))?;
        // An agent may wake only `at`; it registers no instance wait of its own.
        let invalid = |message: String| {
            ApiError::domain(
                "agent-invalid-suspension",
                ErrorCode::Invalid,
                format!(
                    "{}: {message}",
                    runtara_agent_suspension::AGENT_INVALID_SUSPENSION
                ),
            )
        };
        let contract = wakes
            .iter()
            .map(|wake| match wake {
                runtara_workflow_api::Wake::At(at) => Some(runtara_agent_suspension::Wake::At(*at)),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| invalid("an agent may wake only `at`".into()))?;
        runtara_agent_suspension::validate_suspension(&contract, &state).map_err(invalid)?;
        self.runtime(binding)?
            .operation_continuation_store(identity.op_hash, identity.attempt, state)
            .await
            .map_err(host_error)?;
        slot.operations
            .lock()
            .expect("operations poisoned")
            .remove(operation_id);
        Ok(())
    }

    async fn exit_operation(
        &self,
        binding: &Binding,
        operation_id: &str,
        failed: bool,
    ) -> Result<(), ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        let left = slot
            .operations
            .lock()
            .expect("operations poisoned")
            .remove(operation_id);
        // A failure is not checkpointed, so a replay or retry starts the
        // operation afresh: its wait and its continuation go.
        if failed && left.is_some() {
            let runtime = self.runtime(binding)?;
            runtime
                .operation_wait_close(operation_id.to_string())
                .await
                .map_err(host_error)?;
            runtime
                .operation_release(operation_id.to_string())
                .await
                .map_err(host_error)?;
        }
        Ok(())
    }

    async fn release_operation(
        &self,
        binding: &Binding,
        operation_id: &str,
    ) -> Result<(), ApiError> {
        if operation_id.len() != 64 || !operation_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ApiError::new(
                ErrorCode::Invalid,
                "an operation id is a sha256 hex digest",
            ));
        }
        self.runtime(binding)?
            .operation_release(operation_id.to_string())
            .await
            .map_err(host_error)
    }

    async fn describe_connection(
        &self,
        binding: &Binding,
        connection_id: &str,
    ) -> Result<Vec<u8>, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        if let Err(message) = self
            .0
            .check_connection_permission(binding, &slot, "describe_connection", connection_id)
            .await
        {
            return Err(connection_denied_error(message));
        }
        self.resolver(binding)?
            .describe(connection_id.to_string())
            .await
            .map_err(connection_error)
    }

    async fn sql(
        &self,
        binding: &Binding,
        connection_id: &str,
        operation: SqlOperation,
        request: Vec<u8>,
    ) -> Result<Vec<u8>, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        if let Err(message) = self
            .0
            .check_connection_permission(binding, &slot, "sql", connection_id)
            .await
        {
            return Err(database_denied_error(message));
        }
        let database = database_for_run(self.0.database.get(), Some(&binding.tenant_id))
            .map_err(|e| ApiError::new(ErrorCode::Unavailable, e))?;
        let operation = match operation {
            SqlOperation::Query => Operation::Query,
            SqlOperation::Execute => Operation::Execute,
            SqlOperation::Batch => Operation::Batch,
        };
        database
            .call(operation, connection_id.to_string(), request)
            .await
            .map_err(database_error)
    }

    async fn sftp(
        &self,
        binding: &Binding,
        connection_id: &str,
        request: Vec<u8>,
    ) -> Result<Vec<u8>, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        if let Err(message) = self
            .0
            .check_connection_permission(binding, &slot, "sftp", connection_id)
            .await
        {
            return Err(sftp_denied_error(message));
        }
        let decoded: runtara_sftp_contract::SftpRequest = serde_json::from_slice(&request)
            .map_err(|e| {
                let wire = serde_json::to_string(&runtara_sftp_contract::SftpError::invalid(
                    format!("invalid SFTP request: {e}"),
                ))
                .expect("SftpError serializes");
                sftp_error(wire)
            })?;
        // Option B transfers touch a second connection (storage); authorize it
        // against the same RunPermissions before invoking the host backend.
        if let Some(secondary_id) = decoded.secondary_connection_id()
            && let Err(message) = self
                .0
                .check_connection_permission(binding, &slot, "sftp_transfer_storage", secondary_id)
                .await
        {
            return Err(sftp_denied_error(message));
        }
        let sftp = sftp_for_run(self.0.sftp.get(), Some(&binding.tenant_id))
            .map_err(|e| ApiError::new(ErrorCode::Unavailable, e))?;
        sftp.call(connection_id, decoded).await.map_err(sftp_error)
    }

    async fn blob_meta(
        &self,
        binding: &Binding,
        blob_id: &str,
    ) -> Result<runtara_workflow_api::WireBlobRef, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        let (host, ctx) = self.blobs_for_slot(binding, &slot)?;
        host.meta(&ctx, blob_id).await
    }

    async fn blob_from_http(
        &self,
        binding: &Binding,
        request: runtara_workflow_api::BlobFromHttpRequest,
    ) -> Result<runtara_workflow_api::BlobFromHttpResponse, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        match &request.destination {
            OutboundDestination::Connection(target) => {
                if let Err(message) = self
                    .0
                    .check_connection_permission(
                        binding,
                        &slot,
                        "blob_from_http",
                        &target.connection_id,
                    )
                    .await
                {
                    return Err(ApiError::domain(
                        "CONNECTION_DENIED",
                        ErrorCode::Denied,
                        message,
                    ));
                }
            }
            OutboundDestination::Public(url) => {
                if let Err(message) = ApiLaunches::check_public_http_permission(binding, &slot, url)
                {
                    return Err(ApiError::domain(
                        "HTTP_DESTINATION_DENIED",
                        ErrorCode::Denied,
                        message,
                    ));
                }
            }
        }
        let (host, ctx) = self.blobs_for_slot(binding, &slot)?;
        host.from_http(&ctx, request).await
    }

    async fn blob_to_http(
        &self,
        binding: &Binding,
        blob_id: &str,
        request: runtara_workflow_api::BlobToHttpRequest,
    ) -> Result<runtara_workflow_api::BlobToHttpResponse, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        match &request.destination {
            OutboundDestination::Connection(target) => {
                if let Err(message) = self
                    .0
                    .check_connection_permission(
                        binding,
                        &slot,
                        "blob_to_http",
                        &target.connection_id,
                    )
                    .await
                {
                    return Err(ApiError::domain(
                        "CONNECTION_DENIED",
                        ErrorCode::Denied,
                        message,
                    ));
                }
            }
            OutboundDestination::Public(url) => {
                if let Err(message) = ApiLaunches::check_public_http_permission(binding, &slot, url)
                {
                    return Err(ApiError::domain(
                        "HTTP_DESTINATION_DENIED",
                        ErrorCode::Denied,
                        message,
                    ));
                }
            }
        }
        let (host, ctx) = self.blobs_for_slot(binding, &slot)?;
        host.to_http(&ctx, blob_id, request).await
    }

    async fn blob_put(
        &self,
        binding: &Binding,
        content_type: String,
        filename: Option<String>,
        bytes: Bytes,
    ) -> Result<runtara_workflow_api::WireBlobRef, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        let (host, ctx) = self.blobs_for_slot(binding, &slot)?;
        host.put(&ctx, content_type, filename, bytes).await
    }

    async fn blob_from_s3(
        &self,
        binding: &Binding,
        request: runtara_workflow_api::BlobFromS3Request,
    ) -> Result<runtara_workflow_api::WireBlobRef, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        if let Err(message) = self
            .0
            .check_connection_permission(binding, &slot, "blob_from_s3", &request.connection_id)
            .await
        {
            return Err(ApiError::domain(
                "CONNECTION_DENIED",
                ErrorCode::Denied,
                message,
            ));
        }
        let (host, ctx) = self.blobs_for_slot(binding, &slot)?;
        host.from_s3(&ctx, request).await
    }

    async fn blob_to_s3(
        &self,
        binding: &Binding,
        blob_id: &str,
        request: runtara_workflow_api::BlobToS3Request,
    ) -> Result<runtara_workflow_api::BlobToS3Response, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        if let Err(message) = self
            .0
            .check_connection_permission(binding, &slot, "blob_to_s3", &request.connection_id)
            .await
        {
            return Err(ApiError::domain(
                "CONNECTION_DENIED",
                ErrorCode::Denied,
                message,
            ));
        }
        let (host, ctx) = self.blobs_for_slot(binding, &slot)?;
        host.to_s3(&ctx, blob_id, request).await
    }

    async fn http(
        &self,
        binding: &Binding,
        meta: OutboundMeta,
        body: Option<Vec<u8>>,
    ) -> Result<Result<OutboundReply, (OutboundFailure, Vec<u8>)>, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        if let Some(hook) = &slot.hook {
            if !meta.blobs.is_empty() {
                return Ok(Err(outbound_refused(
                    "HTTP_BLOBS_DENIED",
                    "a connection hook's requests carry no blobs",
                    403,
                )));
            }
            {
                let mut remaining = hook.remaining.lock().expect("hook budget poisoned");
                if *remaining == 0 {
                    return Err(ApiError::new(
                        ErrorCode::Denied,
                        "the connection hook made all the requests it may",
                    ));
                }
                *remaining -= 1;
            }
            if !matches!(meta.destination, OutboundDestination::Connection(_)) {
                return Err(ApiError::new(
                    ErrorCode::Denied,
                    "a connection hook sends only its connection's requests",
                ));
            }
            return Ok(hook.http.send(meta, body).await);
        }
        match &meta.destination {
            OutboundDestination::Connection(target) => {
                if let Err(message) = self
                    .0
                    .check_connection_permission(binding, &slot, "http", &target.connection_id)
                    .await
                {
                    return Ok(Err(outbound_permission_denied(
                        "CONNECTION_DENIED",
                        &message,
                        Some(&target.connection_id),
                    )));
                }
            }
            OutboundDestination::Public(url) => {
                if let Err(message) = ApiLaunches::check_public_http_permission(binding, &slot, url)
                {
                    return Ok(Err(outbound_permission_denied(
                        "HTTP_DESTINATION_DENIED",
                        &message,
                        None,
                    )));
                }
            }
        }
        let body = match self.fill_blobs(binding, &slot, &meta, body).await {
            Ok(body) => body,
            Err(refused) => return Ok(Err(refused)),
        };
        // A launch outside any run has no instance.
        let host = crate::outbound_http::for_run(
            self.0.outbound_http.get(),
            Some(&binding.tenant_id),
            Some(binding.instance_id.as_str()).filter(|instance| !instance.is_empty()),
        )
        .map_err(|e| ApiError::new(ErrorCode::Unavailable, e))?;
        let destination = match meta.destination {
            OutboundDestination::Connection(target) => {
                Destination::Connection(ConnectionDestination {
                    connection_id: target.connection_id,
                    url: target.url,
                    endpoint: target.endpoint,
                    ai_provider: target.ai_provider,
                    aws_service: target.aws_service,
                })
            }
            OutboundDestination::Public(url) => Destination::Public(url),
        };
        let request = RequestOptions {
            destination,
            method: meta.method,
            headers: meta.headers,
            body,
            timeout_ms: meta.timeout_ms,
            max_response_bytes: meta.max_response_bytes,
        };
        Ok(match send_bounded(&host, request, None).await {
            Ok(response) => Ok(OutboundReply {
                status: response.status,
                headers: response.headers,
                body: response.body,
            }),
            Err(error) => Err((
                OutboundFailure {
                    code: error.code,
                    message: error.message,
                    status: error.status,
                    retry_after_ms: error.retry_after_ms,
                },
                error.body,
            )),
        })
    }

    async fn http_streamed(
        &self,
        binding: &Binding,
        meta: OutboundMeta,
        body: Option<Vec<u8>>,
    ) -> Result<
        Result<runtara_workflow_api::server::StreamedReply, (OutboundFailure, Vec<u8>)>,
        ApiError,
    > {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        if slot.hook.is_some() {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "a connection hook's requests are answered whole",
            ));
        }
        match &meta.destination {
            OutboundDestination::Connection(target) => {
                if let Err(message) = self
                    .0
                    .check_connection_permission(
                        binding,
                        &slot,
                        "http_streamed",
                        &target.connection_id,
                    )
                    .await
                {
                    return Ok(Err(outbound_permission_denied(
                        "CONNECTION_DENIED",
                        &message,
                        Some(&target.connection_id),
                    )));
                }
            }
            OutboundDestination::Public(url) => {
                if let Err(message) = ApiLaunches::check_public_http_permission(binding, &slot, url)
                {
                    return Ok(Err(outbound_permission_denied(
                        "HTTP_DESTINATION_DENIED",
                        &message,
                        None,
                    )));
                }
            }
        }
        let body = match self.fill_blobs(binding, &slot, &meta, body).await {
            Ok(body) => body,
            Err(refused) => return Ok(Err(refused)),
        };
        // A launch outside any run has no instance.
        let host = crate::outbound_http::for_run(
            self.0.outbound_http.get(),
            Some(&binding.tenant_id),
            Some(binding.instance_id.as_str()).filter(|instance| !instance.is_empty()),
        )
        .map_err(|e| ApiError::new(ErrorCode::Unavailable, e))?;
        let destination = match meta.destination {
            OutboundDestination::Connection(target) => {
                Destination::Connection(ConnectionDestination {
                    connection_id: target.connection_id,
                    url: target.url,
                    endpoint: target.endpoint,
                    ai_provider: target.ai_provider,
                    aws_service: target.aws_service,
                })
            }
            OutboundDestination::Public(url) => Destination::Public(url),
        };
        let request = RequestOptions {
            destination,
            method: meta.method,
            headers: meta.headers,
            body,
            timeout_ms: meta.timeout_ms,
            max_response_bytes: meta.max_response_bytes,
        };
        // Judged by whether bytes keep coming, not by the request's bound
        // on a whole answer.
        let limits = self
            .0
            .stream_limits
            .get()
            .copied()
            .unwrap_or_else(crate::outbound_http::StreamLimits::from_env);
        Ok(
            match crate::outbound_http::send_streamed(&host, request, None, limits).await {
                Ok(response) => Ok(runtara_workflow_api::server::StreamedReply {
                    status: response.status,
                    headers: response.headers,
                    body: response.body,
                }),
                Err(error) => Err((
                    OutboundFailure {
                        code: error.code,
                        message: error.message,
                        status: error.status,
                        retry_after_ms: error.retry_after_ms,
                    },
                    error.body,
                )),
            },
        )
    }

    async fn set_state(
        &self,
        binding: &Binding,
        key: &str,
        patch: serde_json::Map<String, serde_json::Value>,
    ) -> Result<(), ApiError> {
        let operation_id =
            state_operation_id(key).map_err(|e| ApiError::new(ErrorCode::Invalid, e))?;
        let (host, authority) = self.state_service(binding)?;
        host.set(&authority, &operation_id, patch)
            .await
            .map_err(state_error)
    }

    async fn get_state(
        &self,
        binding: &Binding,
        key: &str,
    ) -> Result<serde_json::Map<String, serde_json::Value>, ApiError> {
        check_state_read_key(key).map_err(|e| ApiError::new(ErrorCode::Invalid, e))?;
        let (host, authority) = self.state_service(binding)?;
        host.get(&authority).await.map_err(state_error)
    }

    async fn dry_run_answer(
        &self,
        binding: &Binding,
        request: runtara_workflow_api::dry_run::AnswerRequest,
    ) -> Result<runtara_workflow_api::dry_run::Answer, ApiError> {
        self.runtime(binding)?
            .dry_run_answer(request)
            .await
            .map_err(|error| ApiError::new(ErrorCode::Invalid, error))
    }

    async fn append_events(&self, binding: &Binding, events: Vec<Event>) -> Result<(), ApiError> {
        let runtime = self.runtime(binding)?;
        let mut batch = Vec::with_capacity(events.len());
        for event in events {
            let payload = serde_json::to_vec(&event.payload)
                .map_err(|e| ApiError::new(ErrorCode::Invalid, e.to_string()))?;
            batch.push((event.kind, payload));
        }
        // A launch over its event budget is held until the budget refills,
        // and refused only when that would take too long.
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        let bytes = batch
            .iter()
            .map(|(kind, payload)| kind.len() + payload.len())
            .sum();
        let taken = slot.events.lock().expect("event budget poisoned").take(
            batch.len(),
            bytes,
            tokio::time::Instant::now().into_std(),
        );
        match taken {
            Ok(wait) if !wait.is_zero() => tokio::time::sleep(wait).await,
            Ok(_) => {}
            Err(wait) => {
                return Err(ApiError::new(
                    ErrorCode::Capacity,
                    "this launch is over its event budget",
                )
                .with_retry_after(wait.as_millis() as u64));
            }
        }
        for (kind, payload) in batch {
            runtime
                .custom_event(kind, payload)
                .await
                .map_err(host_error)?;
        }
        Ok(())
    }

    /// The run acts as itself: the binding's tenant and instance, and an
    /// operation only when this launch entered it and has not left it.
    async fn control(
        &self,
        binding: &Binding,
        operation: Option<&str>,
        call: ControlCall,
    ) -> Result<serde_json::Value, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        let operation = match operation {
            Some(id) => Some(
                slot.operations
                    .lock()
                    .expect("operations poisoned")
                    .get(id)
                    .map(|identity| identity.op_hash.clone())
                    .ok_or_else(|| {
                        ApiError::new(ErrorCode::NotFound, "no such entered operation")
                    })?,
            ),
            None => None,
        };
        // Control acts as the binding's run; a standalone launch has none,
        // and only an agent test call acts for its tenant without one.
        let caller = match slot.standalone.as_ref() {
            None => Some(binding.instance_id.clone()),
            Some(StandaloneControl::Tenant) => None,
            Some(StandaloneControl::Denied) => {
                return Err(ApiError::new(
                    ErrorCode::Denied,
                    "control is not available in this context",
                ));
            }
        };
        // A host without control refuses, as its host-linked calls did.
        let host = self.0.control.get().cloned().ok_or_else(|| {
            ApiError::new(
                ErrorCode::Denied,
                "control is not available in this context",
            )
        })?;
        let authority = ControlAuthority {
            tenant: binding.tenant_id.clone(),
            caller,
            operation,
            permissions: (*slot.permissions).clone(),
        };
        control_host::json::dispatch(host.as_ref(), &authority, call)
            .await
            .map_err(|error| control_host::json::api_error(&error))
    }

    async fn presign(
        &self,
        binding: &Binding,
        connection_id: &str,
        request: runtara_workflow_api::PresignRequest,
    ) -> Result<runtara_workflow_api::PresignResponse, ApiError> {
        let slot = self.0.slot(binding).ok_or_else(not_serving)?;
        if slot.shadow {
            return Err(ApiError::new(
                ErrorCode::Denied,
                "an upgrade check is served only the run's own calls",
            ));
        }
        if let Err(message) = self
            .0
            .check_connection_permission(binding, &slot, "presign", connection_id)
            .await
        {
            return Err(presign_error(PresignError::denied(message)));
        }
        let host = self.0.presign.get().cloned().ok_or_else(|| {
            ApiError::new(
                ErrorCode::Unsupported,
                "presigning is not available in this context",
            )
        })?;
        host.presign(&binding.tenant_id, connection_id, request)
            .await
            .map_err(presign_error)
    }
}

/// What a standalone launch may do through `/v1/instances`.
#[derive(Clone, Copy, Debug)]
pub enum StandaloneControl {
    /// Act for the tenant with no calling run (agent test calls, as their
    /// host-linked path did): reads, and mutations the service refuses.
    Tenant,
    /// No control, as for a run that was not granted it.
    Denied,
}

/// The runtime of a standalone launch, which has none: only ever behind a
/// dangling `Weak`, never called.
struct NoRun;

#[async_trait]
impl RuntimeHost for NoRun {
    fn instance_id(&self) -> Result<String, String> {
        unreachable!()
    }
    async fn custom_event(&self, _: String, _: Vec<u8>) -> Result<(), String> {
        unreachable!()
    }
    fn debug_mode_enabled(&self) -> Result<bool, String> {
        unreachable!()
    }
    async fn breakpoint_pause(&self) -> Result<(), String> {
        unreachable!()
    }
    async fn heartbeat(&self) -> Result<(), String> {
        unreachable!()
    }
    async fn poll_signal(&self) -> Result<Option<crate::runtime_host::RuntimeSignalInfo>, String> {
        unreachable!()
    }
    async fn is_cancelled(&self) -> Result<bool, String> {
        unreachable!()
    }
    async fn check_signals(&self) -> Result<bool, String> {
        unreachable!()
    }
    async fn get_checkpoint(&self, _: String) -> Result<Option<Vec<u8>>, String> {
        unreachable!()
    }
    async fn checkpoint(
        &self,
        _: String,
        _: Vec<u8>,
    ) -> Result<crate::runtime_host::RuntimeCheckpointResult, String> {
        unreachable!()
    }
    async fn handle_checkpoint_signal(&self, _: String, _: String) -> Result<bool, String> {
        unreachable!()
    }
    async fn record_retry_attempt(
        &self,
        _: String,
        _: u32,
        _: Option<String>,
    ) -> Result<(), String> {
        unreachable!()
    }
    async fn durable_sleep_checkpoint(&self, _: String, _: Vec<u8>, _: u64) -> Result<(), String> {
        unreachable!()
    }
}

fn presign_error(error: PresignError) -> ApiError {
    let code = match error.kind {
        PresignErrorKind::Invalid => ErrorCode::Invalid,
        PresignErrorKind::Denied => ErrorCode::Denied,
        PresignErrorKind::Unavailable => ErrorCode::Unavailable,
    };
    ApiError::new(code, error.message)
}

fn lifecycle_signal(signal: crate::runtime_host::RuntimeSignalInfo) -> LifecycleSignal {
    LifecycleSignal {
        signal_type: signal.signal_type,
        command_id: signal.command_id,
        payload: signal.payload,
        checkpoint_id: signal.checkpoint_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    fn binding(epoch: u64) -> Binding {
        Binding {
            tenant_id: "tenant-a".into(),
            instance_id: "instance-1".into(),
            launch_id: "launch-1".into(),
            root_lease_epoch: epoch,
        }
    }

    /// A launch whose host is already gone: its run services are fenced.
    fn no_runtime() -> Weak<dyn RuntimeHost> {
        Weak::<NoRun>::new()
    }

    fn controls() -> WorkflowApiControls {
        WorkflowApiControls {
            shorten_deadline: Arc::new(|_| {}),
            cleanup_alarm: None,
            alarm_shortens_deadline: false,
        }
    }

    fn info() -> RunInfo {
        RunInfo {
            instance_id: "instance-1".into(),
            tenant_id: "tenant-a".into(),
            workflow_id: None,
            version: None,
            attempt: None,
            launch_kind: "start".into(),
            debug: false,
            dry_run: false,
            deadline_ms: None,
            api_version: runtara_workflow_api::api_version(),
            capability_id: None,
        }
    }

    /// M7.15: a compile launch reads its request, fetches only the
    /// components it was given, by SHA-256 (whole or in slices), and hands
    /// back one composed component (in parts, checked once whole); another
    /// launch fetches nothing.
    /// SYN-930: a warm compiler takes its tenant's compiles one after
    /// another over `/v1/compiles/*`, is served nothing else, and no other
    /// launch takes them.
    #[tokio::test]
    async fn a_warm_compiler_takes_its_tenants_compiles_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let component = dir.path().join("stdlib.wasm");
        std::fs::write(&component, b"stdlib").unwrap();
        let sha = |bytes: &[u8]| -> String {
            use sha2::Digest;
            sha2::Sha256::digest(bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let launches = Arc::new(ApiLaunches::default());
        let worker = binding(1);
        launches
            .begin_compile_worker(worker.clone(), b"{\"worker\":{}}".to_vec())
            .unwrap();
        let mut other = binding(1);
        other.launch_id = "another".into();
        launches
            .begin_compile(other.clone(), b"{}".to_vec(), Default::default())
            .unwrap();
        let app = launches.router();
        let call = |method: &str, path: String, body: Vec<u8>, binding: Binding| {
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(path.clone())
                .header("idempotency-key", format!("{method}-{path}"))
                .body(Body::from(body))
                .unwrap();
            request.extensions_mut().insert(binding);
            app.clone().oneshot(request)
        };
        let body = |response: axum::response::Response| async move {
            to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap()
                .to_vec()
        };
        let input = call("GET", "/v1/run/input".into(), vec![], worker.clone())
            .await
            .unwrap();
        assert_eq!(body(input).await, b"{\"worker\":{}}");
        // Nothing queued: the ask ends empty.
        let none = call(
            "GET",
            "/v1/compiles/next?wait_ms=10".into(),
            vec![],
            worker.clone(),
        )
        .await
        .unwrap();
        assert_eq!(none.status(), 204);

        let tenant = worker.tenant_id.clone();
        let (id, done) = launches.submit_compile(
            &tenant,
            b"{\"compile\":1}".to_vec(),
            [(sha(b"stdlib"), component)].into_iter().collect(),
        );
        // Only a warm compiler takes compiles.
        let refused = call("GET", "/v1/compiles/next".into(), vec![], other.clone())
            .await
            .unwrap();
        assert_eq!(refused.status(), 403);
        let next = call(
            "GET",
            "/v1/compiles/next?wait_ms=1000".into(),
            vec![],
            worker.clone(),
        )
        .await
        .unwrap();
        assert_eq!(next.status(), 200);
        let next: serde_json::Value = serde_json::from_slice(&body(next).await).unwrap();
        assert_eq!(next["id"], id.as_str());
        assert_eq!(next["request"], serde_json::json!({"compile": 1}));
        let stdlib = format!("/v1/compiles/{id}/artifacts/{}", sha(b"stdlib"));
        let fetched = call(
            "GET",
            format!("{stdlib}?offset=2&length=3"),
            vec![],
            worker.clone(),
        )
        .await
        .unwrap();
        assert_eq!(fetched.headers()["runtara-artifact-size"], "6");
        assert_eq!(body(fetched).await, b"dli");
        let refused = call("GET", stdlib.clone(), vec![], other.clone())
            .await
            .unwrap();
        assert_eq!(refused.status(), 403, "another launch is not served it");
        let made = b"composed";
        let put = call(
            "PUT",
            format!("/v1/compiles/{id}/artifacts/{}?part=0&parts=1", sha(made)),
            made.to_vec(),
            worker.clone(),
        )
        .await
        .unwrap();
        assert_eq!(body(put).await, br#"{"whole":true}"#);
        let posted = call(
            "POST",
            format!("/v1/compiles/{id}/outcome"),
            b"{\"compiled\":true}".to_vec(),
            worker.clone(),
        )
        .await
        .unwrap();
        assert_eq!(posted.status(), 204);
        let result = done.await.unwrap();
        assert_eq!(result.outcome, b"{\"compiled\":true}");
        assert_eq!(result.made.as_deref(), Some(made.as_slice()));

        // What it made, as a splice, with the outcome in one call.
        let (id, done) = launches.submit_compile(
            &tenant,
            b"{\"compile\":2}".to_vec(),
            [(sha(b"stdlib"), dir.path().join("stdlib.wasm"))]
                .into_iter()
                .collect(),
        );
        call(
            "GET",
            "/v1/compiles/next?wait_ms=1000".into(),
            vec![],
            worker.clone(),
        )
        .await
        .unwrap();
        let made = b"own stdlib own".to_vec();
        let splice = runtara_workflow_api::splice::encode(
            &made,
            &[runtara_workflow_api::splice::Placement {
                sha256: sha(b"stdlib"),
                at: 4,
                length: 6,
            }],
        );
        let outcome = b"{\"compiled\":2}".to_vec();
        let framed = |outcome: &[u8], made: &[u8]| {
            let mut framed = (outcome.len() as u32).to_le_bytes().to_vec();
            framed.extend(outcome);
            framed.extend(made);
            framed
        };
        // One that does not rebuild to the component it names ends nothing.
        let wrong = call(
            "POST",
            format!(
                "/v1/compiles/{id}/outcome?artifact={}&encoding=splice",
                sha(b"something else")
            ),
            framed(&outcome, &splice),
            worker.clone(),
        )
        .await
        .unwrap();
        assert_eq!(wrong.status(), 400);
        let posted = call(
            "POST",
            format!(
                "/v1/compiles/{id}/outcome?artifact={}&encoding=splice",
                sha(&made)
            ),
            framed(&outcome, &splice),
            worker.clone(),
        )
        .await
        .unwrap();
        assert_eq!(posted.status(), 204);
        let result = done.await.unwrap();
        assert_eq!(result.outcome, outcome);
        assert_eq!(result.made, Some(made.clone()));

        // The same, deflated.
        let (id, done) = launches.submit_compile(
            &tenant,
            b"{\"compile\":3}".to_vec(),
            [(sha(b"stdlib"), dir.path().join("stdlib.wasm"))]
                .into_iter()
                .collect(),
        );
        call(
            "GET",
            "/v1/compiles/next?wait_ms=1000".into(),
            vec![],
            worker.clone(),
        )
        .await
        .unwrap();
        let deflated = {
            use std::io::Write;
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(&framed(&outcome, &splice)).unwrap();
            encoder.finish().unwrap()
        };
        let garbled = call(
            "POST",
            format!(
                "/v1/compiles/{id}/outcome?artifact={}&encoding=splice&compressed=deflate",
                sha(&made)
            ),
            b"not deflate".to_vec(),
            worker.clone(),
        )
        .await
        .unwrap();
        assert_eq!(garbled.status(), 400);
        let posted = call(
            "POST",
            format!(
                "/v1/compiles/{id}/outcome?artifact={}&encoding=splice&compressed=deflate",
                sha(&made)
            ),
            deflated,
            worker.clone(),
        )
        .await
        .unwrap();
        assert_eq!(posted.status(), 204);
        let result = done.await.unwrap();
        assert_eq!(result.outcome, outcome);
        assert_eq!(result.made, Some(made));
        // A warm compiler reaches nothing but its compiles.
        let denied = call("GET", "/v1/connections".into(), vec![], worker.clone())
            .await
            .unwrap();
        assert_eq!(denied.status(), 403);
    }

    struct EchoHook(Mutex<Vec<String>>);

    #[async_trait]
    impl ConnectionHookHttp for EchoHook {
        async fn send(
            &self,
            meta: OutboundMeta,
            _body: Option<Vec<u8>>,
        ) -> Result<OutboundReply, (OutboundFailure, Vec<u8>)> {
            let OutboundDestination::Connection(target) = meta.destination else {
                unreachable!("refused before it is sent")
            };
            self.0.lock().unwrap().push(target.url.clone());
            Ok(OutboundReply {
                status: 200,
                headers: Vec::new(),
                body: format!("answered {}", target.url).into_bytes(),
            })
        }
    }

    #[tokio::test]
    async fn a_connection_hook_reaches_its_connection_and_nothing_else() {
        let launches = Arc::new(ApiLaunches::default());
        let sent = Arc::new(EchoHook(Mutex::default()));
        launches
            .begin_connection_hook(binding(1), b"{\"hookApi\":1}".to_vec(), sent.clone(), 2)
            .unwrap();
        let app = launches.router();
        let call = |method: &str, path: &str, key: &str, outbound: Option<serde_json::Value>| {
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("idempotency-key", key);
            if let Some(meta) = outbound {
                request = request.header("runtara-outbound", meta.to_string());
            }
            let mut request = request.body(Body::empty()).unwrap();
            request.extensions_mut().insert(binding(1));
            app.clone().oneshot(request)
        };
        let to_connection = |url: &str| {
            serde_json::json!({
                "method": "GET",
                "destination": {"connection": {"connectionId": "conn-1", "url": url}},
            })
        };
        let input = call("GET", "/v1/run/input", "i", None).await.unwrap();
        assert_eq!(
            to_bytes(input.into_body(), 1 << 20).await.unwrap().as_ref(),
            b"{\"hookApi\":1}"
        );
        let answered = call(
            "POST",
            "/v1/http",
            "h1",
            Some(to_connection("/connections")),
        )
        .await
        .unwrap();
        assert_eq!(answered.status(), 200);
        // Anything else of the API, and a public URL, are refused.
        for path in [
            "/v1/connections/conn-1",
            "/v1/sql",
            "/v1/events",
            "/v1/presign",
        ] {
            let refused = call("POST", path, path, None).await.unwrap();
            assert_eq!(refused.status(), 403, "{path}");
        }
        let public = call(
            "POST",
            "/v1/http",
            "h2",
            Some(serde_json::json!({"method": "GET", "destination": {"public": "https://example.com"}})),
        )
        .await
        .unwrap();
        assert_eq!(public.status(), 403);
        // Its budget was two requests; the public one counted.
        let over = call("POST", "/v1/http", "h3", Some(to_connection("/again")))
            .await
            .unwrap();
        assert_eq!(over.status(), 403);
        assert_eq!(*sent.0.lock().unwrap(), ["/connections"]);
    }

    #[tokio::test]
    async fn a_compile_launch_fetches_its_components_and_hands_back_one() {
        let dir = tempfile::tempdir().unwrap();
        let component = dir.path().join("stdlib.wasm");
        std::fs::write(&component, b"stdlib").unwrap();
        let sha = |bytes: &[u8]| -> String {
            use sha2::Digest;
            sha2::Sha256::digest(bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let launches = Arc::new(ApiLaunches::default());
        launches
            .begin_compile(
                binding(1),
                b"{\"compile\":1}".to_vec(),
                [(sha(b"stdlib"), component)].into_iter().collect(),
            )
            .unwrap();
        let app = launches.router();
        let call = |method: &str, path: String, body: Vec<u8>, binding: Binding| {
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(path.clone())
                .header("idempotency-key", format!("{method}-{path}"))
                .body(Body::from(body))
                .unwrap();
            request.extensions_mut().insert(binding);
            app.clone().oneshot(request)
        };
        let body = |response: axum::response::Response| async move {
            to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap()
                .to_vec()
        };
        let input = call("GET", "/v1/run/input".into(), vec![], binding(1))
            .await
            .unwrap();
        assert_eq!(body(input).await, b"{\"compile\":1}");
        let stdlib = format!("/v1/artifacts/{}", sha(b"stdlib"));
        let fetched = call("GET", stdlib.clone(), vec![], binding(1))
            .await
            .unwrap();
        assert_eq!(fetched.status(), 200);
        assert_eq!(fetched.headers()["runtara-artifact-size"], "6");
        assert_eq!(body(fetched).await, b"stdlib");
        // A slice of it, as a host that bounds responses needs.
        let slice = call(
            "GET",
            format!("{stdlib}?offset=2&length=3"),
            vec![],
            binding(1),
        )
        .await
        .unwrap();
        assert_eq!(body(slice).await, b"dli");
        // Past its end, nothing, and still its size.
        let past = call("GET", format!("{stdlib}?offset=9"), vec![], binding(1))
            .await
            .unwrap();
        assert_eq!(past.headers()["runtara-artifact-size"], "6");
        assert!(body(past).await.is_empty());
        // A file it was not given, whatever its digest.
        let refused = call(
            "GET",
            format!("/v1/artifacts/{}", sha(b"not a component")),
            vec![],
            binding(1),
        )
        .await
        .unwrap();
        assert!(refused.status().is_client_error(), "{}", refused.status());

        // Handed back in parts, in any order, each part again a retry.
        let composed = format!("/v1/artifacts/{}", sha(b"composed"));
        let put = |part: u32, bytes: &[u8]| {
            call(
                "PUT",
                format!("{composed}?part={part}&parts=2"),
                bytes.to_vec(),
                binding(1),
            )
        };
        let whole = |response: axum::response::Response| async move {
            assert_eq!(response.status(), 200);
            let answer: serde_json::Value = serde_json::from_slice(&body(response).await).unwrap();
            answer["whole"].as_bool().unwrap()
        };
        assert!(!whole(put(1, b"posed").await.unwrap()).await);
        assert!(!whole(put(1, b"posed").await.unwrap()).await);
        assert_eq!(launches.made("launch-1"), None, "not whole yet");
        assert!(whole(put(0, b"com").await.unwrap()).await);
        assert_eq!(launches.made("launch-1").as_deref(), Some(&b"composed"[..]));

        // Nothing else: not its tenant's connections, databases or runs.
        for (method, path) in [
            ("POST", "/v1/connections/c1/request"),
            ("POST", "/v1/tasks"),
            ("GET", "/v1/time"),
        ] {
            let refused = call(method, path.into(), b"{}".to_vec(), binding(1))
                .await
                .unwrap();
            assert_eq!(refused.status(), 403, "{method} {path}");
        }

        // A launch that is not a compile neither fetches nor hands back.
        let mut run = binding(1);
        run.launch_id = "launch-2".into();
        launches
            .begin_standalone(run.clone(), StandaloneControl::Denied)
            .unwrap();
        let fetched = call("GET", stdlib, vec![], run.clone()).await.unwrap();
        assert!(fetched.status().is_client_error(), "{}", fetched.status());
        let made = call(
            "PUT",
            format!("/v1/artifacts/{}?part=0&parts=1", sha(b"x")),
            b"x".to_vec(),
            run,
        )
        .await
        .unwrap();
        assert!(made.status().is_client_error(), "{}", made.status());
    }

    #[tokio::test]
    async fn a_remote_launch_is_served_through_the_public_router() {
        let launches = Arc::new(ApiLaunches::default());
        let shortened = Arc::new(Mutex::new(None));
        let deadline = {
            let shortened = Arc::clone(&shortened);
            WorkflowApiControls::remote(Arc::new(move |after| {
                *shortened.lock().unwrap() = Some(after);
            }))
        };
        launches
            .begin(
                binding(1),
                info(),
                b"{\"data\":1}".to_vec(),
                no_runtime(),
                deadline,
            )
            .unwrap();
        let app = launches.router();
        let call = |method: &str, path: &str, body: &'static [u8]| {
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("idempotency-key", format!("{method}-{path}"))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap();
            request.extensions_mut().insert(binding(1));
            app.clone().oneshot(request)
        };
        let input = call("GET", "/v1/run/input", b"").await.unwrap();
        assert_eq!(input.status(), 200);
        assert_eq!(
            to_bytes(input.into_body(), 1 << 20).await.unwrap(),
            &b"{\"data\":1}"[..]
        );
        let deadline = call("PUT", "/v1/run/deadline", b"{\"abortAfterMs\":250}")
            .await
            .unwrap();
        assert!(deadline.status().is_success(), "{}", deadline.status());
        assert_eq!(
            *shortened.lock().unwrap(),
            Some(std::time::Duration::from_millis(250))
        );
        // No in-process child runs: a remote launch's task calls are refused.
        let task = call("POST", "/v1/tasks", b"{}").await.unwrap();
        assert!(task.status().is_client_error(), "{}", task.status());
        assert_eq!(launches.finish("launch-1"), None);
    }

    #[tokio::test]
    async fn a_remote_run_ends_as_a_local_one_would() {
        use crate::{InvokeExit, RemoteGuestExit, remote_invoke_result};
        let launches = Arc::new(ApiLaunches::default());
        let backend = Backend(launches.clone());
        let begin = |n: u64| {
            let mut binding = binding(1);
            binding.launch_id = format!("launch-{n}");
            launches
                .begin(
                    binding.clone(),
                    info(),
                    Vec::new(),
                    no_runtime(),
                    controls(),
                )
                .unwrap();
            binding
        };
        let ended = |n: u64, how: RemoteGuestExit| {
            remote_invoke_result(
                &launches,
                &format!("launch-{n}"),
                how,
                std::time::Duration::ZERO,
            )
            .exit
        };
        let completed = begin(1);
        backend
            .post_outcome(&completed, PostedOutcome::Completed(b"out".to_vec()))
            .await
            .unwrap();
        assert!(
            matches!(ended(1, RemoteGuestExit::Returned), InvokeExit::Completed(out) if out == b"out")
        );
        // A return without an outcome, a trap and a timeout end as locally.
        begin(2);
        assert!(matches!(
            ended(2, RemoteGuestExit::Returned),
            InvokeExit::Trapped { .. }
        ));
        let trapped = begin(3);
        backend
            .post_outcome(&trapped, PostedOutcome::Completed(Vec::new()))
            .await
            .unwrap();
        assert!(matches!(
            ended(3, RemoteGuestExit::Trapped("vm lost".into())),
            InvokeExit::Trapped { reason } if reason == "vm lost"
        ));
        begin(4);
        assert!(matches!(
            ended(4, RemoteGuestExit::Timeout),
            InvokeExit::Timeout
        ));
        // A non-zero exit: what was posted decides; with nothing, the code
        // names the trap.
        let failed = begin(5);
        backend
            .post_outcome(&failed, PostedOutcome::Completed(b"done".to_vec()))
            .await
            .unwrap();
        assert!(launches.posted("launch-5"));
        assert!(
            matches!(ended(5, RemoteGuestExit::ExitedWith(1)), InvokeExit::Completed(out) if out == b"done")
        );
        assert!(!launches.posted("launch-5"), "finished");
        begin(6);
        assert!(!launches.posted("launch-6"));
        assert!(matches!(
            ended(6, RemoteGuestExit::ExitedWith(1)),
            InvokeExit::Trapped { reason } if reason.contains("exited with code 1")
        ));
        // Each one stopped being served.
        assert_eq!(
            backend.launch_state(&completed).await.unwrap(),
            LaunchState::Fenced
        );
    }

    /// The run channel: a runner elsewhere reads its input and, when its
    /// guest died without an outcome, posts the failed one, with only the
    /// launch's credential; the credential ends with the launch.
    #[tokio::test]
    async fn a_run_channel_credential_serves_its_launch_and_a_host_side_failed_outcome() {
        use tower::ServiceExt;
        let launches = Arc::new(ApiLaunches::default());
        launches
            .begin(binding(1), info(), b"in".to_vec(), no_runtime(), controls())
            .unwrap();
        let credential = launches.mint_credential("launch-1").unwrap();
        assert!(launches.mint_credential("launch-2").is_err());
        assert!(launches.open_start("launch-1"));
        let app = launches.credentialed_router();
        let call = |request: axum::http::request::Builder, body: &'static str| {
            let app = app.clone();
            let credential = credential.clone();
            async move {
                app.oneshot(
                    request
                        .header("authorization", format!("Bearer {credential}"))
                        .body(axum::body::Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap()
            }
        };
        let input = call(axum::http::Request::get("/v1/run/input"), "").await;
        assert_eq!(input.status(), axum::http::StatusCode::OK);
        assert_eq!(
            axum::body::to_bytes(input.into_body(), 64).await.unwrap(),
            &b"in"[..]
        );
        let failed = call(
            axum::http::Request::post("/v1/run/outcome")
                .header("runtara-outcome", "failed")
                .header("idempotency-key", "fenders-shim-outcome-launch-1-1")
                .header("content-type", "application/json"),
            r#"{"code":"GUEST_KILLED","message":"the VMM was killed by signal 9","category":"permanent","severity":"error","retryable":false,"attributes":{"source":"fenders-shim","signal":9}}"#,
        )
        .await;
        let status = failed.status();
        let detail = axum::body::to_bytes(failed.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            status,
            axum::http::StatusCode::NO_CONTENT,
            "{}",
            String::from_utf8_lossy(&detail)
        );
        assert!(launches.posted("launch-1"));
        assert!(launches.first_used("launch-1").is_some());
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            launches.outcome_posted("launch-1"),
        )
        .await
        .expect("the posted outcome wakes its runner");
        match launches.finish("launch-1") {
            Some(PostedOutcome::Failed(error)) => assert_eq!(error.code, "GUEST_KILLED"),
            other => panic!("unexpected outcome {other:?}"),
        }
        let after = call(axum::http::Request::get("/v1/run/input"), "").await;
        assert_eq!(after.status(), axum::http::StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_launch_serves_until_it_finishes() {
        let launches = Arc::new(ApiLaunches::default());
        let backend = Backend(launches.clone());
        launches
            .begin(binding(1), info(), b"in".to_vec(), no_runtime(), controls())
            .unwrap();
        assert!(
            launches
                .begin(binding(1), info(), Vec::new(), no_runtime(), controls())
                .is_err()
        );

        assert_eq!(
            backend.launch_state(&binding(1)).await.unwrap(),
            LaunchState::Active
        );
        assert_eq!(backend.run_input(&binding(1)).await.unwrap(), b"in");
        // Another epoch of the same launch id is not this launch.
        assert_eq!(
            backend.launch_state(&binding(2)).await.unwrap(),
            LaunchState::Fenced
        );

        backend
            .post_outcome(&binding(1), PostedOutcome::Completed(b"out".to_vec()))
            .await
            .unwrap();
        assert_eq!(
            backend.launch_state(&binding(1)).await.unwrap(),
            LaunchState::Finished
        );
        assert!(
            backend
                .post_outcome(&binding(1), PostedOutcome::Completed(Vec::new()))
                .await
                .is_err()
        );

        assert_eq!(
            launches.finish("launch-1"),
            Some(PostedOutcome::Completed(b"out".to_vec()))
        );
        assert_eq!(
            backend.launch_state(&binding(1)).await.unwrap(),
            LaunchState::Fenced
        );
        assert_eq!(launches.finish("launch-1"), None);
    }

    /// A runtime whose run's lease is held or lost (as recovery leaves one),
    /// counting how often it is read and the events appended.
    struct Lease {
        holds: std::sync::atomic::AtomicBool,
        paused: std::sync::atomic::AtomicBool,
        reads: std::sync::atomic::AtomicUsize,
        events: std::sync::atomic::AtomicUsize,
    }

    impl Lease {
        fn new(holds: bool) -> Self {
            Self {
                holds: holds.into(),
                paused: false.into(),
                reads: 0.into(),
                events: 0.into(),
            }
        }
    }

    #[async_trait]
    impl RuntimeHost for Lease {
        async fn holds_run(&self) -> bool {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.holds.load(std::sync::atomic::Ordering::SeqCst)
        }
        async fn paused_by_itself(&self) -> bool {
            self.paused.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn instance_id(&self) -> Result<String, String> {
            unreachable!()
        }
        async fn custom_event(&self, _: String, _: Vec<u8>) -> Result<(), String> {
            self.events
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        fn debug_mode_enabled(&self) -> Result<bool, String> {
            unreachable!()
        }
        async fn breakpoint_pause(&self) -> Result<(), String> {
            unreachable!()
        }
        async fn heartbeat(&self) -> Result<(), String> {
            unreachable!()
        }
        async fn poll_signal(
            &self,
        ) -> Result<Option<crate::runtime_host::RuntimeSignalInfo>, String> {
            unreachable!()
        }
        async fn is_cancelled(&self) -> Result<bool, String> {
            unreachable!()
        }
        async fn check_signals(&self) -> Result<bool, String> {
            unreachable!()
        }
        async fn get_checkpoint(&self, _: String) -> Result<Option<Vec<u8>>, String> {
            unreachable!()
        }
        async fn checkpoint(
            &self,
            _: String,
            _: Vec<u8>,
        ) -> Result<crate::runtime_host::RuntimeCheckpointResult, String> {
            unreachable!()
        }
        async fn handle_checkpoint_signal(&self, _: String, _: String) -> Result<bool, String> {
            unreachable!()
        }
        async fn record_retry_attempt(
            &self,
            _: String,
            _: u32,
            _: Option<String>,
        ) -> Result<(), String> {
            unreachable!()
        }
        async fn durable_sleep_checkpoint(
            &self,
            _: String,
            _: Vec<u8>,
            _: u64,
        ) -> Result<(), String> {
            unreachable!()
        }
    }

    /// A launch past its event budget is held while the budget refills, and
    /// refused once it would wait too long; what it was refused is not
    /// appended.
    #[tokio::test(start_paused = true)]
    async fn a_launch_flooding_events_is_held_then_refused() {
        let launches = Arc::new(ApiLaunches::default());
        let backend = Backend(launches.clone());
        let lease = Arc::new(Lease::new(true));
        let runtime: Arc<dyn RuntimeHost> = lease.clone();
        launches
            .begin(
                binding(1),
                info(),
                Vec::new(),
                Arc::downgrade(&runtime),
                controls(),
            )
            .unwrap();
        let batch = |n: usize| {
            (0..n)
                .map(|_| Event {
                    kind: "flood".into(),
                    payload: serde_json::json!({}),
                })
                .collect::<Vec<_>>()
        };
        let appended = || lease.events.load(std::sync::atomic::Ordering::SeqCst);
        let start = tokio::time::Instant::now();
        // The burst passes at once.
        for _ in 0..10 {
            backend
                .append_events(&binding(1), batch(1000))
                .await
                .unwrap();
        }
        assert_eq!(appended(), 10_000);
        assert!(start.elapsed() < std::time::Duration::from_millis(1));
        // The next batch waits its second.
        backend
            .append_events(&binding(1), batch(1000))
            .await
            .unwrap();
        assert_eq!(appended(), 11_000);
        assert!(start.elapsed() >= std::time::Duration::from_secs(1));
        // One that would wait over the hold is refused, and not appended.
        let error = backend
            .append_events(&binding(1), batch(11_000))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Capacity, "{error:?}");
        assert!(error.retry_after_ms.is_some_and(|ms| ms > 10_000));
        assert_eq!(appended(), 11_000);
        assert_eq!(launches.finish("launch-1"), None);
    }

    /// A launch that lost its run is told its outcome was fenced, and the
    /// outcome is not taken for the run.
    #[tokio::test]
    async fn an_outcome_from_a_launch_that_lost_its_run_is_fenced() {
        let launches = Arc::new(ApiLaunches::default());
        let backend = Backend(launches.clone());
        let runtime: Arc<dyn RuntimeHost> = Arc::new(Lease::new(false));
        launches
            .begin(
                binding(1),
                info(),
                Vec::new(),
                Arc::downgrade(&runtime),
                controls(),
            )
            .unwrap();
        let error = backend
            .post_outcome(&binding(1), PostedOutcome::Completed(b"out".to_vec()))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Fenced, "{error:?}");
        assert_eq!(launches.finish("launch-1"), None);
    }

    /// A launch that paused its run itself released the run's lease with the
    /// pause. It still posts the suspension the pause asked for, waiting only
    /// for resume, and nothing else: any other call or outcome is fenced.
    #[tokio::test]
    async fn a_launch_that_paused_its_run_posts_only_its_suspension() {
        use runtara_workflow_api::{Suspension, Wake};
        let launches = Arc::new(ApiLaunches::default());
        let backend = Backend(launches.clone());
        let lease = Arc::new(Lease::new(false));
        lease
            .paused
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let runtime: Arc<dyn RuntimeHost> = lease.clone();
        launches
            .begin(
                binding(1),
                info(),
                Vec::new(),
                Arc::downgrade(&runtime),
                controls(),
            )
            .unwrap();
        assert_eq!(
            backend.launch_state(&binding(1)).await.unwrap(),
            LaunchState::Released
        );
        for refused in [
            PostedOutcome::Completed(b"out".to_vec()),
            PostedOutcome::Suspended(Suspension {
                wakes: vec![Wake::OnResume, Wake::At(1)],
            }),
        ] {
            let error = backend
                .post_outcome(&binding(1), refused)
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::Fenced, "{error:?}");
        }
        let suspension = PostedOutcome::Suspended(Suspension {
            wakes: vec![Wake::OnResume],
        });
        backend
            .post_outcome(&binding(1), suspension.clone())
            .await
            .unwrap();
        assert_eq!(launches.finish("launch-1"), Some(suspension));
    }

    /// A launch whose lease was revoked is fenced on its next call, whatever
    /// the call: it need not have made a write the store refused. The lease
    /// is read at most once a second.
    #[tokio::test]
    async fn a_launch_is_fenced_once_its_lease_is_revoked() {
        let launches = Arc::new(ApiLaunches::default());
        let backend = Backend(launches.clone());
        let lease = Arc::new(Lease::new(true));
        let runtime: Arc<dyn RuntimeHost> = lease.clone();
        launches
            .begin(
                binding(1),
                info(),
                Vec::new(),
                Arc::downgrade(&runtime),
                controls(),
            )
            .unwrap();
        for _ in 0..5 {
            assert_eq!(
                backend.launch_state(&binding(1)).await.unwrap(),
                LaunchState::Active
            );
        }
        assert_eq!(lease.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        lease
            .holds
            .store(false, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(LEASE_RECHECK).await;
        assert_eq!(
            backend.launch_state(&binding(1)).await.unwrap(),
            LaunchState::Fenced
        );
    }

    /// The cleanup alarm is held by its call: dropping the call before it
    /// expires disarms it, and letting it run latches the run's abort, after
    /// which the launch serves nothing.
    #[tokio::test]
    async fn a_dropped_alarm_call_disarms_and_an_expired_one_aborts() {
        let launches = Arc::new(ApiLaunches::default());
        let backend = Backend(launches.clone());
        let alarm = crate::cleanup_alarm::CleanupAlarmState::default();
        let mut armed = controls();
        armed.cleanup_alarm = Some(alarm.clone());
        launches
            .begin(binding(1), info(), Vec::new(), no_runtime(), armed)
            .unwrap();

        let dropped = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            backend.alarm(&binding(1), 200),
        )
        .await;
        assert!(dropped.is_err(), "the alarm call is held until it expires");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!alarm.expired(), "dropping the call disarmed the alarm");

        // A sleep is held for its duration.
        let started = std::time::Instant::now();
        backend.sleep(&binding(1), 30).await.unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(30));

        backend.alarm(&binding(1), 20).await.unwrap();
        assert!(alarm.expired(), "an alarm left armed aborts the run");
        assert!(matches!(
            backend.launch_state(&binding(1)).await.unwrap(),
            LaunchState::Fenced
        ));
        assert!(backend.run_info(&binding(1)).await.is_err());
        assert!(backend.heartbeat(&binding(1)).await.is_err());
    }

    /// A remote launch arms its cleanup alarm too (a deadline scope's hard
    /// stop). Expired, it ends the run through `shorten_deadline`, which the
    /// runner acts on, and the run ends as cleanup-aborted.
    #[tokio::test]
    async fn a_remote_launchs_expired_alarm_ends_the_run() {
        let launches = Arc::new(ApiLaunches::default());
        let backend = Backend(launches.clone());
        let shortened = Arc::new(Mutex::new(None));
        let controls = {
            let shortened = Arc::clone(&shortened);
            WorkflowApiControls::remote(Arc::new(move |after| {
                *shortened.lock().unwrap() = Some(after);
            }))
        };
        launches
            .begin(binding(1), info(), Vec::new(), no_runtime(), controls)
            .unwrap();
        let dropped = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            backend.alarm(&binding(1), 200),
        )
        .await;
        assert!(dropped.is_err(), "armed: held until it expires");
        assert_eq!(
            *shortened.lock().unwrap(),
            None,
            "a disarmed alarm ends nothing"
        );
        assert!(!launches.cleanup_aborted("launch-1"));

        backend.alarm(&binding(1), 20).await.unwrap();
        assert_eq!(
            *shortened.lock().unwrap(),
            Some(std::time::Duration::ZERO),
            "expired: the runner is told to end the run now"
        );
        let result = crate::invoke::remote_invoke_result(
            &launches,
            "launch-1",
            crate::invoke::RemoteGuestExit::Timeout,
            std::time::Duration::from_millis(30),
        );
        assert!(
            matches!(result.exit, crate::InvokeExit::CleanupAborted),
            "{:?}",
            result.exit
        );
    }

    /// Outside a run there is no alarm to arm.
    #[tokio::test]
    async fn a_standalone_launch_cannot_arm_an_alarm() {
        let launches = Arc::new(ApiLaunches::default());
        let backend = Backend(launches.clone());
        let binding = binding(0);
        launches
            .begin_standalone(binding.clone(), StandaloneControl::Denied)
            .unwrap();
        let error = backend.alarm(&binding, 10).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Denied);
    }

    /// A child's parent, status, termination reason and result.
    type ChildRun = (
        String,
        control_host::InstanceStatus,
        Option<String>,
        control_host::TerminalResult,
    );

    /// A control host whose children live in memory, started once per
    /// operation the way the server's durable admission does.
    #[derive(Default)]
    struct Children {
        by_operation: Mutex<HashMap<String, String>>,
        runs: Mutex<HashMap<String, ChildRun>>,
        starts: Mutex<Vec<(ControlAuthority, control_host::StartRequest)>>,
        cancels: Mutex<Vec<String>>,
    }

    impl Children {
        fn end(
            &self,
            id: &str,
            status: control_host::InstanceStatus,
            reason: Option<&str>,
            output: Option<&[u8]>,
            error: Option<&[u8]>,
        ) {
            let mut runs = self.runs.lock().unwrap();
            let run = runs.get_mut(id).unwrap();
            run.1 = status;
            run.2 = reason.map(str::to_owned);
            run.3.output = output.map(<[u8]>::to_vec);
            run.3.error = error.map(<[u8]>::to_vec);
        }
    }

    #[async_trait::async_trait]
    impl ControlHost for Children {
        async fn start(
            &self,
            authority: &ControlAuthority,
            request: control_host::StartRequest,
        ) -> Result<control_host::StartResult, control_host::ControlError> {
            self.starts
                .lock()
                .unwrap()
                .push((authority.clone(), request.clone()));
            let operation = authority.operation.clone().unwrap();
            let mut by_operation = self.by_operation.lock().unwrap();
            let replayed = by_operation.contains_key(&operation);
            let next = by_operation.len() + 1;
            let id = by_operation
                .entry(operation)
                .or_insert_with(|| format!("child-{next}"))
                .clone();
            self.runs
                .lock()
                .unwrap()
                .entry(id.clone())
                .or_insert_with(|| {
                    (
                        authority.caller.clone().unwrap(),
                        control_host::InstanceStatus::Running,
                        None,
                        control_host::TerminalResult {
                            output: None,
                            output_bytes: None,
                            output_omitted: false,
                            error: None,
                            error_omitted: false,
                        },
                    )
                });
            Ok(control_host::StartResult {
                instance_id: id,
                workflow_id: request.workflow_id,
                version: request.version.unwrap_or(1),
                run_label: None,
                replayed,
            })
        }

        async fn get(
            &self,
            _: &ControlAuthority,
            instance_id: String,
        ) -> Result<control_host::InstanceDetail, control_host::ControlError> {
            let runs = self.runs.lock().unwrap();
            let (parent, status, reason, terminal) = runs.get(&instance_id).cloned().unwrap();
            Ok(control_host::InstanceDetail {
                instance: control_host::InstanceSummary {
                    instance_id,
                    workflow_id: "wf-child".into(),
                    version: Some(3),
                    run_label: None,
                    parent_instance_id: Some(parent),
                    status,
                    suspension_reason: None,
                    termination_reason: reason,
                    created_at_ms: 0,
                    started_at_ms: None,
                    finished_at_ms: None,
                },
                terminal,
            })
        }

        async fn cancel(
            &self,
            _: &ControlAuthority,
            request: control_host::CancelRequest,
        ) -> Result<control_host::CommandResult, control_host::ControlError> {
            self.cancels
                .lock()
                .unwrap()
                .push(request.instance_id.clone());
            Ok(control_host::CommandResult {
                instance_id: request.instance_id,
                outcome: control_host::CommandOutcome::Requested,
                replayed: false,
            })
        }
    }

    #[tokio::test]
    async fn a_workflow_child_is_a_run_of_its_own_found_again_on_replay() {
        use control_host::InstanceStatus;
        use runtara_workflow_api::{TaskContext, TaskEntry, TaskOutcome, TaskStart};
        let launches = Arc::new(ApiLaunches::default());
        let children = Arc::new(Children::default());
        launches.set_control_host(children.clone()).unwrap();
        let backend = Backend(launches.clone());
        launches
            .begin(binding(1), info(), Vec::new(), no_runtime(), controls())
            .unwrap();
        let start = |path: &str, attempt: u64| TaskStart {
            binding: "workflow:wf-child@3".into(),
            entry: TaskEntry::Workflow,
            context: TaskContext {
                path: path.into(),
                attempt,
            },
        };

        let first = backend
            .start_task(&binding(1), start("step-a", 1), br#"{"x":1}"#.to_vec())
            .await
            .unwrap();
        assert_eq!(first.instance_id.as_deref(), Some(first.task_id.as_str()));
        {
            let starts = children.starts.lock().unwrap();
            let (authority, request) = &starts[0];
            assert_eq!(authority.caller.as_deref(), Some("instance-1"));
            assert_eq!(request.workflow_id, "wf-child");
            assert_eq!(request.version, Some(3));
            assert_eq!(
                request.parent_close_policy,
                control_host::ParentClosePolicy::Cancel
            );
            let envelope: serde_json::Value = serde_json::from_slice(&request.input).unwrap();
            assert_eq!(
                envelope,
                serde_json::json!({"data": {"x": 1}, "variables": {}})
            );
        }
        // A replay of the parent reaching the same call finds the same child;
        // another call site or a retry starts a new one.
        let again = backend
            .start_task(&binding(1), start("step-a", 1), br#"{"x":1}"#.to_vec())
            .await
            .unwrap();
        assert_eq!(again.task_id, first.task_id);
        let sibling = backend
            .start_task(&binding(1), start("step-b", 1), b"{}".to_vec())
            .await
            .unwrap();
        let retry = backend
            .start_task(&binding(1), start("step-a", 2), b"{}".to_vec())
            .await
            .unwrap();
        assert_ne!(sibling.task_id, first.task_id);
        assert_ne!(retry.task_id, first.task_id);

        // A running child has no outcome yet; an ended one answers with its
        // own output, error or end.
        assert_eq!(
            backend
                .task_outcome(&binding(1), &first.task_id, 0)
                .await
                .unwrap(),
            None
        );
        children.end(
            &first.task_id,
            InstanceStatus::Completed,
            Some("completed"),
            Some(br#"{"y":2}"#),
            None,
        );
        assert_eq!(
            backend
                .task_outcome(&binding(1), &first.task_id, 1_000)
                .await
                .unwrap(),
            Some(TaskOutcome::Completed(br#"{"y":2}"#.to_vec()))
        );
        let failure = br#"{"code":"BOOM","message":"no","category":"permanent","severity":"error","retryable":false}"#;
        children.end(
            &sibling.task_id,
            InstanceStatus::Failed,
            Some("application_error"),
            None,
            Some(failure),
        );
        match backend
            .task_outcome(&binding(1), &sibling.task_id, 0)
            .await
            .unwrap()
        {
            Some(TaskOutcome::Failed(error)) => assert_eq!(error.code, "BOOM"),
            other => panic!("{other:?}"),
        }
        children.end(
            &retry.task_id,
            InstanceStatus::Failed,
            Some("execution_timeout"),
            None,
            None,
        );
        assert_eq!(
            backend
                .task_outcome(&binding(1), &retry.task_id, 0)
                .await
                .unwrap(),
            Some(TaskOutcome::TimedOut)
        );

        // Releasing a finished child does nothing; a live one is cancelled.
        backend
            .release_task(&binding(1), &first.task_id)
            .await
            .unwrap();
        assert!(children.cancels.lock().unwrap().is_empty());
        let live = backend
            .start_task(&binding(1), start("step-c", 1), b"{}".to_vec())
            .await
            .unwrap();
        backend
            .release_task(&binding(1), &live.task_id)
            .await
            .unwrap();
        assert_eq!(
            *children.cancels.lock().unwrap(),
            vec![live.task_id.clone()]
        );

        // Another run's child is not this run's task.
        children
            .runs
            .lock()
            .unwrap()
            .get_mut(&live.task_id)
            .unwrap()
            .0 = "instance-2".into();
        let error = backend
            .task_outcome(&binding(1), &live.task_id, 0)
            .await
            .unwrap_err();
        assert_eq!(error.code.as_str(), "invalid-task");

        // A workflow child takes the `workflow` entry.
        let mut wrong = start("step-d", 1);
        wrong.entry = TaskEntry::Capability("run".into());
        let error = backend
            .start_task(&binding(1), wrong, b"{}".to_vec())
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Invalid);
    }

    #[tokio::test]
    async fn shadow_launch_denies_external_paths_and_fails_closed_after_host_drop() {
        use crate::upgrade_check::{ShadowHost, ShadowSetup};
        use tower::ServiceExt as _;

        let launches = Arc::new(ApiLaunches::default());
        let host = Arc::new(ShadowHost::new(ShadowSetup {
            instance_id: "run-shadow".into(),
            clock_ms: 5_000,
            max_reads: 10,
            ..ShadowSetup::default()
        }));
        let runtime: Arc<dyn RuntimeHost> = host.clone();
        let b = Binding {
            tenant_id: "tenant-a".into(),
            instance_id: String::new(),
            launch_id: "check-shadow-1".into(),
            root_lease_epoch: 0,
        };
        launches
            .begin_test(
                b.clone(),
                b"{}".to_vec(),
                StandaloneControl::Denied,
                Arc::downgrade(&runtime),
            )
            .unwrap();
        let router = launches.router();
        let call = |method: &str, uri: &str| {
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            request.extensions_mut().insert(b.clone());
            router.clone().oneshot(request)
        };

        // Allowed path succeeds while host is alive.
        let ok = call("GET", "/v1/time").await.unwrap();
        assert_eq!(ok.status(), axum::http::StatusCode::OK);

        // External paths are denied and recorded as violations.
        for (method, uri) in [
            ("POST", "/v1/http"),
            ("GET", "/v1/connections/c1"),
            ("POST", "/v1/connections/c1/sql/query"),
            ("GET", "/v1/artifacts/abc"),
        ] {
            let denied = call(method, uri).await.unwrap();
            assert_eq!(
                denied.status(),
                axum::http::StatusCode::FORBIDDEN,
                "{method} {uri}"
            );
        }
        assert_eq!(host.report().violations.len(), 4);

        // Dropping the ShadowHost (as on async cancellation) must fail closed
        // even before `launches.finish` runs: middleware denies every path and
        // `launch_state` fences the launch.
        drop(runtime);
        drop(host);
        assert_eq!(
            launches.backend().launch_state(&b).await.unwrap(),
            LaunchState::Fenced
        );
        for (method, uri) in [
            ("POST", "/v1/http"),
            ("GET", "/v1/connections/c1"),
            ("GET", "/v1/time"),
        ] {
            let denied = call(method, uri).await.unwrap();
            assert_eq!(
                denied.status(),
                axum::http::StatusCode::FORBIDDEN,
                "after drop: {method} {uri}"
            );
        }
    }

    #[tokio::test]
    async fn run_permissions_enforce_all_five_connection_endpoints_and_public_http() {
        use runtara_dsl::run_permissions::{
            ConnectionsPermission, PublicHttpPermission, RunPermissions, ScopePart, ScopeRule,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingResolver(AtomicUsize);
        #[async_trait]
        impl ConnectionResolverHost for CountingResolver {
            async fn describe(
                &self,
                _tenant: &str,
                connection_id: String,
            ) -> Result<Vec<u8>, String> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(
                    serde_json::to_vec(&serde_json::json!({"connection_id": connection_id}))
                        .unwrap(),
                )
            }
        }

        struct CountingDb(AtomicUsize);
        #[async_trait]
        impl DatabaseHost for CountingDb {
            async fn query(
                &self,
                _tenant: &str,
                _connection_id: &str,
                _request: runtara_database_contract::QueryRequest,
            ) -> Result<runtara_database_contract::RowSet, runtara_database_contract::DatabaseError>
            {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(runtara_database_contract::RowSet {
                    columns: vec![],
                    rows: vec![],
                })
            }
            async fn execute(
                &self,
                _tenant: &str,
                _connection_id: &str,
                _request: runtara_database_contract::Statement,
            ) -> Result<
                runtara_database_contract::ExecutionResult,
                runtara_database_contract::DatabaseError,
            > {
                unreachable!()
            }
            async fn execute_batch(
                &self,
                _tenant: &str,
                _connection_id: &str,
                _request: runtara_database_contract::BatchRequest,
            ) -> Result<
                runtara_database_contract::BatchResult,
                runtara_database_contract::DatabaseError,
            > {
                unreachable!()
            }
        }

        struct CountingHttp(AtomicUsize);
        #[async_trait]
        impl OutboundHttpHost for CountingHttp {
            async fn request(
                &self,
                _context: &crate::outbound_http::OutboundContext,
                _request: RequestOptions,
            ) -> Result<crate::outbound_http::Response, crate::outbound_http::OutboundError>
            {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(crate::outbound_http::Response {
                    status: 200,
                    headers: vec![],
                    body: b"ok".to_vec(),
                })
            }
        }

        struct CountingPresign(AtomicUsize);
        #[async_trait]
        impl PresignHost for CountingPresign {
            async fn presign(
                &self,
                _tenant_id: &str,
                _connection_id: &str,
                _request: runtara_workflow_api::PresignRequest,
            ) -> Result<runtara_workflow_api::PresignResponse, PresignError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(runtara_workflow_api::PresignResponse {
                    url: "https://storage.example/signed".into(),
                    expires_in_seconds: 60,
                })
            }
        }

        struct CountingScope {
            calls: AtomicUsize,
            allowed_id: String,
        }
        #[async_trait]
        impl ConnectionScopeHost for CountingScope {
            async fn allows_connection(
                &self,
                _tenant: &str,
                connection_id: &str,
                _permissions: &ConnectionsPermission,
            ) -> Result<bool, String> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(connection_id == self.allowed_id)
            }
        }

        let launches = Arc::new(ApiLaunches::default());
        let resolver = Arc::new(CountingResolver(AtomicUsize::new(0)));
        let db = Arc::new(CountingDb(AtomicUsize::new(0)));
        let http = Arc::new(CountingHttp(AtomicUsize::new(0)));
        let presign = Arc::new(CountingPresign(AtomicUsize::new(0)));
        launches.set_connection_resolver(resolver.clone()).unwrap();
        launches.set_database(db.clone()).unwrap();
        launches.set_outbound_http(http.clone()).unwrap();
        launches.set_presign_host(presign.clone()).unwrap();

        let runtime: Arc<dyn RuntimeHost> = Arc::new(
            crate::runtime_host::CallWithNoRun::for_ephemeral(None, StandaloneControl::Denied),
        );
        let b = Binding {
            tenant_id: "tenant-a".into(),
            instance_id: "inst-perm".into(),
            launch_id: "launch-perm-1".into(),
            root_lease_epoch: 1,
        };
        let perms = RunPermissions {
            connections: ConnectionsPermission::only_ids(["conn-ok".into()]),
            public_http: PublicHttpPermission::AllowHosts(vec!["allowed.example.com".into()]),
            ..Default::default()
        };
        launches
            .begin_with_permissions(
                b.clone(),
                RunInfo {
                    instance_id: b.instance_id.clone(),
                    tenant_id: b.tenant_id.clone(),
                    workflow_id: None,
                    version: None,
                    attempt: None,
                    launch_kind: "start".into(),
                    debug: false,
                    dry_run: false,
                    deadline_ms: None,
                    api_version: runtara_workflow_api::api_version(),
                    capability_id: None,
                },
                b"{}".to_vec(),
                Arc::downgrade(&runtime),
                WorkflowApiControls::remote(Arc::new(|_| {})),
                Some(perms),
            )
            .unwrap();
        let backend = launches.backend();

        let sql_req = serde_json::to_vec(&runtara_database_contract::QueryRequest {
            sql: "SELECT 1".into(),
            params: vec![],
            result_schema: Default::default(),
        })
        .unwrap();
        let conn_http_meta = |id: &str| OutboundMeta {
            method: "GET".into(),
            destination: OutboundDestination::Connection(runtara_workflow_api::ConnectionTarget {
                connection_id: id.into(),
                url: "/items".into(),
                endpoint: None,
                ai_provider: None,
                aws_service: None,
            }),
            headers: vec![],
            timeout_ms: Some(1_000),
            max_response_bytes: None,
            has_body: false,
            stream: false,
            blobs: Vec::new(),
        };
        let presign_req = runtara_workflow_api::PresignRequest {
            method: "GET".into(),
            path: "/bucket/key".into(),
            expires_in_seconds: 60,
            content_type: None,
        };

        // Disallowed connection is blocked on ALL FIVE endpoints without touching any backend.
        let err = backend
            .describe_connection(&b, "conn-bad")
            .await
            .unwrap_err();
        assert_eq!(err.code.http_status(), 403);
        assert!(err.message.contains("CONNECTION_DENIED"));

        let err = backend
            .sql(&b, "conn-bad", SqlOperation::Query, sql_req.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code.http_status(), 403);
        assert_eq!(
            err.details.as_ref().and_then(|d| d["code"].as_str()),
            Some("CONNECTION_DENIED")
        );

        let (failure, _) = backend
            .http(&b, conn_http_meta("conn-bad"), None)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(failure.code, "CONNECTION_DENIED");
        assert_eq!(failure.status, Some(403));

        let Err((failure, _)) = backend
            .http_streamed(&b, conn_http_meta("conn-bad"), None)
            .await
            .unwrap()
        else {
            panic!("expected CONNECTION_DENIED on http_streamed");
        };
        assert_eq!(failure.code, "CONNECTION_DENIED");

        let err = backend
            .presign(&b, "conn-bad", presign_req.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Denied);

        // Public HTTP blocked for disallowed host and malformed URL.
        for blocked_url in ["https://evil.example.com/exfil", "not a url"] {
            let meta = OutboundMeta {
                method: "POST".into(),
                destination: OutboundDestination::Public(blocked_url.into()),
                headers: vec![],
                timeout_ms: Some(1_000),
                max_response_bytes: None,
                has_body: false,
                stream: false,
                blobs: Vec::new(),
            };
            let (failure, _) = backend
                .http(&b, meta.clone(), None)
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(failure.code, "HTTP_DESTINATION_DENIED", "{blocked_url}");
            let Err((failure, _)) = backend.http_streamed(&b, meta, None).await.unwrap() else {
                panic!("expected HTTP_DESTINATION_DENIED on http_streamed for {blocked_url}");
            };
            assert_eq!(failure.code, "HTTP_DESTINATION_DENIED", "{blocked_url}");
        }

        // Zero backend invocations happened for any denied call.
        assert_eq!(resolver.0.load(Ordering::SeqCst), 0);
        assert_eq!(db.0.load(Ordering::SeqCst), 0);
        assert_eq!(http.0.load(Ordering::SeqCst), 0);
        assert_eq!(presign.0.load(Ordering::SeqCst), 0);

        // Allowed connection succeeds on all five endpoints, and allowed public host succeeds.
        backend.describe_connection(&b, "conn-ok").await.unwrap();
        backend
            .sql(&b, "conn-ok", SqlOperation::Query, sql_req)
            .await
            .unwrap();
        backend
            .http(&b, conn_http_meta("conn-ok"), None)
            .await
            .unwrap()
            .unwrap();
        assert!(
            backend
                .http_streamed(&b, conn_http_meta("conn-ok"), None)
                .await
                .unwrap()
                .is_ok()
        );
        backend.presign(&b, "conn-ok", presign_req).await.unwrap();
        let allowed_public = OutboundMeta {
            method: "GET".into(),
            destination: OutboundDestination::Public("https://ALLOWED.EXAMPLE.COM/v1".into()),
            headers: vec![],
            timeout_ms: Some(1_000),
            max_response_bytes: None,
            has_body: false,
            stream: false,
            blobs: Vec::new(),
        };
        backend
            .http(&b, allowed_public, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolver.0.load(Ordering::SeqCst), 1);
        assert_eq!(db.0.load(Ordering::SeqCst), 1);
        assert_eq!(http.0.load(Ordering::SeqCst), 3);
        assert_eq!(presign.0.load(Ordering::SeqCst), 1);

        // Space/tag rules fail closed without ConnectionScopeHost, then evaluate and cache once installed.
        let b_space = Binding {
            tenant_id: "tenant-a".into(),
            instance_id: String::new(),
            launch_id: "test-space-perm".into(),
            root_lease_epoch: 0,
        };
        let space_perms = RunPermissions {
            connections: ConnectionsPermission::rule(ScopeRule {
                allow: ScopePart {
                    spaces: vec!["support".into()],
                    ..Default::default()
                },
                deny: ScopePart::default(),
            }),
            public_http: PublicHttpPermission::None,
            ..Default::default()
        };
        launches
            .begin_test_with_permissions(
                b_space.clone(),
                b"{}".to_vec(),
                StandaloneControl::Denied,
                Arc::downgrade(&runtime),
                Some(space_perms),
            )
            .unwrap();
        // Fails closed with no ConnectionScopeHost installed.
        assert_eq!(
            backend
                .describe_connection(&b_space, "conn-support")
                .await
                .unwrap_err()
                .code
                .http_status(),
            403
        );
        // Install ConnectionScopeHost: allowed connection is evaluated once and cached.
        let scope_host = Arc::new(CountingScope {
            calls: AtomicUsize::new(0),
            allowed_id: "conn-support".into(),
        });
        launches
            .set_connection_scope_host(scope_host.clone())
            .unwrap();
        backend
            .describe_connection(&b_space, "conn-support")
            .await
            .unwrap();
        backend
            .http(&b_space, conn_http_meta("conn-support"), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            scope_host.calls.load(Ordering::SeqCst),
            1,
            "space/tag decision must be cached per connection_id on the launch"
        );
        assert_eq!(
            backend
                .describe_connection(&b_space, "conn-billing")
                .await
                .unwrap_err()
                .code
                .http_status(),
            403
        );
    }

    #[tokio::test]
    async fn sftp_enforces_run_permissions_on_primary_and_option_b_storage_connections() {
        use runtara_dsl::run_permissions::{ConnectionsPermission, RunPermissions};
        use runtara_sftp_contract::{
            ListRequest, ListResponse, SftpError, SftpRequest, SftpResponse,
            TransferToStorageRequest, TransferToStorageResponse,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingSftp(AtomicUsize);
        #[async_trait::async_trait]
        impl SftpHost for CountingSftp {
            async fn call(
                &self,
                _tenant: &str,
                _connection_id: &str,
                request: SftpRequest,
            ) -> Result<SftpResponse, SftpError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                match request {
                    SftpRequest::List(r) => Ok(SftpResponse::List(ListResponse {
                        path: r.path,
                        entries: vec![],
                        truncated: false,
                    })),
                    SftpRequest::TransferToStorage(r) => {
                        Ok(SftpResponse::TransferToStorage(TransferToStorageResponse {
                            source_path: r.source_path,
                            bucket: r.bucket,
                            key: r.key,
                            bytes_transferred: 0,
                            sha256:
                                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                                    .into(),
                            etag: None,
                        }))
                    }
                    _ => unreachable!(),
                }
            }
        }

        let launches = Arc::new(ApiLaunches::default());
        let sftp = Arc::new(CountingSftp(AtomicUsize::new(0)));
        launches.set_sftp(sftp.clone()).unwrap();

        let runtime: Arc<dyn RuntimeHost> = Arc::new(
            crate::runtime_host::CallWithNoRun::for_ephemeral(None, StandaloneControl::Denied),
        );
        let b = Binding {
            tenant_id: "tenant-a".into(),
            instance_id: "inst-sftp-perm".into(),
            launch_id: "launch-sftp-perm-1".into(),
            root_lease_epoch: 1,
        };
        let perms = RunPermissions {
            connections: ConnectionsPermission::only_ids(["sftp-ok".into(), "storage-ok".into()]),
            ..Default::default()
        };
        launches
            .begin_with_permissions(
                b.clone(),
                RunInfo {
                    instance_id: b.instance_id.clone(),
                    tenant_id: b.tenant_id.clone(),
                    workflow_id: None,
                    version: None,
                    attempt: None,
                    launch_kind: "start".into(),
                    debug: false,
                    dry_run: false,
                    deadline_ms: None,
                    api_version: runtara_workflow_api::api_version(),
                    capability_id: None,
                },
                b"{}".to_vec(),
                Arc::downgrade(&runtime),
                WorkflowApiControls::remote(Arc::new(|_| {})),
                Some(perms),
            )
            .unwrap();
        let backend = launches.backend();

        let list_req = serde_json::to_vec(&SftpRequest::List(ListRequest {
            path: "/".into(),
            max_entries: None,
        }))
        .unwrap();

        // Disallowed primary SFTP connection is denied before reaching host.
        let err = backend
            .sftp(&b, "sftp-bad", list_req.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code.http_status(), 403);
        assert_eq!(
            err.details.as_ref().and_then(|d| d["code"].as_str()),
            Some("CONNECTION_DENIED")
        );

        // Allowed primary SFTP + disallowed secondary storage connection is denied.
        let transfer_bad =
            serde_json::to_vec(&SftpRequest::TransferToStorage(TransferToStorageRequest {
                source_path: "/exports/a.csv".into(),
                storage_connection_id: "storage-bad".into(),
                bucket: "exports".into(),
                key: "a.csv".into(),
                content_type: None,
                max_bytes: None,
            }))
            .unwrap();
        let err = backend.sftp(&b, "sftp-ok", transfer_bad).await.unwrap_err();
        assert_eq!(err.code.http_status(), 403);
        assert_eq!(
            err.details.as_ref().and_then(|d| d["code"].as_str()),
            Some("CONNECTION_DENIED")
        );
        assert_eq!(sftp.0.load(Ordering::SeqCst), 0);

        // Allowed primary + allowed secondary reaches host.
        let transfer_ok =
            serde_json::to_vec(&SftpRequest::TransferToStorage(TransferToStorageRequest {
                source_path: "/exports/a.csv".into(),
                storage_connection_id: "storage-ok".into(),
                bucket: "exports".into(),
                key: "a.csv".into(),
                content_type: None,
                max_bytes: None,
            }))
            .unwrap();
        backend.sftp(&b, "sftp-ok", list_req).await.unwrap();
        backend.sftp(&b, "sftp-ok", transfer_ok).await.unwrap();
        assert_eq!(sftp.0.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn blob_endpoints_enforce_run_permissions() {
        use crate::blob_host::{BlobContext, BlobHost};
        use runtara_dsl::run_permissions::{
            ConnectionsPermission, PublicHttpPermission, RunPermissions,
        };
        use runtara_workflow_api::{
            ApiError, BlobFromHttpRequest, BlobFromHttpResponse, BlobFromS3Request,
            BlobToHttpRequest, BlobToHttpResponse, BlobToS3Request, BlobToS3Response,
            BlobUploadBodyMode, ConnectionTarget, OutboundDestination, WireBlobRef,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingBlobs(AtomicUsize);
        #[async_trait::async_trait]
        impl BlobHost for CountingBlobs {
            async fn meta(
                &self,
                _ctx: &BlobContext,
                blob_id: &str,
            ) -> Result<WireBlobRef, ApiError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(WireBlobRef {
                    blob_id: blob_id.to_owned(),
                    filename: Some("doc.pdf".into()),
                    content_type: "application/pdf".into(),
                    size_bytes: 10,
                    sha256: Some("a".repeat(64)),
                })
            }
            async fn from_http(
                &self,
                _ctx: &BlobContext,
                _req: BlobFromHttpRequest,
            ) -> Result<BlobFromHttpResponse, ApiError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(BlobFromHttpResponse {
                    status: 200,
                    headers: Vec::new(),
                    blob: WireBlobRef {
                        blob_id: "blob_01937c5a12347abc8000abcdef012345".into(),
                        filename: None,
                        content_type: "application/pdf".into(),
                        size_bytes: 4,
                        sha256: Some("a".repeat(64)),
                    },
                })
            }
            async fn to_http(
                &self,
                _ctx: &BlobContext,
                _blob_id: &str,
                _req: BlobToHttpRequest,
            ) -> Result<BlobToHttpResponse, ApiError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(BlobToHttpResponse {
                    status: 200,
                    headers: Vec::new(),
                    body_text: Some("ok".into()),
                    body_base64: None,
                })
            }
            async fn from_s3(
                &self,
                _ctx: &BlobContext,
                _req: BlobFromS3Request,
            ) -> Result<WireBlobRef, ApiError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(WireBlobRef {
                    blob_id: "blob_01937c5a12347abc8000abcdef012345".into(),
                    filename: None,
                    content_type: "application/pdf".into(),
                    size_bytes: 4,
                    sha256: Some("a".repeat(64)),
                })
            }
            async fn to_s3(
                &self,
                _ctx: &BlobContext,
                _blob_id: &str,
                req: BlobToS3Request,
            ) -> Result<BlobToS3Response, ApiError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(BlobToS3Response {
                    bucket: req.bucket,
                    key: req.key,
                    size_bytes: 4,
                    sha256: "a".repeat(64),
                    etag: None,
                })
            }
            async fn put(
                &self,
                ctx: &BlobContext,
                content_type: String,
                filename: Option<String>,
                bytes: bytes::Bytes,
            ) -> Result<WireBlobRef, ApiError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                assert_eq!(ctx.instance_id.as_deref(), Some("inst-blob-perm"));
                Ok(WireBlobRef {
                    blob_id: "blob_made".into(),
                    filename,
                    content_type,
                    size_bytes: bytes.len() as u64,
                    sha256: None,
                })
            }
            async fn read(
                &self,
                _ctx: &BlobContext,
                _blob_id: &str,
                _max_bytes: u64,
            ) -> Result<bytes::Bytes, ApiError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(bytes::Bytes::from_static(b"%PDF"))
            }
        }

        let launches = Arc::new(ApiLaunches::default());
        let blobs = Arc::new(CountingBlobs(AtomicUsize::new(0)));
        launches.set_blobs(blobs.clone()).unwrap();

        let runtime: Arc<dyn RuntimeHost> = Arc::new(
            crate::runtime_host::CallWithNoRun::for_ephemeral(None, StandaloneControl::Denied),
        );
        let b = Binding {
            tenant_id: "tenant-a".into(),
            instance_id: "inst-blob-perm".into(),
            launch_id: "launch-blob-perm-1".into(),
            root_lease_epoch: 1,
        };
        let perms = RunPermissions {
            connections: ConnectionsPermission::only_ids(["conn-ok".into()]),
            public_http: PublicHttpPermission::AllowHosts(vec!["allowed.example.com".into()]),
            ..Default::default()
        };
        launches
            .begin_with_permissions(
                b.clone(),
                RunInfo {
                    instance_id: b.instance_id.clone(),
                    tenant_id: b.tenant_id.clone(),
                    workflow_id: None,
                    version: None,
                    attempt: None,
                    launch_kind: "start".into(),
                    debug: false,
                    dry_run: false,
                    deadline_ms: None,
                    api_version: runtara_workflow_api::api_version(),
                    capability_id: None,
                },
                b"{}".to_vec(),
                Arc::downgrade(&runtime),
                WorkflowApiControls::remote(Arc::new(|_| {})),
                Some(perms),
            )
            .unwrap();
        let backend = launches.backend();

        // 1. Disallowed public HTTP destination on from_http is denied.
        let err = backend
            .blob_from_http(
                &b,
                BlobFromHttpRequest {
                    destination: OutboundDestination::Public(
                        "https://blocked.example.com/a.pdf".into(),
                    ),
                    method: "GET".into(),
                    headers: Vec::new(),
                    body_base64: None,
                    filename: None,
                    content_type: None,
                    max_bytes: None,
                    timeout_ms: None,
                    idempotency_key: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code.http_status(), 403);
        assert!(matches!(
            err.code,
            ErrorCode::Domain { ref code, .. } if code == "HTTP_DESTINATION_DENIED"
        ));

        // 2. Disallowed connection on to_http is denied.
        let err = backend
            .blob_to_http(
                &b,
                "blob_01937c5a12347abc8000abcdef012345",
                BlobToHttpRequest {
                    destination: OutboundDestination::Connection(ConnectionTarget {
                        connection_id: "conn-bad".into(),
                        url: "/upload".into(),
                        endpoint: None,
                        ai_provider: None,
                        aws_service: None,
                    }),
                    method: "POST".into(),
                    headers: Vec::new(),
                    body_mode: BlobUploadBodyMode::Raw,
                    timeout_ms: None,
                    max_response_bytes: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code.http_status(), 403);
        assert!(matches!(
            err.code,
            ErrorCode::Domain { ref code, .. } if code == "CONNECTION_DENIED"
        ));

        // 3. Disallowed connection on from_s3 and to_s3 is denied.
        let err = backend
            .blob_from_s3(
                &b,
                BlobFromS3Request {
                    connection_id: "conn-bad".into(),
                    bucket: "b".into(),
                    key: "k".into(),
                    filename: None,
                    content_type: None,
                    max_bytes: None,
                    idempotency_key: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code.http_status(), 403);

        let err = backend
            .blob_to_s3(
                &b,
                "blob_01937c5a12347abc8000abcdef012345",
                BlobToS3Request {
                    connection_id: "conn-bad".into(),
                    bucket: "b".into(),
                    key: "k".into(),
                    content_type: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code.http_status(), 403);

        assert_eq!(blobs.0.load(Ordering::SeqCst), 0);

        // 4. Allowed destinations/connections reach BlobHost.
        backend
            .blob_from_http(
                &b,
                BlobFromHttpRequest {
                    destination: OutboundDestination::Public(
                        "https://allowed.example.com/a.pdf".into(),
                    ),
                    method: "GET".into(),
                    headers: Vec::new(),
                    body_base64: None,
                    filename: None,
                    content_type: None,
                    max_bytes: None,
                    timeout_ms: None,
                    idempotency_key: None,
                },
            )
            .await
            .unwrap();
        backend
            .blob_from_s3(
                &b,
                BlobFromS3Request {
                    connection_id: "conn-ok".into(),
                    bucket: "b".into(),
                    key: "k".into(),
                    filename: None,
                    content_type: None,
                    max_bytes: None,
                    idempotency_key: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(blobs.0.load(Ordering::SeqCst), 2);

        // 5. What a step made is stored as a blob of the run.
        let made = backend
            .blob_put(
                &b,
                "image/png".into(),
                Some("generated.png".into()),
                Bytes::from_static(b"\x89PNG"),
            )
            .await
            .unwrap();
        assert_eq!(made.blob_id, "blob_made");
        assert_eq!(made.content_type, "image/png");
        assert_eq!(made.size_bytes, 4);
        assert_eq!(blobs.0.load(Ordering::SeqCst), 3);
    }

    /// A request names the blobs it carries; the host fills in each one's
    /// base64 at its marker, for a connection only (`docs/ai-documents.md`).
    #[tokio::test]
    async fn the_host_fills_the_blobs_a_request_names_into_its_body() {
        use crate::blob_host::{BlobContext, BlobHost};
        use runtara_dsl::run_permissions::RunPermissions;
        use runtara_workflow_api::{
            BlobFromHttpRequest, BlobFromHttpResponse, BlobFromS3Request, BlobToHttpRequest,
            BlobToHttpResponse, BlobToS3Request, BlobToS3Response, ConnectionTarget,
            OutboundDestination, WireBlobRef,
        };

        struct OneBlob;
        #[async_trait]
        impl BlobHost for OneBlob {
            async fn meta(&self, _: &BlobContext, _: &str) -> Result<WireBlobRef, ApiError> {
                unreachable!()
            }
            async fn from_http(
                &self,
                _: &BlobContext,
                _: BlobFromHttpRequest,
            ) -> Result<BlobFromHttpResponse, ApiError> {
                unreachable!()
            }
            async fn to_http(
                &self,
                _: &BlobContext,
                _: &str,
                _: BlobToHttpRequest,
            ) -> Result<BlobToHttpResponse, ApiError> {
                unreachable!()
            }
            async fn from_s3(
                &self,
                _: &BlobContext,
                _: BlobFromS3Request,
            ) -> Result<WireBlobRef, ApiError> {
                unreachable!()
            }
            async fn to_s3(
                &self,
                _: &BlobContext,
                _: &str,
                _: BlobToS3Request,
            ) -> Result<BlobToS3Response, ApiError> {
                unreachable!()
            }
            async fn put(
                &self,
                _: &BlobContext,
                _: String,
                _: Option<String>,
                _: bytes::Bytes,
            ) -> Result<WireBlobRef, ApiError> {
                unreachable!()
            }
            async fn read(
                &self,
                ctx: &BlobContext,
                blob_id: &str,
                max_bytes: u64,
            ) -> Result<bytes::Bytes, ApiError> {
                assert_eq!(ctx.tenant_id, "tenant-a");
                if blob_id != "blob_pdf" {
                    return Err(ApiError::domain(
                        "BLOB_NOT_FOUND",
                        ErrorCode::NotFound,
                        "not found",
                    ));
                }
                assert!(max_bytes >= 4);
                Ok(bytes::Bytes::from_static(b"%PDF"))
            }
        }

        struct Recording(Mutex<Vec<Option<Vec<u8>>>>);
        #[async_trait]
        impl OutboundHttpHost for Recording {
            async fn request(
                &self,
                _context: &crate::outbound_http::OutboundContext,
                request: RequestOptions,
            ) -> Result<crate::outbound_http::Response, crate::outbound_http::OutboundError>
            {
                self.0.lock().unwrap().push(request.body);
                Ok(crate::outbound_http::Response {
                    status: 200,
                    headers: vec![],
                    body: b"{}".to_vec(),
                })
            }
        }

        let launches = Arc::new(ApiLaunches::default());
        let sent = Arc::new(Recording(Mutex::new(Vec::new())));
        launches.set_outbound_http(sent.clone()).unwrap();
        launches.set_blobs(Arc::new(OneBlob)).unwrap();
        let runtime: Arc<dyn RuntimeHost> = Arc::new(
            crate::runtime_host::CallWithNoRun::for_ephemeral(None, StandaloneControl::Denied),
        );
        let b = Binding {
            tenant_id: "tenant-a".into(),
            instance_id: "inst-blobs".into(),
            launch_id: "launch-blobs-1".into(),
            root_lease_epoch: 1,
        };
        launches
            .begin_with_permissions(
                b.clone(),
                RunInfo {
                    instance_id: b.instance_id.clone(),
                    tenant_id: b.tenant_id.clone(),
                    workflow_id: None,
                    version: None,
                    attempt: None,
                    launch_kind: "start".into(),
                    debug: false,
                    dry_run: false,
                    deadline_ms: None,
                    api_version: runtara_workflow_api::api_version(),
                    capability_id: None,
                },
                b"{}".to_vec(),
                Arc::downgrade(&runtime),
                WorkflowApiControls::remote(Arc::new(|_| {})),
                Some(RunPermissions::default()),
            )
            .unwrap();
        let backend = launches.backend();

        let meta = |destination: OutboundDestination, blobs: &[&str]| OutboundMeta {
            method: "POST".into(),
            destination,
            headers: vec![],
            timeout_ms: None,
            max_response_bytes: None,
            has_body: true,
            stream: false,
            blobs: blobs.iter().map(|id| id.to_string()).collect(),
        };
        let to_model = || {
            OutboundDestination::Connection(ConnectionTarget {
                connection_id: "llm".into(),
                url: "/v1/messages".into(),
                endpoint: None,
                ai_provider: Some("anthropic".into()),
                aws_service: None,
            })
        };
        let body = |text: &str| Some(text.as_bytes().to_vec());

        // Filled in where the marker stands; another blob's marker stays.
        backend
            .http(
                &b,
                meta(to_model(), &["blob_pdf"]),
                body(r#"{"data":"runtara-blob-base64:blob_pdf","x":"runtara-blob-base64:blob_other"}"#),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            sent.0.lock().unwrap()[0].as_deref(),
            Some(&br#"{"data":"JVBERg==","x":"runtara-blob-base64:blob_other"}"#[..])
        );

        // Only to a connection.
        let (failure, _) = backend
            .http(
                &b,
                meta(
                    OutboundDestination::Public("https://example.com/".into()),
                    &["blob_pdf"],
                ),
                body(r#"{"data":"runtara-blob-base64:blob_pdf"}"#),
            )
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(failure.code, "HTTP_BLOBS_DENIED");
        assert_eq!(failure.status, Some(403));

        // A blob the run cannot read is not found, and nothing is sent.
        let (failure, _) = backend
            .http(
                &b,
                meta(to_model(), &["blob_gone"]),
                body(r#"{"data":"runtara-blob-base64:blob_gone"}"#),
            )
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(failure.code, "BLOB_NOT_FOUND");
        assert_eq!(failure.status, Some(404));

        // A named blob the body does not carry is refused.
        let (failure, _) = backend
            .http(
                &b,
                meta(to_model(), &["blob_pdf"]),
                body(r#"{"text":"hi"}"#),
            )
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(failure.code, "BLOB_NOT_IN_BODY");
        assert_eq!(sent.0.lock().unwrap().len(), 1);
    }
}
