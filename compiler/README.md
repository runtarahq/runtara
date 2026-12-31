# Runtara Compiler

Pure-Rust compiler, language frontend, and WebAssembly runtime for **Runtara Lisp** (`.rt`) workflows and pure expressions.

`runtara-compiler` lowers Runtara Lisp source into WebAssembly instructions and links them in pure Rust—with no subprocesses and no external build tools beyond Cargo—into a single self-contained WebAssembly core module paired with a prebuilt Rust runtime module. Workflows declare no built-in I/O: all external calls are embedder-declared effects, and execution can optionally be made durable and replayable via runtime plugs.

## Features

- **Single-module WebAssembly output**: Emits core Wasm functions and links them directly with a prebuilt runtime module (`runtara-rt-plain`, `runtara-rt-durable`, or a custom embedder runtime), pruning unreachable runtime functions and placing program constants in dedicated pages.
- **Embedder-defined effects and forms**: The language has no hardcoded effect names (`try` and `fail` are language primitives; namespaces such as `runtara.core` or `store` are declared by the embedder via `EffectDeclarations`). Embedders can also expand custom call options or patterns into the general kernel (`GExpr`) through `runtara_lisp_forms::Forms`.
- **Durable execution via plugs**: Runtime modules can install a `runtara_lisp_rt::Hook` implementation (such as `runtara-plug-durable`) to record step and effect outcomes and deterministically replay suspended or resumed runs over a key-value store. Records are stored under durability keys (`runtara-durable-keys`), such as `each-order~3.charge_e7`, which never need encoding.
- **Editor & analysis tooling**: `runtara-lisp-analysis` provides formatting, comment attachment, splicing, validation against effect declarations, data-flow inspection, lints, and language reference data.

## Prerequisites

The workspace pins its Rust toolchain in [`rust-toolchain.toml`](rust-toolchain.toml):

- **Rust**: `1.99.1` (edition `2024`, MSRV `1.99`)
- **Target**: `wasm32-unknown-unknown` (automatically installed by `rustup` via `rust-toolchain.toml`, or with `rustup target add wasm32-unknown-unknown`)
- **Components**: `rustfmt`, `clippy`

## Quickstart

### 1. Run a pure expression or `.rt` workflow with `runtara-lisp-run`

`runtara-lisp-run` builds the plain runtime module (`runtara-rt-plain`), compiles a Runtara Lisp expression or effect-free `.rt` workflow, and runs it in `wasmtime`:

```sh
cargo run -p runtara-lisp-run -- --help

cargo run -p runtara-lisp-run -- -e '(+ 1 (:a data))' --data '{"a": 41}'

cargo run -p runtara-lisp-run -- examples/plain/01_binary_search.rt \
  --data '{"items": [1, 3, 5, 7, 9, 11], "target": 7}'
```

### 2. Build and run the standalone embedder example

[`examples/embedder`](examples/embedder/README.md) is an independent Cargo workspace outside the root workspace that demonstrates an end-to-end embedder with a custom runtime module (`embedder-runtime-module`) and `wasmtime` host (`embedder-host`):

```sh
cd examples/embedder
cargo build --locked -p embedder-runtime-module --target wasm32-unknown-unknown --profile wasm-release
cargo run --locked -p embedder-host -- target/wasm32-unknown-unknown/wasm-release/embedder_runtime_module.wasm
```

### 3. Embed `runtara-compiler` in Rust

First build a runtime module (for example `runtara-rt-plain` or `runtara-rt-durable`) for `wasm32-unknown-unknown`:

```sh
cargo build -p runtara-rt-plain -p runtara-rt-durable \
  --target wasm32-unknown-unknown --profile wasm-release
```

Then declare the effects your host provides and call `runtara_compiler::workflow::compile`:

```rust
use runtara_compiler::workflow::compile;
use runtara_lisp::{
    EffectDeclaration, EffectDeclarations, EffectImports, EffectName, EffectSignature, ImportName,
};

let source = r#"
(ns orders.total
  (:require [store :as store]))

(defn run [data]
  (let [order (store/get-order {:id (:id data)})]
    (:total order)))
"#;

let mut effects = EffectDeclarations::new();
effects.declare(EffectDeclaration {
    name: EffectName::new("store", "get-order"),
    imports: EffectImports {
        call: ImportName::new("store", "get_order"),
        start: None,
        handed: None,
    },
    signature: EffectSignature::default(),
    positional: Vec::new(),
    kind: None,
    clock: false,
    starts_run: None,
})?;

let runtime_bytes = std::fs::read(
    "target/wasm32-unknown-unknown/wasm-release/runtara_rt_plain.wasm",
)?;
let compiled = compile(source, &effects, &runtime_bytes)?;
// compiled.module: Vec<u8> (WebAssembly core module exporting `memory`, `alloc`, and `run`)
// compiled.description: Description (steps, sites, imports, has_plug, carried, fingerprint)
```

For the full embedding contract—custom forms (`compile_with`), runtime-answered effects, handed imports, custom entrypoints (`compile_keeping`), parallel overlap, deadlines, and module ABI—see [`docs/embedding.md`](docs/embedding.md).

## Examples and Benchmarks

| What | Description | Run / Test Commands | Guide |
| --- | --- | --- | --- |
| Plain `.rt` workflows | 8 effect-free workflows (`01_binary_search.rt` – `08_greedy_fifo_allocation.rt`) with recorded inputs/outputs in `cases.json` | `cargo test -p runtara-lisp-run` | [`examples/plain/README.md`](examples/plain/README.md) |
| Standalone embedder | Separate workspace showing custom `Hook` wrapping `Durable`, runtime-answered effects, `compile_keeping`, handed imports, and `Forms` | `cargo test -p repo-checks --test example_embedder` | [`examples/embedder/README.md`](examples/embedder/README.md) |
| Pure expression benchmark | Measures compile time, module size, instantiation, and execution of compiled pure expressions | `cargo run --release -p runtara-compiler --example pure_measure` | [`crates/runtara-compiler/examples/pure_measure.rs`](crates/runtara-compiler/examples/pure_measure.rs) |
| Linker & runtime benchmark | Reproduces the linked size, pruning, `wasmtime` compile time, incremental cache, and per-operator timings | `cargo run --release -p runtara-compiler --example linking_measure` | [`docs/linking.md`](docs/linking.md) |

## Workspace Layout

Every directory under `crates/` is a workspace member:

| Crate | Role | Optional Features |
| --- | --- | --- |
| `runtara-compiler` | Compiles workflows (`workflow`) and pure expressions (`pure`) and links them with a runtime module (`link`) | — |
| `runtara-lisp` | Lexer, parser, surface AST, kernel, pure IR (`PureExprIr`), and `EffectDeclaration` / `EffectDeclarations` | `json-schema`, `utoipa` |
| `runtara-lisp-analysis` | Formatter, comment attachment, splice, validation against declarations, data flow, lints, and language reference | `json-schema`, `utoipa` |
| `runtara-lisp-forms` | General kernel (`GExpr`), workflow lowering (`lower_workflow_with`), and embedder custom form expansion (`Forms`) | — |
| `runtara-lisp-rt` | Runtime core: shared values, 105 pure operators, JSON codec, handle scopes, `Hook` trait, tables, and Wasm ABI exports | — |
| `runtara-rt-plain` | Prebuilt `wasm32-unknown-unknown` runtime module with no plug and zero imports (`publish = false`) | — |
| `runtara-durable-keys` | Durability keys: the key grammar, record kinds, keys built from a place and the tables, parsing, prefix ranges, and the step ID rule. No dependencies | — |
| `runtara-plug-durable` | Durable `Hook` (`Durable`) recording and replaying step and effect outcomes over a store, under durability keys | — |
| `runtara-rt-durable` | Prebuilt `wasm32-unknown-unknown` runtime module embedding `runtara-plug-durable` (`durable.get`, `durable.put`) (`publish = false`) | — |
| `runtara-lisp-run` | CLI runner compiling pure expressions or `.rt` workflows against `runtara-rt-plain` in `wasmtime` (`publish = false`) | — |
| `runtara-test-host` | Fake `wasmtime` host with scripted effects, a clock, and an in-memory store for workflow tests | — |
| `repo-checks` | Mechanical checks for copyright/SPDX headers, workspace inheritance, toolchain pin, and `examples/embedder` (`publish = false`) | — |

## Documentation

- [`docs/embedding.md`](docs/embedding.md) — Embedder interface, effect declarations, custom forms, module ABI, plugs, and `Description` layout
- [`docs/linking.md`](docs/linking.md) — Pure-Rust linker architecture, pruning, constant placement, and measured baselines
- [`examples/plain/README.md`](examples/plain/README.md) — Index and runnable commands for all 8 plain `.rt` workflows
- [`examples/embedder/README.md`](examples/embedder/README.md) — Walkthrough of the standalone embedder workspace
- [`AGENTS.md`](AGENTS.md) — Repository guide, invariants, and contributor rules

## Development Checks and Conventions

CI and contributors run all four commands from the repository root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

`crates/repo-checks` enforces repository conventions during `cargo test --workspace`:

- **License & headers**: Licensed under [`AGPL-3.0-or-later`](LICENSE). Every `.rs` file starts with the two-line copyright and `SPDX-License-Identifier: AGPL-3.0-or-later` header.
- **Workspace inheritance**: Every crate under `crates/` inherits `edition` (`2024`), `rust-version`, `version`, and `license` from the root [`Cargo.toml`](Cargo.toml).
- **Toolchain consistency**: [`rust-toolchain.toml`](rust-toolchain.toml) pins an exact Rust release (`1.99.1`) matching `rust-version` (`1.99`) and includes the `wasm32-unknown-unknown` target.

## License

Licensed under the GNU Affero General Public License v3.0 or later ([`LICENSE`](LICENSE)).
