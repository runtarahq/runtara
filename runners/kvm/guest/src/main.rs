//! The guest runtime (`runtime.elf`): runs one workflow, a WASI command
//! compiled by `compile`, in the VM `launch` makes. `launch` supplies the
//! system calls it makes.
//!
//! The workflow reaches one place outside the VM: the host origin, which the
//! shim relays to the run channel ([`host_origin`]). Every other HTTP request
//! is refused; no socket is ever allowed, and no directory is opened to it.
//!
//! Derived from Fenders' `runtime/guest` (Apache-2.0; see NOTICE).
use runtara_kvm_engine::AggregateLimits;
use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Engine, Store};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};
use wasmtime_wasi_http::{
    RequestOptions, WasiBody, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks, WasiHttpView,
};

mod host_origin;

// musl's allocator takes each small allocation from mmap and gives it back
// almost at once, and each is a VM exit (~350 per run): dlmalloc takes
// memory in large chunks and keeps it.
#[global_allocator]
static ALLOCATOR: dlmalloc::GlobalDlmalloc = dlmalloc::GlobalDlmalloc;

struct State {
    wasi: WasiCtx,
    http: WasiHttpCtx,
    table: ResourceTable,
    limits: AggregateLimits,
    hooks: HostOnly,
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
            hooks: &mut self.hooks,
        }
    }
}

/// Outgoing HTTP, for every `wasi:http` version: the host origin, and
/// nothing else.
struct HostOnly {
    host: Option<String>,
}

type SendIo = Box<dyn Future<Output = wasmtime_wasi_http::Result<()>> + Send>;

impl WasiHttpHooks for HostOnly {
    fn send_request(
        &mut self,
        request: hyper::Request<WasiBody>,
        _options: Option<RequestOptions>,
        io: SendIo,
    ) -> Box<
        dyn Future<Output = wasmtime_wasi_http::Result<(hyper::Response<WasiBody>, SendIo)>> + Send,
    > {
        if self.host.is_none() || host_origin::origin_of(request.uri()) != self.host {
            return Box::new(async { Err(wasmtime_wasi_http::Error::HttpRequestDenied) });
        }
        Box::new(async move {
            let body_io = tokio::spawn(Box::into_pin(io));
            let response = host_origin::send(request).await?;
            let body: SendIo = Box::new(async move { body_io.await.unwrap_or(Ok(())) });
            Ok((response, body))
        })
    }
}

fn main() -> anyhow::Result<()> {
    // One thread, and one blocking worker kept for the run: the VM has a
    // fixed number of threads.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .thread_keep_alive(std::time::Duration::from_secs(86400))
        .enable_all()
        .build()?;
    runtime.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    let mut config = runtara_kvm_engine::config();
    // A deeply recursing workflow (a compiler, say) is given more stack; its
    // async stack holds that and the host's own frames above it.
    if let Ok(stack) = std::env::var("RUNTARA_KVM_WASM_STACK_BYTES") {
        let stack: usize = stack.parse()?;
        config
            .max_wasm_stack(stack)
            .async_stack_size(stack + 1024 * 1024);
    }
    let engine = Engine::new(&config)?;
    let mut linker = Linker::<State>::new(&engine);
    runtara_kvm_engine::link(&mut linker)?;
    let path = std::env::args()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("usage: runtime COMPILED"))?;
    // Only what `compile` made is loaded: the runner compiles every workflow
    // itself, and keeps what it compiled where only it writes.
    let component = unsafe { Component::deserialize_file(&engine, path)? };
    let pre = linker.instantiate_pre(&component)?;
    let succeeded = if component
        .get_export_index(None, "wasi:cli/run@0.3.0")
        .is_some()
    {
        // A WASI 0.3 command: `run` is lifted async and runs as a task.
        let pre = wasmtime_wasi::p3::bindings::CommandPre::new(pre)?;
        let mut store = store(&engine)?;
        let command = pre.instantiate_async(&mut store).await?;
        store
            .run_concurrent(async move |store| command.wasi_cli_run().call_run(store).await)
            .await??
            .is_ok()
    } else {
        let pre = wasmtime_wasi::p2::bindings::CommandPre::new(pre)?;
        let mut store = store(&engine)?;
        let command = pre.instantiate_async(&mut store).await?;
        command.wasi_cli_run().call_run(&mut store).await?.is_ok()
    };
    anyhow::ensure!(succeeded, "WASI command failed");
    Ok(())
}

/// The workflow sees its configuration, never the runtime's own settings
/// (`RUNTARA_KVM_FUEL` and the rest), which configuration cannot name.
fn app_visible(name: &str) -> bool {
    !name.starts_with("RUNTARA_KVM_")
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn store(engine: &Engine) -> anyhow::Result<Store<State>> {
    let mut wasi = WasiCtx::builder();
    wasi.inherit_stdout()
        .inherit_stderr()
        .allow_tcp(false)
        .allow_udp(false)
        .allow_ip_name_lookup(false);
    for (name, value) in std::env::vars().filter(|(name, _)| app_visible(name)) {
        wasi.env(name, value);
    }
    let size = |name, default| usize::try_from(setting(name, default));
    let limits = AggregateLimits::with_structure(
        size("RUNTARA_KVM_WASM_MEMORY_BYTES", 4 * 1024 * 1024)?,
        size("RUNTARA_KVM_INSTANCES", 32)?,
        size("RUNTARA_KVM_TABLE_ELEMENTS", 10_000)?,
        size("RUNTARA_KVM_TABLES", 16)?,
        size("RUNTARA_KVM_MEMORIES", 32)?,
    );
    let mut store = Store::new(
        engine,
        State {
            wasi: wasi.build(),
            http: WasiHttpCtx::new(),
            table: ResourceTable::new(),
            limits,
            hooks: HostOnly {
                host: host_origin::origin(),
            },
        },
    );
    // Refuelling on yield leaves the run bounded by its lifetime alone. It
    // yields every 10,000,000 units rather than every 10,000: a yield costs
    // far more in the VM than natively, and a compute-bound run spent most of
    // its time yielding; the host's tasks still run every few milliseconds.
    let refuel = std::env::var("RUNTARA_KVM_FUEL_REFUEL").as_deref() == Ok("yield");
    let fuel = if refuel {
        u64::MAX
    } else {
        setting("RUNTARA_KVM_FUEL", 200_000_000)
    };
    store.limiter(|s| &mut s.limits);
    store.set_fuel(fuel)?;
    store.fuel_async_yield_interval(Some(if refuel { 10_000_000 } else { 10_000 }))?;
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::app_visible;

    #[test]
    fn workflows_see_configuration_but_not_runtime_settings() {
        for name in ["DATABASE_URL", "RUNTARA_TOKEN", "RUNTARA_KVM"] {
            assert!(app_visible(name), "{name}");
        }
        for name in [
            "RUNTARA_KVM_FUEL",
            "RUNTARA_KVM_FUEL_REFUEL",
            "RUNTARA_KVM_HOST_ORIGIN",
            "RUNTARA_KVM_INSTANCES",
            "RUNTARA_KVM_WASM_MEMORY_BYTES",
            "RUNTARA_KVM_WASM_STACK_BYTES",
        ] {
            assert!(!app_visible(name), "{name}");
        }
    }
}
