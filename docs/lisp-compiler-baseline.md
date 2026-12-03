# Baseline: workflows as they are compiled and run today

Figures for workflows written in Runtara Lisp, compiled by the direct
emitter and run by the embedded host. They are what the Runtara Lisp
compiler (`runtarahq/runtara-compiler`) is compared with: without them
nothing says what is small or fast enough.

Measured on 2026-12-01 at `955cf057`, on one machine (macOS, aarch64),
release build, wasmtime 50, four workers, no disk cache, an in-memory
runtime host: no database, network or queue. The stdlib is linked, not
fused, so its code is not in the artifact.

```sh
RUNTARA_AGENT_COMPONENTS_DIR=target/agent-components cargo test --release \
  -p runtara-workflows --features direct-wasm-integration-tests \
  --test direct_wasm_execute lisp_performance_baseline -- --ignored --nocapture
```

The test is `crates/runtara-workflows/tests/lisp_baseline/mod.rs`. It prints
one line of JSON, `LISP_BASELINE_JSON=`, with every sample's spread.

| Case | Steps | Artifact | gzip | Compiled by wasmtime | Source to wasm | wasmtime compile | A run (p50) | Checkpoints |
|---|---|---|---|---|---|---|---|---|
| `pure_only` | 0 | 1,444 KB | 416 KB | 3,683 KB | 41.7 ms | 72.2 ms | 303 µs | 0 |
| `chain_1` | 1 | 1,445 KB | 416 KB | 3,684 KB | 41.6 ms | 70.3 ms | 323 µs | 0 |
| `chain_1_durable` | 1 | 1,446 KB | 416 KB | 3,684 KB | 41.8 ms | 73.4 ms | 427 µs | 1 |
| `chain_10` | 10 | 1,453 KB | 417 KB | 3,684 KB | 42.0 ms | 72.4 ms | 596 µs | 0 |
| `chain_100` | 100 | 1,529 KB | 420 KB | 3,812 KB | 44.2 ms | 73.2 ms | 12,247 µs | 0 |
| `chain_100_durable` | 100 | 1,626 KB | 422 KB | 4,005 KB | 46.9 ms | 131.4 ms | 24,756 µs | 100 |
| `split_100` | 100 | 1,450 KB | 417 KB | 3,684 KB | 42.2 ms | 71.9 ms | 17,653 µs | 0 |
| `pure_reduce_10000` | 0 | 1,445 KB | 416 KB | 3,683 KB | 42.3 ms | 73.6 ms | 8,703 µs | 0 |
| `payload_1mib` | 0 | 1,444 KB | 416 KB | 3,683 KB | 42.1 ms | 72.5 ms | 6,683 µs | 0 |

What the cases are:

- `chain_n`: `n` recorded random values (`wf/rand`), one step each, bound in
  sequence. `durable` checkpoints each.
- `split_100`: a mapping form over 100 items, one step each.
- `pure_reduce_10000`: no step. A `reduce` and a `filter` over 10,000
  numbers, evaluated where expressions are evaluated today: by the walker
  inside the guest.
- `payload_1mib`: a 1 MiB string in, the same string out.

What they say:

- **A step costs about 30 µs in a chain of 10 and about 120 µs in a chain of
  100**: the cost of a step grows with the number of steps before it. A
  checkpoint adds about 125 µs to a step.
- **An empty run costs about 300 µs**, which is instantiation and the entry.
- **The artifact is 1.4 MB whatever the workflow**, and wasmtime takes about
  72 ms to compile it. 100 steps add 85 KB.

Not measured: a run against the database, the fused stdlib, an agent call,
and any other machine.

## The same cases, compiled to a module

The same test then compiles each case with the Runtara Lisp compiler
(`runtara_workflows::lisp_module`) and runs it with the module host
(`runtara_component_host::lisp_module`). It prints `LISP_MODULE_JSON=`.
Measured in the same run as a second set of the figures above, which came
out within a few percent of the first.

| Case | Steps | Artifact | gzip | Compiled by wasmtime | Source to wasm | wasmtime compile | A run (p50) | Checkpoints | Guest memory |
|---|---|---|---|---|---|---|---|---|---|
| `pure_only` | 0 | 722 KB | 248 KB | 1,538 KB | 9.8 ms | 27.5 ms | 52 µs | 0 | 1.5 MB |
| `chain_1` | 1 | 752 KB | 259 KB | 1,604 KB | 9.7 ms | 29.4 ms | 70 µs | 2 | 1.5 MB |
| `chain_10` | 10 | 755 KB | 260 KB | 1,620 KB | 9.9 ms | 28.7 ms | 144 µs | 20 | 1.5 MB |
| `chain_100` | 100 | 789 KB | 264 KB | 1,668 KB | 10.5 ms | 35.3 ms | 913 µs | 200 | 1.6 MB |
| `split_100` | 100 | 761 KB | 263 KB | 1,637 KB | 9.6 ms | 28.6 ms | 893 µs | 201 | 1.5 MB |
| `pure_reduce_10000` | 0 | 747 KB | 257 KB | 1,604 KB | 9.7 ms | 26.3 ms | 9,165 µs | 0 | 3.5 MB |
| `payload_1mib` | 0 | 722 KB | 248 KB | 1,538 KB | 9.2 ms | 26.9 ms | 1,564 µs | 0 | 12 MB |

Guest memory for today's path, for comparison: 4.2 MB for a small run,
5.8 MB for `chain_100_durable`, 17 MB for `payload_1mib`.

Read side by side:

- **The module is half the artifact, and it holds its runtime.** Today's
  1,444 KB leaves the stdlib out; the module's 722 KB is the whole program.
- **A run of 100 recorded steps takes 0.9 ms, against 24.8 ms.** A step
  costs about 9 µs and does not get dearer as the workflow gets longer.
- **Every run is durable there, and writes two checkpoints a step**: one
  for the effect and one for the step around it. One would do.
- **Pure work is no faster**: 9.2 ms against 8.7 ms for the `reduce`. The
  runtime module is built at `opt-level = 3` (`[profile.lisp-module]`).
- **An empty run costs 52 µs**, against 308 µs.

The runtime host in both is in memory, so a checkpoint costs nothing to
write. Against a database the second checkpoint of a step is a second
round trip, which these figures do not show.
