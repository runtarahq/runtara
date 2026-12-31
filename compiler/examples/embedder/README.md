# Standalone Embedder Example

A complete, standalone Cargo workspace demonstrating how an external application embeds `runtara-compiler` with a custom WebAssembly runtime module, custom durable plug, custom forms, and a `wasmtime` host.

Because `examples/embedder` is intentionally outside the repository's root Cargo workspace and carries its own [`Cargo.toml`](Cargo.toml) and [`Cargo.lock`](Cargo.lock), Cargo commands targeting it must be run from `examples/embedder`.

## Workspace Members

- [`embedder-runtime-module`](runtime-module/src/lib.rs): Compiled to `wasm32-unknown-unknown` (`cdylib`). Re-exports `runtara_lisp_rt::abi`, installs a custom plug, provides a custom workflow entrypoint (`start`), and answers selected effects directly inside the module.
- [`embedder-host`](host/src/main.rs): Native host binary that declares effects, registers a custom form expander, compiles a `shop.quote` Runtara Lisp workflow against the built runtime module via `compile_keeping`, satisfies host imports, and runs the compiled module twice over one store to demonstrate durable replay.

## Integration Patterns Demonstrated

1. **Custom plug wrapping `Durable` (`StepEvents`)**: `embedder-runtime-module` implements `runtara_lisp_rt::hook::Hook` over `runtara_plug_durable::Durable<HostStore>` and installs it via `rt_plug_install`. It imports `store.get` and `store.put` for durable persistence (both step/effect outcomes and kind-`c` branch pairs via `put_pair`/`get_pair`/`checkpoint`) and `events.emit` to stream step lifecycle events (`entered`, `started`, `finished`, `replayed`) using `runtara_lisp_rt::tables::group`.
2. **Runtime-answered effect (`ids/next`)**: Declared with import `ids.next` in `EffectDeclarations` and exported directly by `embedder-runtime-module` (`#[unsafe(export_name = "ids.next")]`). The linker binds the call inside the module without creating a host import, while the durable plug still records and replays its value.
3. **Custom entrypoint kept across linking (`start`)**: `embedder-runtime-module` exports `start`, which emits an `entered` event and delegates to `runtara.run` (linked to the workflow's `run`). The host compiles with `runtara_compiler::workflow::compile_keeping(..., &["start"])` and invokes `start`.
4. **Handed host imports (`freight/road`, `freight/air`)**: Both effects are answered by a single runtime export (`freight.quote`), while each `EffectDeclaration` sets `HandedImport` (`carrier.road`, `carrier.air` with signature `(i32) -> i32`). The linker supplies `freight.quote` with each host import's function-table index.
5. **Custom form expansion (`Fallback`)**: `embedder-host` implements `runtara_lisp_forms::Forms`, expanding `{:fallback (fn [err] ...)}` on an effect call (such as `shop/stock`) into a `GExpr::Group` with a `Handler` so failing calls fall back cleanly.

## Building and Running

From `examples/embedder`, build the runtime module for `wasm32-unknown-unknown` and run the host against it:

```sh
cd examples/embedder
cargo build --locked -p embedder-runtime-module --target wasm32-unknown-unknown --profile wasm-release
cargo run --locked -p embedder-host -- target/wasm32-unknown-unknown/wasm-release/embedder_runtime_module.wasm
```

On the first run, the host executes `shop/price`, `runtara.core/log`, and `shop/stock` (recovering via `Fallback`), and receives `ids/next` and `freight/*` from the linked runtime module. On the second run over the same store, the durable plug replays all steps with zero effect calls and prints `ok`.

## Testing

`examples/embedder` itself contains no unit tests (`cargo test` inside `examples/embedder` runs 0 tests). Instead, the repository test suite verifies the standalone workspace end to end from the repository root:

```sh
cargo test -p repo-checks --test example_embedder
```

See [`docs/embedding.md`](../../docs/embedding.md) and [`docs/linking.md`](../../docs/linking.md) for the full embedding and linking reference.
