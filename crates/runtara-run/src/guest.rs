// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The guest: a compiled workflow under Wasmtime, given what the embedded
//! runner gives it (`runtara-component-host`'s `workflow.rs`) and nothing
//! more. Its only way out is `wasi:http@0.3` to the workflow API origin,
//! which goes over the socket this process was handed.

use std::collections::BTreeMap;
use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http2::SendRequest;
use runtara_workflow_api::{Caps, headers};
use wasmtime::component::{Component, Linker, ResourceTable, TypedFunc};
use wasmtime::{Config, Engine, OptLevel, Store, UpdateDeadline};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_http::{
    Error as HttpError, RequestOptions, WasiBody, WasiHttp, WasiHttpCtx, WasiHttpCtxView,
    WasiHttpHooks, WasiHttpView,
};

/// The export a compiled workflow runs by.
pub const RUN_EXPORT: &str = "wasi:cli/run@0.3.0";
/// The same entry as a WASI 0.2 command exports it (`wasi:cli/run@0.2.N`):
/// what a program built for `wasm32-wasip2` is. Its `run` has the signature
/// of [`RUN_EXPORT`]'s. The workflow compiler is one
/// (docs/compiler-on-an-executor.md).
const RUN_EXPORT_02: &str = "wasi:cli/run@0.2.";

/// The entry `component` runs by: [`RUN_EXPORT`], or a WASI 0.2 command's.
fn run_export(engine: &Engine, component: &Component) -> Option<String> {
    let mut command = None;
    for (name, _) in component.component_type().exports(engine) {
        if name == RUN_EXPORT {
            return Some(name.to_owned());
        }
        if name.starts_with(RUN_EXPORT_02) {
            command = Some(name.to_owned());
        }
    }
    command
}
/// How often the epoch advances: how soon a guest that only computes is
/// interrupted, and how often it lets the relay's tasks run.
const EPOCH_TICK: Duration = Duration::from_millis(100);
/// The longest reason reported for a guest that failed.
const MAX_REASON: usize = 2048;

/// The engine a component is compiled for and run on: `compile` and `run`
/// must agree on it, which they do by being this one function in one binary.
pub fn engine() -> Result<Engine, String> {
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.async_stack_size(2 * 1024 * 1024);
    config.consume_fuel(false);
    config.epoch_interruption(true);
    config.cranelift_opt_level(OptLevel::Speed);
    config.parallel_compilation(true);
    config.wasm_backtrace_max_frames(NonZeroUsize::new(64));
    Engine::new(&config).map_err(|error| format!("{error:#}"))
}

/// Compiles `wasm` for [`engine`], refusing a component this process could
/// not run: one that exports no `wasi:cli/run`, or that imports
/// something a run is not given. That is decided as a run decides it, by
/// linking: a guest is given WASI and `wasi:http`, and an import of anything
/// else that has a function in it has nothing behind it here. (Interfaces of
/// types alone, and trusted pins, need nothing behind them.)
pub fn compile(engine: &Engine, wasm: &[u8]) -> Result<Vec<u8>, String> {
    let component = Component::new(engine, wasm).map_err(|error| format!("{error:#}"))?;
    if run_export(engine, &component).is_none() {
        return Err("the component does not export wasi:cli/run".to_owned());
    }
    // A dry run's artifact imports its mocks: it is compiled here as any
    // other, and links only in a run whose spec names a dry run.
    linker(engine, true)
        .and_then(|linker| linker.instantiate_pre(&component))
        .map_err(|error| format!("the component cannot be linked: {error:#}"))?;
    component.serialize().map_err(|error| format!("{error:#}"))
}

/// Compiles `runtara_workflow_stdlib.wasm` for [`engine`], refusing any
/// component that does not export `runtara:workflow-stdlib/json` or cannot link
/// against the run's WASI linker.
pub fn compile_stdlib(engine: &Engine, wasm: &[u8]) -> Result<Vec<u8>, String> {
    let component = Component::new(engine, wasm).map_err(|error| format!("{error:#}"))?;
    if !crate::stdlib_link::exports_workflow_stdlib(engine, &component) {
        return Err(format!(
            "the component does not export {}",
            crate::stdlib_link::STDLIB_INTERFACE
        ));
    }
    linker(engine, false)
        .and_then(|linker| linker.instantiate_pre(&component))
        .map_err(|error| format!("the workflow stdlib cannot be linked: {error:#}"))?;
    component.serialize().map_err(|error| format!("{error:#}"))
}

/// What a run may use.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Linear memory, summed over the guest's memories.
    pub memory_bytes: usize,
    /// Elements in any one table.
    pub table_elements: usize,
    /// How long the guest may run.
    pub lifetime: Duration,
    pub env: BTreeMap<String, String>,
    /// A dry run's seed: the run links `runtara:dry-run/mocks` and draws its
    /// randomness from it. `None` for every other run.
    pub dry_run_seed: Option<u64>,
}

/// How the guest's `run` ended. What the run's outcome is, the guest posted
/// (or did not) over the API; this says only what became of the guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// `run` returned ok.
    Returned,
    /// `run` returned an error.
    Failed,
    /// The guest trapped, or could not be started.
    Trapped(String),
    /// The guest ran past its lifetime.
    Timeout,
}

struct Limiter {
    max_memory_bytes: usize,
    max_table_elements: usize,
    memory_bytes: usize,
}

impl wasmtime::ResourceLimiter for Limiter {
    // Also called for each memory's first allocation (`current` is 0).
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let total = (self.memory_bytes - current).saturating_add(desired);
        if total > self.max_memory_bytes {
            return Ok(false);
        }
        self.memory_bytes = total;
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(desired <= self.max_table_elements)
    }
}

type IoFuture = Box<dyn Future<Output = Result<(), HttpError>> + Send>;
type SendFuture =
    Box<dyn Future<Output = Result<(http::Response<WasiBody>, IoFuture), HttpError>> + Send>;

fn denied() -> SendFuture {
    Box::new(async { Err(HttpError::HttpRequestDenied) })
}

/// `wasi:http@0.2` for a workflow: always denied, as on the embedded runner.
/// (A WASI 0.2 command has no other `wasi:http`, and reaches the workflow
/// API origin over it: see [`State::p2_http`].)
struct Denied;

impl WasiHttpHooks for Denied {
    fn send_request(
        &mut self,
        _request: http::Request<WasiBody>,
        _options: Option<RequestOptions>,
        _fut: IoFuture,
    ) -> SendFuture {
        denied()
    }
}

/// A request in flight, dropped with the guest's call.
struct AbortOnDrop<T>(tokio::task::JoinHandle<Result<T, HttpError>>);

impl<T> Future for AbortOnDrop<T> {
    type Output = Result<T, HttpError>;

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx).map(|joined| {
            joined.unwrap_or_else(|error| Err(HttpError::InternalError(Some(error.to_string()))))
        })
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `wasi:http@0.3`: the workflow API origin goes over the socket; every
/// other request is denied.
struct Api {
    socket: SendRequest<Full<Bytes>>,
    caps: Caps,
}

fn is_workflow_api(uri: &http::Uri) -> bool {
    uri.authority().is_some_and(|authority| {
        runtara_workflow_api::is_api_origin(
            uri.scheme_str(),
            authority.as_str(),
            authority.host(),
            authority.port_u16(),
        )
    })
}

impl WasiHttpHooks for Api {
    fn send_request(
        &mut self,
        request: http::Request<WasiBody>,
        _options: Option<RequestOptions>,
        _fut: IoFuture,
    ) -> SendFuture {
        if !is_workflow_api(request.uri()) {
            return denied();
        }
        let mut socket = self.socket.clone();
        let caps = self.caps;
        // On a task of its own, so the call makes progress while the guest
        // computes: the Store's event loop polls the returned future only
        // when the guest yields to it.
        let served = AbortOnDrop(tokio::spawn(async move {
            let (parts, body) = request.into_parts();
            let limit = caps.request_body_bytes;
            let body = Limited::new(body, limit)
                .collect()
                .await
                .map_err(|_| HttpError::HttpRequestBodySize(Some(limit as u64)))?
                .to_bytes();
            let mut relayed = http::Request::builder()
                .method(parts.method)
                .uri(parts.uri)
                .body(Full::new(body))
                .map_err(|_| HttpError::HttpRequestUriInvalid)?;
            for (name, value) in &parts.headers {
                if !headers::is_stripped(name.as_str()) && name != http::header::HOST {
                    relayed.headers_mut().append(name.clone(), value.clone());
                }
            }
            let response = socket
                .send_request(relayed)
                .await
                .map_err(|_| HttpError::ConnectionTerminated)?;
            // Handed on as it arrives, capped as it passes: an answer that
            // streams reaches the guest a piece at a time.
            let limit = caps.response_body_bytes;
            Ok(response.map(|body| {
                Limited::new(body, limit)
                    .map_err(move |error| {
                        if error.is::<http_body_util::LengthLimitError>() {
                            HttpError::HttpResponseBodySize(Some(limit as u64))
                        } else {
                            HttpError::HttpProtocolError
                        }
                    })
                    .boxed_unsync()
            }))
        }));
        Box::new(async move {
            let response: http::Response<WasiBody> = served.await?;
            let io: IoFuture = Box::new(async { Ok(()) });
            Ok((response, io))
        })
    }
}

pub(crate) struct State {
    wasi: WasiCtx,
    http: WasiHttpCtx,
    table: ResourceTable,
    denied: Denied,
    /// Whether the guest is a WASI 0.2 command.
    command_02: bool,
    api: Api,
    limiter: Limiter,
    deadline: Instant,
    timed_out: bool,
    /// The run's linked workflow stdlib instance, when provided on descriptor 5.
    pub(crate) stdlib: Option<crate::stdlib_link::LinkedStdlib>,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for State {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.api,
        }
    }
}

impl State {
    /// The API socket, for a host import that calls the workflow API itself
    /// (a dry run's mocks).
    pub(crate) fn api_socket(&self) -> SendRequest<Full<Bytes>> {
        self.api.socket.clone()
    }

    /// `wasi:http@0.2`. A guest that runs by [`RUN_EXPORT`] is given
    /// `wasi:http@0.3` to the workflow API origin and this is denied to it.
    /// A WASI 0.2 command has only this one, so it is what reaches the same
    /// origin, over the same socket, and nothing else: no guest is given
    /// two ways out.
    fn p2_http(&mut self) -> WasiHttpCtxView<'_> {
        let hooks: &mut dyn WasiHttpHooks = if self.command_02 {
            &mut self.api
        } else {
            &mut self.denied
        };
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks,
        }
    }
}

fn linker(engine: &Engine, dry_run: bool) -> wasmtime::Result<Linker<State>> {
    let mut linker = Linker::<State>::new(engine);
    wasmtime_wasi::p2::add_to_linker_async(&mut linker)?;
    {
        use wasmtime_wasi_http::p2::bindings;
        let options = bindings::LinkOptions::default();
        bindings::http::outgoing_handler::add_to_linker::<_, WasiHttp>(
            &mut linker,
            State::p2_http,
        )?;
        bindings::http::types::add_to_linker::<_, WasiHttp>(
            &mut linker,
            &options.into(),
            State::p2_http,
        )?;
    }
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    crate::stdlib_link::add_forwarders(&mut linker)?;
    if dry_run {
        crate::dry_run::add_mocks(&mut linker)?;
    }
    Ok(linker)
}

fn reason(error: impl std::fmt::Display) -> String {
    let mut text = format!("{error:#}");
    if text.len() > MAX_REASON {
        let mut end = MAX_REASON;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// Runs the precompiled workflow `compiled` (what [`compile`] made, for
/// [`engine`]) to its end, its workflow API calls sent on `socket`.
/// When `compiled_stdlib` is `Some`, it is deserialized and instantiated in the
/// guest's `Store` before the workflow so `DirectStdlibMode::Linked` workflows
/// execute identically to the embedded runner.
///
/// # Safety
///
/// `compiled` (and `compiled_stdlib`, if present) must be what [`compile`] /
/// [`compile_stdlib`] returned for this build: Wasmtime runs them as machine
/// code without checking them.
pub async unsafe fn run(
    engine: &Engine,
    compiled: &[u8],
    compiled_stdlib: Option<&[u8]>,
    limits: Limits,
    socket: SendRequest<Full<Bytes>>,
) -> Ended {
    // SAFETY: the caller's contract.
    let component = match unsafe { Component::deserialize(engine, compiled) } {
        Ok(component) => component,
        Err(error) => return Ended::Trapped(reason(error)),
    };
    let stdlib_component = match compiled_stdlib {
        Some(bytes) => match unsafe { Component::deserialize(engine, bytes) } {
            Ok(component) => Some(component),
            Err(error) => return Ended::Trapped(reason(error)),
        },
        None => None,
    };
    if stdlib_component.is_none() && crate::stdlib_link::imports_linked_stdlib(engine, &component) {
        return Ended::Trapped(
            "workflow imports linked stdlib, but no workflow stdlib was provided on fd 5"
                .to_owned(),
        );
    }
    let linker = match linker(engine, limits.dry_run_seed.is_some()) {
        Ok(linker) => linker,
        Err(error) => return Ended::Trapped(reason(error)),
    };

    let mut wasi = WasiCtxBuilder::new();
    // No socket of any kind, and no file: nothing is preopened.
    wasi.allow_tcp(false)
        .allow_udp(false)
        .allow_ip_name_lookup(false)
        .stdout(std::io::stderr())
        .stderr(std::io::stderr());
    for (name, value) in &limits.env {
        wasi.env(name, value);
    }
    if let Some(seed) = limits.dry_run_seed {
        crate::dry_run::seed(&mut wasi, seed);
    }
    let state = State {
        wasi: wasi.build(),
        http: WasiHttpCtx::new(),
        table: ResourceTable::new(),
        denied: Denied,
        api: Api {
            socket,
            caps: Caps::default(),
        },
        limiter: Limiter {
            max_memory_bytes: limits.memory_bytes,
            max_table_elements: limits.table_elements,
            memory_bytes: 0,
        },
        deadline: Instant::now() + limits.lifetime,
        timed_out: false,
        command_02: run_export(engine, &component).is_some_and(|entry| entry != RUN_EXPORT),
        stdlib: None,
    };
    let mut store = Store::new(engine, state);
    store.limiter(|state| &mut state.limiter);
    // At each tick a guest past its lifetime is interrupted; any other lets
    // this thread's other tasks (the relay) run, then goes on.
    store.epoch_deadline_callback(|mut context| {
        if Instant::now() >= context.data().deadline {
            context.data_mut().timed_out = true;
            return Ok(UpdateDeadline::Interrupt);
        }
        Ok(UpdateDeadline::Yield(1))
    });
    store.set_epoch_deadline(1);
    let ticker = engine.clone();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(EPOCH_TICK);
            ticker.increment_epoch();
        }
    });

    let called = async {
        if let Some(ref stdlib_comp) = stdlib_component {
            let linked = crate::stdlib_link::instantiate(&linker, stdlib_comp, &mut store).await?;
            store.data_mut().stdlib = Some(linked);
        }
        let entry = run_export(engine, &component)
            .ok_or_else(|| wasmtime::Error::msg("no wasi:cli/run export"))?;
        let instance = linker.instantiate_async(&mut store, &component).await?;
        let interface = instance
            .get_export_index(&mut store, None, &entry)
            .ok_or_else(|| wasmtime::Error::msg(format!("no {entry} export")))?;
        let run = instance
            .get_export_index(&mut store, Some(&interface), "run")
            .ok_or_else(|| wasmtime::Error::msg(format!("{entry} has no run")))?;
        let run: TypedFunc<(), (Result<(), ()>,)> = instance.get_typed_func(&mut store, run)?;
        let (ran,) = run.call_async(&mut store, ()).await?;
        Ok::<_, wasmtime::Error>(ran)
    };
    // A guest waiting on a call computes nothing, so no tick interrupts it:
    // its lifetime is bounded here as well.
    let ran = tokio::time::timeout(limits.lifetime, called).await;
    match ran {
        Err(_) => Ended::Timeout,
        Ok(Ok(Ok(()))) => Ended::Returned,
        Ok(Ok(Err(()))) => Ended::Failed,
        Ok(Err(_)) if store.data().timed_out => Ended::Timeout,
        Ok(Err(error)) => Ended::Trapped(reason(error)),
    }
}
