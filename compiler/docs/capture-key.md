# A key for a run's capture: changes to `runtara-durable-keys`

Done on branch `run-key` of `runtara-durable-keys` (pushed, at `955312a`): the
Rust, its tests and the Lean below. The Rust passes the crate's checks;
the proofs build with `lake build`, with no `sorry` and Lean's standard
axioms only. `run_key`'s Lean in `Funs.lean` was written by hand to match
what Aeneas makes of the code around it; `scripts/check-proofs.sh`, which
translates again, passes in that repository's CI. The rest is a plan.

Resuming from state (`docs/replay.md`) needs a
store key for the capture a program takes where it suspends
(`docs/embedding.md`, "Captures where a program suspends"). Keys are built
only by `runtara-durable-keys`, whose codec and place functions are
verified in Lean, so the key and what is proved of it change there.

Read against `runtara-durable-keys` at `9d1ab59`, the revision this
workspace pins.

## The key

A record of the run itself, with no frames: **`_c`**, a new kind
`Capture = "c"` with no number (`Number::Never`). `c` is no kind's letters
today.

- The grammar is unchanged: `key = [path] ["_" record]` already allows a
  record with no frames (`_e4`, an effect outside every step).
- One key for each run: a newer capture replaces it, which is the rule a
  restore follows (the latest capture, then a replay of what came after).
- Not under the step around the site (`X~3_c`). That would let a store's
  drop of the step's ranges take a stale capture with it, but captures at
  different places would have different keys, and finding the latest would
  need a scan or a pointer record.

### A stale capture after a step's ranges are dropped

A capture taken inside step X, then X ends and a store drops its ranges
(`X.`, `X~`): restoring from that capture would land inside X with the
records inside it gone. The plug must refuse it in a restore: where a step
around the capture's site has a recorded outcome, the capture is stale and
the run replays. The keys crate already gives what that check needs
(`group_key` of each step around the site); the rule belongs to the plug's
part in a restore in `docs/embedding.md`.

## Rust

`src/places.rs`, the verified module, in the Rust Aeneas reads:

```rust
/// The key of a record of the run itself: no frames. An effect's outcome is a site's.
pub fn run_key(record: RawRecord) -> Result<RawKey, PlaceError> {
    if is_effect(&Some(record.clone())) {
        return Err(PlaceError::EffectRecord);
    }
    Ok(RawKey { frames: Vec::new(), record: Some(record) })
}
```

It refuses `e` as `group_key` does: `_e<n>` is the key of a site outside
every step. General over the kinds, it costs no more to prove than a
capture-only constructor, and serves any later record of the run.

`src/lib.rs`:

- `Capture = "c", Never` in `kinds!`;
- `pub fn run_key(record: Record) -> Result<Key, KeyError>`;
- the module's table of examples gains `_c`, and a paragraph on the run's
  own records.

`src/tests.rs`:

- for tables `check_tables` passes, made at random, no group's or site's
  key is `run_key(Capture)`;
- `_c` parses and prints back;
- `run_key` of an `e` record is refused.

`every_kind_has_letters_of_its_own` covers the new kind as it is.

README: the examples, the kinds, and the new theorems under
"Verification".

## Lean

| File | Change | Size |
|---|---|---|
| `Types.lean`, `Funs.lean` | Translated again by `scripts/extract.sh`; CI fails on drift | generated |
| `Places.lean` | `RunKeyIs` (no frames, record `r`, `¬ IsEffect (some r)`), and `run_key.spec` | ~30 lines |
| `Places.lean` | A key `group_key` makes has a frame: its chain ends in the group (`chain.spec`), and `frames` makes one frame for each group of the chain (`frames.spec`) | ~40–80 lines |
| `Places.lean` | **`run_keys_of_their_own`**: no group's key is a run key; no site's key is one (its letters are `[101]`, which `¬ IsEffect` excludes); `run_key` is injective. No `check_tables` hypothesis: it holds for any tables | ~40–60 lines |
| `Ranges.lean` | **`no_frames_in_no_range`**: a key with no frames, a run key among them, is in no `own_records`, `inside` or `pass` range of any nonempty step path. From `no_frames_not_after` | ~20 lines |
| `Key.lean` | Nothing: `key_round_trip` and `key_one_text` hold for every well-formed key, and `_c` is one | none |

What is proved already and what is new:

| Property | Status |
|---|---|
| `_c` is written and read back as itself, and is its only text | proved (`key_round_trip`, `key_one_text`) |
| No step's range takes in `_c`, so dropping a finished step never drops the capture | holds by the existing range theorems; stated of `run_key` by `no_frames_in_no_range` |
| No group's key is `_c` | new: `run_keys_of_their_own` |
| No site's key is `_c` | new: `run_keys_of_their_own` |

The statements, in the terms of `Places.lean` and `Ranges.lean`:

```lean
/-- `k` is the key `run_key` makes of `r`. -/
def RunKeyIs (r : codec.RawRecord) (k : codec.RawKey) : Prop :=
  ¬ IsEffect (some r) ∧ k.frames.val = [] ∧ k.record = some r

@[step]
theorem run_key.spec (r : codec.RawRecord) :
    places.run_key r ⦃ res => ∀ k, res = .Ok k → RunKeyIs r k ⦄

/-- A group's key has a frame: the chain ends in the group, one frame for each. -/
theorem group_key_has_frame (T : places.RawTables) (g : Nat) (path : List Std.U32)
    (rec : Option codec.RawRecord) (k : codec.RawKey) (h : GroupKeyIs T g path rec k) :
    k.frames.val ≠ []

theorem run_keys_of_their_own (T : places.RawTables) :
    (∀ (g : Std.U32) (p : Slice Std.U32) (rec : Option codec.RawRecord) (r : codec.RawRecord)
        (k : codec.RawKey),
      places.group_key T g p rec = ok (.Ok k) → places.run_key r = ok (.Ok k) → False) ∧
    (∀ (s : Std.U32) (p : Slice Std.U32) (r : codec.RawRecord) (k : codec.RawKey),
      places.site_key T s p = ok (.Ok k) → places.run_key r = ok (.Ok k) → False) ∧
    (∀ (r1 r2 : codec.RawRecord) (k : codec.RawKey),
      places.run_key r1 = ok (.Ok k) → places.run_key r2 = ok (.Ok k) → r1 = r2)

/-- No range of a step takes in a key with no frames, a run key among them. -/
theorem no_frames_in_no_range (fs : List FV) (hne : fs ≠ []) (hwf : ∀ v ∈ fs, WfV v)
    (k : codec.RawKey) (hk : framesV k = []) :
    ¬ (encPathV fs ++ [95] <+: encKey k) ∧ ¬ (encPathV fs ++ [46] <+: encKey k) ∧
    ¬ (encPathV fs ++ [126] <+: encKey k) ∧
    ∀ (n : Std.U32) (sep : Nat), ¬ (encPathV fs ++ 126 :: ascii (dec n.val) ++ [sep] <+: encKey k)
```

The site case of `run_keys_of_their_own` needs only `SiteKeyIs`'s record
(letters `[101]`) against `RunKeyIs`'s `¬ IsEffect`; the group case needs
`group_key_has_frame`; `no_frames_in_no_range` follows from
`no_frames_not_after`. `Ranges.lean` imports `Key.lean` and not
`Places.lean`, so it is stated of every key with no frames, and
`run_key.spec` gives a run key none.
None takes `check_tables` as a hypothesis.

The proofs are checked by `scripts/check-proofs.sh`, which needs the Aeneas
release `proofs/aeneas-release` names, its nightly toolchain and about
7 GiB of Mathlib; CI runs it (`proofs.yml`). The one lemma of uncertain
size is the frame of a group's key; the rest follows proofs that are
there.

## Rollout

`parse` refuses a kind it does not know, so whatever reads keys must know
`c` before anything writes `_c`.

1. **`runtara-durable-keys`**: the Rust, the Lean, the tests and the
   README in one change; CI's proofs pass; its revision is pinned.
2. **Runtara** pins the crate from `runtara-compiler` at `95c3aa1`, the
   copy from before the crate had a repository of its own. It moves to
   `runtara-durable-keys` at the new revision before any runtime writes
   `_c`: its store and server parse keys. Whether the move is a drop-in is
   to be checked there; the API may have changed since `95c3aa1`.
3. **This workspace**: the revision in `Cargo.toml` and in
   `examples/upgrade-scenarios/host/Cargo.toml`. Nothing writes `_c` until
   a restore is built, so this can land at any time.

## To decide

- The letter: `c`, unless Runtara keeps it for something else.
- `run_key` for every kind but `e`, as above, or for the capture alone.
- A stale capture: checked when restoring, as above (a few `get`s for each
  restore), or overwritten with a marker when a step around it ends (the
  store has no delete).
