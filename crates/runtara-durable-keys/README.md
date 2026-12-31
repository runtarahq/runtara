# runtara-durable-keys

The single implementation of Runtara durability keys: the grammar, record kinds, key construction from runtime places and tables, a check of a program's tables as a whole, parsing, prefix ranges, and the step ID rule (`[a-z0-9-]`, 1 to 64 characters) with normalization.

Zero runtime dependencies, suitable for native hosts, servers, stores, and `wasm32-unknown-unknown` runtime modules.

## Grammar

```text
key     = [path] ["_" record]        ; at least one of the two
path    = frame *("." frame)          ; outermost step first
frame   = step-id *("~" pass)         ; a step, and the pass it is on, per loop level
pass    = 1*DIGIT
record  = kind [1*DIGIT]              ; which record of the frame's step
kind    = 1*2(%x61-7A)                ; one or two lowercase letters
step-id = 1*64 ( %x61-7A / %x30-39 / "-" )
```

## Checks

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo check --target wasm32-unknown-unknown
cargo test
```

## Verification

A key's text is written and read, and its ranges made and tested, by `src/codec.rs`; a place's key is made from the tables by `src/places.rs`. [Aeneas](https://github.com/AeneasVerif/aeneas) translates both to Lean (`proofs/Codec/Types.lean`, `proofs/Codec/Funs.lean`), and the proofs in `proofs/Codec/` are about that translation, so they are about the code that runs. `Key`'s `Display`, `parse`, `group_key`, `site_key`, `run_key` and `check_tables` call these modules.

Proved, with Lean's standard axioms only:

- `key_round_trip` (`Key.lean`): `encode` writes a well-formed key's text, and `decode` reads exactly that key back.
- `key_one_text` (`Key.lean`): whatever `decode` accepts is a well-formed key, and `encode` writes exactly the bytes it was read from, so no two texts give one key.
- `places_have_keys_of_their_own` (`Places.lean`): for tables `check_tables` passes, two groups' keys are equal only for one group, one record and paths that agree at every pass; two sites' keys only for one site and such paths; and no group's key is a site's. Paths may differ only in the numbers of parallel bodies, which are left out of keys because each body is a step of its own.
- `run_keys_of_their_own` (`Places.lean`): for any tables, no group's key and no site's key is a key `run_key` makes, and `run_key` makes one key of one record only. With `run_key.spec`, a run's key has no frames.
- `no_frames_in_no_range` (`Ranges.lean`): a key with no frames, a run's among them, begins with no step's `X_`, `X.`, `X~` or `X~n` and a separator, so dropping a step's ranges never drops it.
- `own_records_exact`, `inside_exact_code`, `pass_own_exact`, `pass_inside_exact` (`Ranges.lean`): the prefixes `own_records`, `inside` and `pass` make, tested with `starts_with`, take in exactly the keys of a step's records, of everything strictly inside it, and of one pass of it, and no sibling's such as `each-order-2`.
- `range_scan_exact` (`Ranges.lean`): a range scan from a prefix up to `prefix_end` of it finds exactly the texts that begin with the prefix.
- `u32_round_trip` (`Proofs.lean`): the number codec on its own.

Whether a text is a step ID is decided by the verified `valid_step_id`; `src/lib.rs` only works out why one is not. The record kinds are checked in `src/lib.rs` and are not part of the proofs, nor are `normalize_step_id` and `numbered_step_id`, which make names at compile time.

To check them:

```sh
# The Aeneas release proofs/aeneas-release names, unpacked with Charon beside it, and the
# nightly toolchain its rust-toolchain file names, with rustc-dev.
export AENEAS_DIR=/path/to/aeneas
scripts/check-proofs.sh   # translates again, fails on drift or `sorry`, then `lake build`
```

CI runs it on every push (`.github/workflows/proofs.yml`). The first `lake build` in `proofs/` downloads Mathlib's prebuilt files: about 7 GiB in `proofs/.lake`.

## License

AGPL-3.0-or-later. See [LICENSE](LICENSE).
