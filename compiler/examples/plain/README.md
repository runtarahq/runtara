# Plain Runtara Lisp Examples

Self-contained Runtara Lisp workflows (`.rt`) that call no external effects and run on the plain runtime module (`runtara-rt-plain`) via `runtara-lisp-run`.

Every workflow in this directory is paired with test inputs and expected outputs (or errors) in [`cases.json`](cases.json).

## Workflows

### Foundations (`01`–`08`)

| File | Description |
| --- | --- |
| [`01_binary_search.rt`](01_binary_search.rt) | Binary search for `target` in sorted ascending `items`, returning `found`, `index` (when found), and `steps`. |
| [`02_stable_sort.rt`](02_stable_sort.rt) | Stable sort with a custom comparator (descending `score`, then ascending `group`), preserving input order on ties. |
| [`03_group_and_aggregate.rt`](03_group_and_aggregate.rt) | Groups order lines by SKU and by `(sku, warehouse)`, summing quantities and rounding amounts with `runtara.math/round`. |
| [`04_hash_join_diff.rt`](04_hash_join_diff.rt) | Hash join comparing store and ERP quantities by SKU, reporting matched counts, mismatches with deltas, and side-only SKUs. |
| [`05_tree_walk_with_cycles.rt`](05_tree_walk_with_cycles.rt) | Level-by-level walk of a bill-of-materials graph that aggregates leaf part quantities and detects cycles without infinite loops. |
| [`06_levenshtein_distance.rt`](06_levenshtein_distance.rt) | Computes character-level Levenshtein edit distance and normalized similarity using `runtara.string/chars` and `runtara.math/round`. |
| [`07_largest_remainder_allocation.rt`](07_largest_remainder_allocation.rt) | Allocates an integer `total` across weighted lines using exact integer quotients and remainders, failing with `NO_WEIGHT` if all weights are zero. |
| [`08_greedy_fifo_allocation.rt`](08_greedy_fifo_allocation.rt) | Greedy first-in-first-out allocation of stock lots (by `received` date) to orders (by `placed` date), returning allocations, backorders, and remaining stock. |

### Search, Sorting, Order Statistics & Graphs (`09`–`18`)

| File | Description |
| --- | --- |
| [`09_merge_intervals.rt`](09_merge_intervals.rt) | Merges overlapping or touching intervals, computing total covered span and gaps between merged ranges. |
| [`10_quickselect_percentiles.rt`](10_quickselect_percentiles.rt) | Computes order statistics (`min`, `p50`, `p90`, `p95`, `max`, `mean`) via iterative three-way Quickselect. |
| [`11_topological_sort_kahn.rt`](11_topological_sort_kahn.rt) | Kahn's DAG topological sort with lexicographic tie-breaking and cycle node reporting. |
| [`12_longest_increasing_subsequence.rt`](12_longest_increasing_subsequence.rt) | $O(n \log n)$ patience-sorting longest strictly increasing subsequence with full subsequence reconstruction. |
| [`13_sliding_window_stats.rt`](13_sliding_window_stats.rt) | Single-pass sliding-window minimum, maximum, and moving average using monotonic index deques. |
| [`14_dijkstra_shortest_path.rt`](14_dijkstra_shortest_path.rt) | Dijkstra's shortest path on weighted directed graphs with route reconstruction and negative-weight rejection. |
| [`15_bfs_grid_shortest_path.rt`](15_bfs_grid_shortest_path.rt) | 2D obstacle grid breadth-first search returning shortest path distance and cell coordinates. |
| [`16_union_find_components.rt`](16_union_find_components.rt) | Disjoint-set Union-Find with iterative path compression, component grouping, size frequencies, and redundant edge counts. |
| [`17_kruskal_mst.rt`](17_kruskal_mst.rt) | Kruskal's minimum spanning tree (and spanning-forest detection on disconnected graphs). |
| [`18_kosaraju_scc.rt`](18_kosaraju_scc.rt) | Kosaraju's strongly connected components using two iterative explicit-stack depth-first searches. |

### Dynamic Programming & Text Parsing (`19`–`28`)

| File | Description |
| --- | --- |
| [`19_knapsack_zero_one.rt`](19_knapsack_zero_one.rt) | 0/1 Knapsack dynamic programming returning maximum value, total weight, and chosen item IDs. |
| [`20_coin_change.rt`](20_coin_change.rt) | Unbounded coin change computing minimum coin count, coin breakdown, and total distinct combinations. |
| [`21_lcs_and_diff.rt`](21_lcs_and_diff.rt) | Longest common subsequence and character-level edit diff (`keep`, `del`, `add`). |
| [`22_word_wrap_dp.rt`](22_word_wrap_dp.rt) | Minimum-raggedness line wrapping via dynamic programming minimizing squared trailing slack. |
| [`23_weighted_interval_scheduling.rt`](23_weighted_interval_scheduling.rt) | Maximum-profit non-overlapping job selection via binary search and dynamic programming. |
| [`24_rpn_calculator.rt`](24_rpn_calculator.rt) | Reverse Polish Notation calculator supporting arithmetic and stack ops (`neg`, `dup`, `swap`) with structured errors. |
| [`25_infix_expression_eval.rt`](25_infix_expression_eval.rt) | Tokenizer, Shunting-Yard infix-to-RPN parser (`+ - * / ^ ( )` + variables), and evaluator. |
| [`26_csv_parser.rt`](26_csv_parser.rt) | Stateful RFC-4180 CSV parser handling quoted fields, `""` escapes, embedded delimiters, and CRLF/LF line endings. |
| [`27_glob_matcher.rt`](27_glob_matcher.rt) | Glob pattern matcher (`*` and `?`) filtering candidate paths. |
| [`28_template_renderer.rt`](28_template_renderer.rt) | Dotted-path `{{a.b.c}}` template renderer with strict and lenient missing-key modes. |

### Arbitrary-Precision Math, Number Theory & `runtara.time` (`29`–`38`)

| File | Description |
| --- | --- |
| [`29_primes_and_factorization.rt`](29_primes_and_factorization.rt) | Sieve of Eratosthenes, prime factorization with exponents, and Goldbach pair finder. |
| [`30_bigint_combinatorics.rt`](30_bigint_combinatorics.rt) | Exact `BigInt` (`1N`) factorial, binomial coefficient $C(n, k)$, and Catalan number calculator. |
| [`31_modular_arithmetic.rt`](31_modular_arithmetic.rt) | Fast binary modular exponentiation (`BigInt`), extended Euclidean GCD, and modular inverse. |
| [`32_rational_arithmetic.rt`](32_rational_arithmetic.rt) | Exact reduced rational number evaluator (`+`, `-`, `*`, `/`) with zero-denominator checks. |
| [`33_matrix_ops.rt`](33_matrix_ops.rt) | Matrix transpose, multiplication, trace, and Gaussian-elimination determinant. |
| [`34_business_days.rt`](34_business_days.rt) | Timezone-aware business-day adder/subtractor skipping weekends and holidays (`runtara.time`). |
| [`35_sla_working_hours.rt`](35_sla_working_hours.rt) | SLA deadline calculator over daily working-hour windows across weekends, holidays, and DST transitions. |
| [`36_recurrence_expander.rt`](36_recurrence_expander.rt) | Calendar-aware `:daily`, `:weekly`, `:monthly`, and `:yearly` schedule expander with month-end clamping. |
| [`37_meeting_slot_finder.rt`](37_meeting_slot_finder.rt) | Common free-slot finder across multiple busy calendars in mixed timezones. |
| [`38_timeseries_rollup.rt`](38_timeseries_rollup.rt) | Timezone-aware metric bucketing (`:minutes`, `:hours`, `:days`) with `min`, `max`, `sum`, and `avg`. |

### Data Structures, JSON & Business Rules (`39`–`48`)

| File | Description |
| --- | --- |
| [`39_json_patch.rt`](39_json_patch.rt) | Atomic RFC-6902 JSON Patch engine (`add`, `remove`, `replace`, `move`, `copy`, `test`) with JSON Pointer unescaping. |
| [`40_deep_merge_and_diff.rt`](40_deep_merge_and_diff.rt) | Iterative deep merge and structural diff (`added`, `removed`, `changed`) for nested JSON objects. |
| [`41_lru_cache.rt`](41_lru_cache.rt) | LRU cache trace simulator tracking hits, misses, evictions, and recency order. |
| [`42_bloom_filter.rt`](42_bloom_filter.rt) | Deterministic multi-hash Bloom filter with probe queries and bit-density stats. |
| [`43_trie_autocomplete.rt`](43_trie_autocomplete.rt) | Case-insensitive prefix trie builder and top-$k$ ranked autocomplete search. |
| [`44_progressive_tax.rt`](44_progressive_tax.rt) | Progressive tax bracket calculator with deductions, marginal/effective rates, and per-bracket breakdown. |
| [`45_loan_amortization.rt`](45_loan_amortization.rt) | Fixed-rate loan amortization schedule in exact cents with final-payment rounding adjustment. |
| [`46_pricing_promotions.rt`](46_pricing_promotions.rt) | Cart pricing rules engine comparing stackable and exclusive `percent`, `fixed`, `bxgy`, and `tiered` promotions. |
| [`47_double_entry_ledger.rt`](47_double_entry_ledger.rt) | Double-entry accounting journal validator and sorted trial balance generator. |
| [`48_bin_packing_ffd.rt`](48_bin_packing_ffd.rt) | First-Fit Decreasing bin packing under dual weight and volume limits with utilization metrics. |

### Encoding, Validation, State Machines & Interpreters (`49`–`58`)

| File | Description |
| --- | --- |
| [`49_run_length_encoding.rt`](49_run_length_encoding.rt) | Run-length encoder and decoder with backslash escaping and round-trip verification. |
| [`50_base64_codec.rt`](50_base64_codec.rt) | Pure ASCII Base64 encoder and decoder with RFC-4648 padding and alphabet validation. |
| [`51_luhn_and_iban.rt`](51_luhn_and_iban.rt) | Luhn check-digit and IBAN mod-97 validator using arbitrary-precision `BigInt` remainders. |
| [`52_huffman_codes.rt`](52_huffman_codes.rt) | Deterministic Huffman prefix-free code builder, bitstring encoder, and average-bits calculator. |
| [`53_semver_resolver.rt`](53_semver_resolver.rt) | Semantic version parser, comparator, and `^`/`~`/`>=`/`<=`/`>`/`<`/`=` range selector. |
| [`54_state_machine_runner.rt`](54_state_machine_runner.rt) | Order-lifecycle finite-state machine runner with guards, transition history, and rejection errors. |
| [`55_game_of_life.rt`](55_game_of_life.rt) | Sparse-coordinate Conway's Game of Life generational stepper. |
| [`56_sudoku_solver.rt`](56_sudoku_solver.rt) | Iterative MRV backtracking Sudoku solver for 4x4 and 9x9 puzzles. |
| [`57_stack_vm.rt`](57_stack_vm.rt) | Mini bytecode stack virtual machine (`PUSH`, `ADD`, `SUB`, `MUL`, `DUP`, `POP`, `JMP`, `JZ`, `LOAD`, `STORE`, `HALT`) with step budget. |
| [`58_rule_ast_evaluator.rt`](58_rule_ast_evaluator.rt) | Iterative JSON rule AST evaluator (`and`, `or`, `not`, comparisons, `in`, `exists`, type predicates). |

## Running the Examples

Run any workflow from the repository root with `cargo run --release -p runtara-lisp-run -- <workflow.rt> --data '<json>'` (pass `--help` for all CLI flags such as `--data-file`, `--runtime`, and `-o`). Each `.rt` file includes a ready-to-run command and its expected output in its header comment.

```sh
cargo run --release -p runtara-lisp-run -- --help
```

```sh
cargo run --release -p runtara-lisp-run -- examples/plain/01_binary_search.rt \
  --data '{"items": [1, 3, 5, 7, 9, 11], "target": 7}'
```

```sh
cargo run --release -p runtara-lisp-run -- examples/plain/14_dijkstra_shortest_path.rt \
  --data '{"start": "A", "target": "E", "edges": [{"from": "A", "to": "B", "weight": 4}, {"from": "A", "to": "C", "weight": 2}, {"from": "C", "to": "B", "weight": 1}, {"from": "B", "to": "D", "weight": 5}, {"from": "C", "to": "D", "weight": 8}, {"from": "C", "to": "E", "weight": 10}, {"from": "D", "to": "E", "weight": 2}]}'
```

```sh
cargo run --release -p runtara-lisp-run -- examples/plain/35_sla_working_hours.rt \
  --data '{"start": "2026-03-27T15:30:00+01:00", "slaMinutes": 180, "startHour": 9, "endHour": 17, "zone": "Europe/Warsaw", "holidays": []}'
```

```sh
cargo run --release -p runtara-lisp-run -- examples/plain/56_sudoku_solver.rt \
  --data '{"grid": [[1, 0, 0, 4], [0, 0, 1, 0], [0, 1, 0, 0], [4, 0, 0, 1]]}'
```

## Testing

Verify all 58 workflows against every recorded case in [`cases.json`](cases.json):

```sh
cargo test -p runtara-lisp-run
```
