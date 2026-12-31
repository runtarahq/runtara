# Linking: the runtime module and emitted code as one module

Architecture of the pure-Rust linker and measured baseline (2026-12-03).

## The question and the answer

Can one prebuilt runtime module and the functions the compiler emits become
one wasm core module, in pure Rust, at acceptable cost?

**Yes.** The linker is `crates/runtara-compiler/src/link.rs`, about 1,045
lines over `wasmparser` and `wasm-encoder`, with no subprocess. A linked
pruned program is 603 to 815 KB, links in 5 to 7 ms, and wasmtime compiles
it in 25 to 31 ms on all threads of the test machine, or 141 to 238 ms on
one. The compiler uses this single-module design directly rather than a
separately linked component.

## The method

A runtime module is one that Rust built: the runtime, perhaps a plug, and
the exports of `runtara_lisp_rt::abi`. The linker takes it apart and writes
it again, changed in five ways (plus joining with the runtime module where
an embedder's runtime answers effects, provides an entry, or calls
functions it was not built with: see "Joining the two halves").

1. **Imports are added.** The program's imports go after the runtime's own
   and ahead of every function the module defines. That moves the index of
   every defined function, so every function body is read and written again
   with its calls renumbered. `wasm-encoder`'s `Reencode` does the reading
   and writing; the linker supplies the new index for each function.
2. **Unreached functions are left out.** See "Pruning".
3. **The program's functions are appended** after the runtime's.
4. **The program's constants are added** as one data segment. See "Where
   constants live".
5. **The exports are replaced.** The linked module exports the memory and
   what the program exports. The runtime's `rt_*` exports are for the
   program, not for the embedder, and are dropped; that is also what lets a
   function be left out.

Custom sections are dropped, the name section among them, since its indices
would be wrong. The plain runtime module is built stripped and has none.

### How emitted code names a function

The compiler does not know final indices when it emits, because they depend
on what linking keeps. It asks `Program` for an index and uses that in its
`call` instructions:

- `Program::import(module, name, signature)`: a function the linked module
  imports;
- `Program::runtime("rt_op_add")`: a function the runtime module exports;
- `Program::declare(signature)`: one of the program's own, given a body
  later with `define`, so functions can call one another.

The three kinds are numbered in ranges that cannot meet. Linking reads each
emitted body back and puts the final index in place of each. Reading emitted
code back costs little: it is small beside the runtime.

### What the linker needs of a runtime module

It refuses a module that does not have these:

- exactly one memory, 32-bit;
- imports that are all functions;
- element segments that list function indices (not expressions);
- for a program that hands a function through the table: exactly one table,
  of functions, that starts empty of expressions.

A module Rust builds for `wasm32-unknown-unknown` has them.

### Joining the two halves

Each half can ask the embedder for a function: the program imports its
effects, and a runtime module imports what its plug needs. Either can be
given by the other half instead, and then nothing is imported.

- **A program import the runtime module answers.** `Program::answered(module,
  name, signature)` gives the runtime module's export named `module.name`
  when there is one, to call as any runtime export; when there is none the
  compiler imports the function. The compiler asks for every import it would
  make.
- **A runtime import the program answers.** A function the runtime module
  imports from the module `runtara` is the function the program exports
  under the import's name. The import is left out of the linked module, and
  every function index after it moves down, which the re-encoding already
  handles.
- **A runtime export kept.** `Program::keep(name)` has the linked module
  export the runtime module's function `name`, and makes it a root of
  pruning beside what the program reaches.

- **A program import in the runtime's table.** `Program::handed(module, name,
  signature)` imports a function and gives its index in the runtime module's
  function table: a number, known before linking, that emitted code passes
  to a runtime function, which calls the import through the table. The
  places are past the runtime module's own, in the order asked: the table's
  size grows by their number, and one element segment more fills them. What
  the table held it holds where it held it, so the runtime's own function
  pointers are unchanged. A function handed again has the place it had.

`Program::import` gives one import for one module and name, however often it
is asked; asked with two signatures, linking fails.

The first two joins check that the function has the parameters and results it is
called with, and linking fails when it has not. A handed function's
signature is the embedder's word: a runtime function that calls it as
another traps at the call, as `call_indirect` checks the type. The tests are
`crates/runtara-compiler/tests/joining.rs`, over a runtime module written by
hand, and `examples/embedder`, over a real one.

Custom sections are still dropped. An embedder that makes a component of the
linked module embeds the component's type itself, after linking.

## Pruning

A runtime function is kept if the program can reach it: from the exports the
program asked for, those it asked to keep, the start function, and any function
referenced in global initializers, following every `call`, `return_call`, and
`ref.func`.

A call through the table (`call_indirect` or `return_call_indirect`) is pruned
by structural signature: only table entries whose function signature matches a
reached `call_indirect` type are retained, together with what they reach. A
table entry for a function that was left out is replaced in the element segment
by a single trap stub (`unreachable`) so the table's layout stays unchanged.
Unused function types are compacted and deduplicated in the Type section.

- The full plain runtime module (`time` feature enabled) has 2,753 functions;
  342 are in its table.
- A program of one operator keeps 1,273 functions (206 KB of runtime code).
- Building `runtara-rt-plain` or `runtara-rt-durable` with
  `--no-default-features` omits `runtara.time` and its bundled time-zone
  database (cutting the unpruned plain runtime from 979 KB to ~445 KB);
  `workflow::compile_selecting` picks the core runtime automatically for
  workflows that call no `runtara.time` operator.

The static data inside a chosen runtime module cannot be pruned per function:
nothing says which function reads which bytes.

One change to the runtime came out of this. Its exports previously passed each
operator's function to a shared helper as a pointer, which put all 105
operators in the table and forced pruning to keep nearly the entire module.
The helper is now generic and inlined, so each export calls its operator
directly.

## Where constants live

**In pages added to the memory, just past the runtime's own.**

The runtime module's memory starts at 22 pages: its stack, then its data.
Rust's allocator on this target gets memory only by growing the memory, so
everything it hands out is past whatever the memory's size was at the start.
The linker raises the starting size by the pages the program's constants
need and places them at the old end: address 1,441,792 for this runtime.

- The address is known before the compiler emits
  (`Runtime::constants_base`), so emitted code holds plain addresses.
- `Program::constant(bytes)` deduplicates identical byte slices and coalesces
  adjacent constants into active data segments: no code runs to set them up.
- `Program::scratch(len)` reserves 8-byte-aligned address space without writing
  zero bytes to the data section, relying on wasm linear memory being
  zero-initialized.
- One scratch area for arguments is enough for straight-line code: the
  arguments are evaluated into locals first and written just before the
  call, and the runtime does not call back into emitted code.

That the allocator never uses memory below the starting size is the
assumption this rests on. It was tested, not read from the allocator's
source: a linked program allocates 20 MB after start and its constants are
unchanged (`constants_are_not_overwritten_as_the_heap_grows`).

The alternative, asking the runtime for memory at start and copying
constants in, makes every constant's address a run-time value. It is not
needed while the assumption holds.

## The numbers

Machine: Apple M3 Max, 16 cores, macOS 27.2.1 (build 26B131). Rust 1.99.1,
wasmtime 50.0.3. The runtime module is `runtara-rt-plain` built with the
`wasm-release` profile. Reproduce with:

    cargo run --release -p runtara-compiler --example linking_measure

Times are medians of 5 to 15 runs on the machine above.

### The runtime module

| | |
|---|---|
| Size | 965 KB |
| Functions | 2,774, of which 338 are in the table |
| Code | 520 KB |
| Data | 379 KB |
| Memory at start | 22 pages |

### Size and link time

The programs are emitted by hand (`crates/runtara-compiler/tests/common/mod.rs`),
matching the shape of compiler-emitted code. "Compiled" is the size of
wasmtime's serialised module.

| Program | Functions kept | Runtime code | Module, pruned | Module, not pruned | Compiled, pruned | Link time |
|---|---|---|---|---|---|---|
| one operator: `(+ 20 22)` | 1,428 of 2,774 | 221 KB | 603 KB | 903 KB | 1,283 KB | 5.0 ms |
| a loop: count to n | 1,447 of 2,774 | 223 KB | 605 KB | 903 KB | 1,300 KB | 4.9 ms |
| time with a zone | 1,844 of 2,774 | 311 KB | 693 KB | 903 KB | 1,555 KB | 6.0 ms |
| every operator | 2,284 of 2,774 | 431 KB | 815 KB | 904 KB | 1,845 KB | 7.2 ms |

Link time includes taking the runtime module apart, which an embedder
compiling many programs would do once.

### wasmtime compile time per program

A new engine each time, so nothing is reused.

| Program | One thread, optimised | All threads, optimised | One thread, not optimised | All threads, not optimised |
|---|---|---|---|---|
| one operator | 141.6 ms | 27.9 ms | 110.8 ms | 25.1 ms |
| a loop | 141.3 ms | 25.6 ms | 109.6 ms | 23.7 ms |
| time with a zone | 185.6 ms | 28.7 ms | 144.5 ms | 21.7 ms |
| every operator | 238.2 ms | 30.7 ms | 190.8 ms | 46.3 ms |
| not pruned | 401.7 ms | 65.6 ms | 233.0 ms | 33.7 ms |

Pruning cuts one-thread compile time for a small program by more than half
(from 401.7 ms to ~141 ms). Turning Cranelift's optimisation off saves
roughly a fifth on one thread.

### The incremental compilation cache

wasmtime can keep each function's compiled code under a key and reuse it
(`Config::enable_incremental_compilation`). One thread, optimised.

| Program | No cache | Empty cache | Same module again | After a different program |
|---|---|---|---|---|
| one operator | 135.8 ms | 146.7 ms | 53.8 ms | 53.4 ms |
| a loop | 138.3 ms | 149.6 ms | 54.2 ms | 53.1 ms |
| time with a zone | 180.0 ms | 201.6 ms | 69.5 ms | 120.8 ms |
| every operator | 234.9 ms | 264.2 ms | 93.8 ms | 180.7 ms |
| not pruned | 285.3 ms | 318.4 ms | 112.6 ms | 241.9 ms |

- Filling the cache costs about a tenth more than not having one.
- A full hit still costs about 40% of a cold compile: the module is read
  and every function is keyed before the cache can answer.
- "After a different program" is the case that matters, and there the cache
  helps only as far as the two programs kept the same functions. The
  different program here is the loop: it shares nearly everything with "one
  operator" and much less with the rest.
- Two different programs linked **without** pruning share every runtime
  function: the second compiled in 141.3 ms on one thread with the first's
  cache. That is faster than not pruned and uncached (285.3 ms), though
  comparable to pruned and uncached (135.8 to 234.9 ms).
- On all threads the same case took 76.0 ms, slower than uncached (65.6 ms
  not pruned, 25.6 to 30.7 ms pruned). No gain was measured there.

### Time per operator call

- In the linked module, one iteration of a counting loop is four calls into
  the runtime (enter a scope, `+` on two integers, leave the scope keeping
  one handle, release one handle): 441 ns an iteration, so about 110 ns a
  call.
- On the host, `+` on two integers called directly: 92 ns.
- `count` of a vector of 10,000 integers: 189 ns a call in the module, and
  15 ns on the host. Collections (`RVector`, `RMap`, `RSet`) and strings
  (`RValue::Str`) share their backing storage via `Rc`
  (`crates/runtara-lisp-rt/src/value.rs`), so cloning a 10,000-element
  vector for a call only clones the `Rc` handle rather than copying its
  elements.

What a call spends its time on was not broken down.

## The choice

1. **Merge into one core module.** One module, one memory, plain core
   imports and exports.
2. **Prune by default.** It costs nothing at link time, takes a third off
   the size of a small program and more than halves its compile time.
3. **Constants in added pages**, at addresses fixed at link time.
4. **Do not turn on the incremental cache here.** It is the embedder's
   setting, not the compiler's, and its gain depends on how the embedder
   compiles: it helps most on one thread with pruning off, and not
   measurably on all threads. An embedder that compiles on few threads
   should measure pruning off with the cache on, which `link` allows.

## Current status and open limitations

- Both compiler entry points are implemented over `Runtime::parse`,
  `Program`, and `link`: `runtara_compiler::pure::compile` for pure
  expressions (`crates/runtara-compiler/examples/pure_measure.rs` measures
  it) and `runtara_compiler::workflow::compile` (with `compile_with`,
  `compile_keeping`, `compile_with_runtime`, `compile_selecting`,
  `compile_kernel`, `compile_kernel_keeping`, `compile_kernel_selecting`,
  `compile_kernel_carrying`, and `compile_kernel_carrying_with_runtime`) for
  workflows.
- Runtime modules with plugs are linked in the test suite and examples:
  `runtara-rt-durable` (with its two `durable.get` and `durable.put`
  imports) and custom embedder runtime modules (`examples/embedder`).
- Custom sections (including the `name` section) are dropped during linking,
  so a trap in the runtime has no wasm function names to show; keeping a
  name section would require renumbering it.
- Static data segments within a single runtime module are not pruned per
  function; omitting `runtara.time` is handled at build time via the optional
  `time` feature (`--no-default-features`).
- Baseline measurements are from one machine (`Apple M3 Max`, macOS
  `27.2.1`).
