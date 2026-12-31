# What a resume costs

A suspended workflow resumes in a new instance. Replayed, it runs the
program from the start, and the durable plug answers each step and effect
it has a record of from the store, so nothing is called twice. A step that
ended is skipped in one `get`, whatever it did. A loop whose step has not
ended is not: every pass it has made runs again, and each step in a pass
costs a `get`. A loop that suspends on every pass (an agent taking one
message at a time, a poll) then pays for its whole history on every
resume, and for the square of it over the run.

Resumed under Option 2 Event Horizon (`docs/restore-plan.md`,
`docs/event-horizon.md`), each open branch restores directly from its own
pair (`_c`, `x_c`, `each~i_c`) at any nesting depth via O(1) `br_table`
dispatch, and replays only what was recorded after its pair (bounded
further by periodic `Hook::checkpoint` captures if enabled). Replay from
`pc = 0` remains the fallback whenever a branch's pair is missing, wrong
build, malformed, or stale.

## Measuring

```sh
cargo run --release -p runtara-compiler --example replay_measure
REPLAY_ONLY=1 cargo run --release -p runtara-compiler --example replay_measure
cargo run --release -p runtara-compiler --example waves_measure
```

For each `N`, one run records `N` passes of a loop and suspends at the
next; the resume over that store is then timed. With `REPLAY_ONLY=1`,
all `*_c` pair keys are stripped from the store before resuming so every
branch replays from `pc = 0`. The store is an in-memory map: against a
real store, add the `get`s times its round-trip latency.

## Baseline (2026-12-18)

One machine: AMD Ryzen 7 7840HS, Linux, wasmtime with Cranelift, release
build. Medians.

One effect a pass:

| N | Resume | Per recorded pass | `get`s | `put`s |
|---:|---:|---:|---:|---:|
| 0 | 0.08 ms | - | 5 | 2 |
| 1,000 | 3.18 ms | 3.18 µs | 1,005 | 2 |
| 10,000 | 33.5 ms | 3.35 µs | 10,005 | 2 |
| 25,000 | 87.2 ms | 3.49 µs | 25,005 | 2 |
| 40,000 | 140 ms | 3.50 µs | 40,005 | 2 |

Three effects a pass:

| N | Resume | Per recorded pass | `get`s | `put`s |
|---:|---:|---:|---:|---:|
| 0 | 0.11 ms | - | 11 | 6 |
| 1,000 | 8.82 ms | 8.82 µs | 3,011 | 6 |
| 10,000 | 92.4 ms | 9.24 µs | 30,011 | 6 |
| 25,000 | 214 ms | 8.56 µs | 75,011 | 6 |
| 40,000 | 370 ms | 9.26 µs | 120,011 | 6 |

A run that suspends on every pass, all its resumes added up:

| Passes | One effect a pass | Three effects a pass |
|---:|---:|---:|
| 1,000 | 1.6 s | 4.4 s |
| 10,000 | 172 s | 452 s |
| 40,000 | 46 min | 1.98 h |

- A resume costs a fixed amount per recorded pass, about 3.5 µs and one
  `get` for each step in it, so it grows linearly with the history and the
  run's total grows with its square.
- What a resume writes does not grow: the new pass's records only.
- Against a store with a 0.2 ms round trip, the `get`s alone make a resume
  at 40,000 passes of one effect take about 8 s.

## Option 2 Event Horizon (2026-12-21)

Apple Silicon, macOS, wasmtime with Cranelift, release build. Every
branch restores via `br_table` from its kind-`c` pair (`_c`, `x_c`,
`each~i_c`); `REPLAY_ONLY=1` strips all `*_c` pairs for comparison.

### Linked Wasm sizes

| Workload | Plain | Durable |
|---|---:|---:|
| one effect a pass | 710,523 B (710.5 KB) | 781,135 B (781.1 KB) |
| three effects a pass | 711,946 B (711.9 KB) | 783,857 B (783.9 KB) |
| two branches a pass, in waves | 729,323 B (729.3 KB) | 792,270 B (792.3 KB) |
| one long branch, in waves | 730,003 B (730.0 KB) | 792,984 B (793.0 KB) |
| nested (`future` -> `loop` -> inner `future`s) | 731,912 B (731.9 KB) | 795,014 B (795.0 KB) |
| `waves_measure` (2 branches, `waves=true`) | 731,661 B (731.7 KB) | 795,129 B (795.1 KB) |

### Sequential loops

One effect a pass:

| N | Restored | `get`s | `put`s | Memory | Replayed (`REPLAY_ONLY`) | `get`s |
|---:|---:|---:|---:|---:|---:|---:|
| 0 | 0.03 ms | 6 | 3 | 1.50 MB | 0.03 ms | 6 |
| 1,000 | 0.03 ms | 6 | 3 | 1.50 MB | 2.56 ms | 1,006 |
| 10,000 | 0.03 ms | 6 | 3 | 1.50 MB | 25.92 ms | 10,006 |
| 25,000 | 0.04 ms | 6 | 3 | 1.50 MB | 65.32 ms | 25,006 |
| 40,000 | 0.05 ms | 6 | 3 | 1.50 MB | 102.61 ms | 40,006 |

Three effects a pass:

| N | Restored | `get`s | `put`s | Memory | Replayed (`REPLAY_ONLY`) | `get`s |
|---:|---:|---:|---:|---:|---:|---:|
| 0 | 0.06 ms | 10 | 7 | 1.50 MB | 0.06 ms | 12 |
| 1,000 | 0.06 ms | 10 | 7 | 1.50 MB | 6.31 ms | 3,012 |
| 10,000 | 0.08 ms | 10 | 7 | 1.50 MB | 63.06 ms | 30,012 |
| 25,000 | 0.10 ms | 10 | 7 | 1.50 MB | 162.08 ms | 75,012 |
| 40,000 | 0.09 ms | 10 | 7 | 1.50 MB | 255.59 ms | 120,012 |

### Parallel and nested branches, in waves

- **Two branches a pass, in waves**: a lookup and the wait as futures on
  each pass of an outer loop.
- **One long branch, in waves**: a future that is the loop waiting on
  every pass, beside one that looked an order up once.
- **Nested branches, in waves (`NESTED`)**: an outer future running a
  loop whose passes each spawn two inner futures. Before Event Horizon,
  resuming inside a branch inside a branch replayed the outer branch
  from its start (`O(N)` records); with branch pairs, every depth
  restores in constant `get`s and `1.50 MB` flat memory, and fork-scoped
  wave cleanup (`rt_ahead_fork_enter` / `rt_ahead_clear`) keeps even a
  full `REPLAY_ONLY` run at `1.50 MB` flat memory across 40,000 passes.

Two branches a pass, in waves:

| N | Restored | `get`s | Memory | Replayed (`REPLAY_ONLY`) | `get`s |
|---:|---:|---:|---:|---:|---:|
| 0 | 0.11 ms | 13 | 1.50 MB | 0.09 ms | 13 |
| 1,000 | 0.10 ms | 13 | 1.50 MB | 17.15 ms | 4,013 |
| 10,000 | 0.12 ms | 13 | 1.50 MB | 173.28 ms | 40,013 |
| 25,000 | 0.13 ms | 13 | 1.50 MB | 435.56 ms | 100,013 |
| 40,000 | 0.12 ms | 13 | 1.50 MB | 698.02 ms | 160,013 |

One long branch, in waves:

| N | Restored | `get`s | Memory | Replayed (`REPLAY_ONLY`) | `get`s | Memory |
|---:|---:|---:|---:|---:|---:|---:|
| 0 | 0.08 ms | 8 | 1.50 MB | 0.06 ms | 9 | 1.50 MB |
| 1,000 | 0.07 ms | 8 | 1.50 MB | 4.25 ms | 1,009 | 1.69 MB |
| 10,000 | 0.07 ms | 8 | 1.50 MB | 43.01 ms | 10,009 | 2.81 MB |
| 25,000 | 0.12 ms | 8 | 1.50 MB | 106.79 ms | 25,009 | 4.00 MB |
| 40,000 | 0.08 ms | 8 | 1.50 MB | 173.43 ms | 40,009 | 6.38 MB |

Nested branches, in waves (`NESTED`):

| N | Restored | `get`s | Memory | Replayed (`REPLAY_ONLY`) | `get`s | Memory |
|---:|---:|---:|---:|---:|---:|---:|
| 0 | 0.18 ms | 18 | 1.50 MB | 0.14 ms | 17 | 1.50 MB |
| 1,000 | 0.17 ms | 18 | 1.50 MB | 29.60 ms | 8,017 | 1.50 MB |
| 10,000 | 0.20 ms | 18 | 1.50 MB | 297.00 ms | 80,017 | 1.50 MB |
| 25,000 | 0.25 ms | 18 | 1.50 MB | 748.23 ms | 200,017 | 1.50 MB |
| 40,000 | 0.23 ms | 18 | 1.50 MB | 1,240.95 ms | 320,017 | 1.50 MB |

Cumulative time for a run suspending on every pass up to 40,000 passes:

| Passes | One effect | Three effects | Two branches | One long branch | Nested branches |
|---:|---:|---:|---:|---:|---:|
| 1,000 (restored) | 0.0 s | 0.1 s | 0.1 s | 0.1 s | 0.2 s |
| 10,000 (restored) | 0.3 s | 0.7 s | 1.1 s | 0.7 s | 1.8 s |
| 40,000 (restored) | 1.5 s | 3.3 s | 4.8 s | 3.7 s | 8.8 s |
| 40,000 (`REPLAY_ONLY`) | 2,073 s (34.5 min) | 5,135 s (1.43 h) | 13,930 s (3.87 h) | 3,441 s (57 min) | 24,248 s (6.74 h) |

- Every workload restores in `1.50 MB` linear memory and constant `get`s
  (`6`, `10`, `13`, `8`, `18`) all the way to `N = 40,000`.
- On `NESTED` at `N = 40,000`, a restored resume takes `18` `get`s in
  `~0.20 ms` (`0.23 ms` median) and `1.50 MB`, compared to `320,017`
  `get`s and `1,240.95 ms` replayed (`1.50 MB` linear memory thanks to
  fork-scoped wave cleanup).

### Periodic checkpoints (100,000 calls, `checkpoint_every=1000`)

`Hook::checkpoint()` lets a plug bound tail replay on long non-suspending
runs (`Durable::with_checkpoint_every` / `"checkpoint_every=1000"`).
Checking `rt_checkpoint` adds `< 1%` overhead (`-0.13%` within
run-to-run variance) and keeps linear memory flat at `1.50 MB`:

| Mode | Live run | Linear memory | `put`s |
|---|---:|---:|---:|
| Baseline (no periodic checkpoint) | 781.03 ms | 1.50 MB | 200,001 |
| Checkpointed (`checkpoint_every=1000`) | 780.03 ms | 1.50 MB | 200,101 |

Crash recovery from the 100k-call run:

| Crash point | Resume mode | Resume | `get`s | `put`s | Linear memory |
|---|---|---:|---:|---:|---:|
| 90% (call 90,000) | to frontier | 0.08 ms | 4 | 1 | 1.50 MB |
| 90% (call 90,000) | to completion (100k) | 76.94 ms | 20,002 | 20,011 | 1.50 MB |
| Worst-case mid-interval (call 89,999) | to frontier | 2.50 ms | 1,003 | 1 | 1.50 MB |
| Worst-case mid-interval (call 89,999) | to completion (100k) | 82.63 ms | 21,003 | 20,013 | 1.50 MB |

### Wave lookahead (`waves_measure`)

Two branches of `k` dependent calls (`svc/a`, `svc/b`) with no plug,
plus `LONG_BRANCH` at `N = 40,000` under `Durable`. With `started_by_ticket`
O(1) lookups and early single-branch wave exit (`MAX_WAVE_TICKETS = 512`,
`CONSECUTIVE_SINGLE_BRANCH_LIMIT = 2`):

| k | Way | Run | Per call | Waves |
|---:|---|---:|---:|---:|
| 100 | calls in turn | 0.75 ms | 3.77 µs | 0 |
| 100 | calls started, in waves | 1.83 ms | 9.13 µs | 100 |
| 500 | calls in turn | 3.47 ms | 3.47 µs | 0 |
| 500 | calls started, in waves | 6.14 ms | 6.14 µs | 255 |
| 1,000 | calls in turn | 6.85 ms | 3.42 µs | 0 |
| 1,000 | calls started, in waves | 9.43 ms | 4.72 µs | 255 |
| 5,000 | calls in turn | 34.43 ms | 3.44 µs | 0 |
| 5,000 | calls started, in waves | 36.64 ms | 3.66 µs | 255 |
| 10,000 | calls in turn | 69.82 ms | 3.49 µs | 0 |
| 10,000 | calls started, in waves | 70.29 ms | 3.51 µs | 255 |

`LONG_BRANCH` at `N = 40,000` (live run to suspension, `Durable`):

| Mode | Time | Linear memory | Waves | Store records |
|---|---:|---:|---:|---:|
| `durable, waves=false` | 275.72 ms | 1.50 MB | 0 | 80,005 |
| `durable, waves=true` | 276.65 ms | 1.50 MB | 2 | 80,005 |
