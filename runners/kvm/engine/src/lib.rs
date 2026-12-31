//! What `compile` and the guest runtime (`runtime.elf`) must agree on, kept
//! in one place so they cannot drift: Wasmtime's configuration (a compiled
//! workflow loads only in an engine configured as the one that compiled it),
//! the host interfaces a workflow may import, and the store's limits.
//!
//! Derived from Fenders (Apache-2.0; see NOTICE): the configuration of
//! `fenders-component` and `runtime/guest`, and `fenders-runtime-limits`.
use wasmtime::component::Linker;
use wasmtime::{Config, Error, ResourceLimiter, Result, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::WasiView;
use wasmtime_wasi_http::WasiHttpView;

/// The target `compile` makes code for, and the guest runtime is built for.
pub const TARGET: &str = "x86_64-unknown-linux-musl";

/// The largest component `compile` reads.
pub const MAX_COMPONENT_BYTES: usize = 128 * 1024 * 1024;

/// The engine's configuration, the same for the compiler and the runtime.
/// The VM has no signal handling and no virtual memory to spare: no traps
/// from signals, no reservations or guard pages, no copy-on-write images.
/// Fuel bounds a run that does not yield.
pub fn config() -> Config {
    let mut config = Config::new();
    config
        .wasm_component_model_async(true)
        .signals_based_traps(false)
        .memory_reservation(0)
        .memory_guard_size(0)
        .memory_reservation_for_growth(0)
        .memory_init_cow(false)
        .consume_fuel(true);
    config
}

/// The host interfaces a workflow may import: WASI 0.2 and 0.3, with
/// `wasi:http`. `compile` refuses a component that imports anything else.
pub fn link<T>(linker: &mut Linker<T>) -> Result<()>
where
    T: WasiView + WasiHttpView + 'static,
{
    wasmtime_wasi::p2::add_to_linker_async(linker)?;
    wasmtime_wasi_http::p2::add_only_http_to_linker_async(linker)?;
    wasmtime_wasi::p3::add_to_linker(linker)?;
    wasmtime_wasi_http::p3::add_to_linker(linker)?;
    Ok(())
}

/// The interfaces a command exports its `run` from.
pub const RUN_EXPORTS: [&str; 2] = ["wasi:cli/run@0.2.6", "wasi:cli/run@0.3.0"];

/// Aggregate linear-memory admission for one Store: every memory the
/// workflow makes shares one budget, released only when the Store is
/// dropped. Shared memories must stay disabled: Wasmtime does not call a
/// limiter for them, so this engine does not enable threads.
pub struct AggregateLimits {
    limit: usize,
    charged: usize,
    pending: usize,
    structural: StoreLimits,
}

impl AggregateLimits {
    pub fn new(memory_bytes: usize) -> Self {
        Self::with_structure(memory_bytes, 32, 10_000, 16, 32)
    }

    /// The same admission with a launch's own instance, table-element, table
    /// and memory limits.
    pub fn with_structure(
        memory_bytes: usize,
        instances: usize,
        table_elements: usize,
        tables: usize,
        memories: usize,
    ) -> Self {
        Self {
            limit: memory_bytes,
            charged: 0,
            pending: 0,
            structural: StoreLimitsBuilder::new()
                .instances(instances)
                .memories(memories)
                .tables(tables)
                .table_elements(table_elements)
                .build(),
        }
    }

    /// Admitted bytes, conservatively including allocations from a failed
    /// instantiation without a matching failure callback.
    pub fn charged_bytes(&self) -> usize {
        self.charged
    }
}

impl ResourceLimiter for AggregateLimits {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool> {
        // Calls are synchronous and exclusive. A later growth means the
        // previous one did not call memory_grow_failed: that one stands.
        self.pending = 0;
        if current > self.charged || !self.structural.memory_growing(current, desired, maximum)? {
            return Ok(false);
        }
        let Some(delta) = desired.checked_sub(current) else {
            return Ok(false);
        };
        let Some(total) = self.charged.checked_add(delta).filter(|n| *n <= self.limit) else {
            return Ok(false);
        };
        self.charged = total;
        self.pending = delta;
        Ok(true)
    }

    fn memory_grow_failed(&mut self, error: Error) -> Result<()> {
        // Refund only this growth's bytes, never earlier memories'.
        self.charged -= self.pending;
        self.pending = 0;
        self.structural.memory_grow_failed(error)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool> {
        self.structural.table_growing(current, desired, maximum)
    }

    fn table_grow_failed(&mut self, error: Error) -> Result<()> {
        self.structural.table_grow_failed(error)
    }

    fn instances(&self) -> usize {
        self.structural.instances()
    }

    fn tables(&self) -> usize {
        self.structural.tables()
    }

    fn memories(&self) -> usize {
        self.structural.memories()
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
