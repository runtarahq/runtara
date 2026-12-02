// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where a structured checkpoint sits in its run, and which rows recording it
//! makes obsolete.
//!
//! A version 2 checkpoint key names an operation and its position:
//! `runtara:v2:[kind, workflow, namespace, loop_path, parts]`, optionally
//! followed by `::attempt::N`, `::retry_sleep::N` or `::retry::N`. The
//! position is spread over several tuple elements and the kind comes first,
//! so the rows inside one composite step share no string prefix.
//!
//! [`scope`] rewrites the position as one canonical *address*: a compact JSON
//! array listing, outermost first, each namespace frame's workflow, loop
//! iterations and frame marker, then the key's own workflow and loop
//! iterations, then a tag naming the step the row belongs to. Everything
//! inside a composite step (a Split's iterations, an embedded child's steps)
//! then shares a byte prefix of the address, which a store indexes and
//! deletes as one range.
//!
//! Once a composite step's result row is recorded, replay reads that row first
//! and never runs the step again, so the rows inside the step are dead.
//! [`closure`] names them for a recorded key, and the store deletes them in
//! the transaction that records it. A crash before that commit leaves the
//! inner rows for replay to resume from; after it, the result row answers.
//!
//! Address segments:
//! - `["wf", workflow]` opens each namespace level, so a child that runs a
//!   different workflow never shares an address with its caller;
//! - `[kind, step, index]` is a loop iteration, exactly as in the key;
//! - `["ns", kind, parts]` is a namespace frame's marker (child, tool-child,
//!   agent-aux);
//! - `["base", kind, parts]` tags a result row (Agent, Split, While,
//!   EmbedWorkflow, AiAgent), and `["own", kind, parts]` the rows that result
//!   keeps for itself: its retry attempts, retry records and retry sleeps, a
//!   Split's, While's or EmbedWorkflow's deadline rows, and an AiAgent's turn
//!   snapshots, model responses and memory summary. The tag repeats the
//!   result key's kind and parts, so it tells steps apart exactly as well as
//!   their result keys do. A closure deletes `own` rows, never another step's
//!   `base` row.
//!
//! Every key's parts are its step's position: `[scope, step, ...]`, the graph
//! the step is in (`[]` at a graph's root; a step id is unique only within one
//! graph) and the step id, then sub-positions that do not change between
//! versions of a workflow (a turn, a slot, a tool call, the run a signal is
//! for). What the step calls (an agent, a capability, its type) is never part
//! of a key, so a new version with the same step at the same place has the
//! same keys. The kind says what is recorded: a deadline row's kind names its
//! owner's type (`split-deadline`, `while-complete`, `agent-deadline`, …).
//!
//! A deadline row has the same parts as its owner's result key, so it maps
//! onto that result without losing anything.
//!
//! An AiAgent's turn slots, model responses and memory summary name its step,
//! so they belong to its result like deadline rows do. Its tool calls and
//! memory calls open `tool-child` and `agent-aux` frames whose parts start
//! with its position: a turn slot closes the tool calls, the result the
//! memory calls.
//!
//! There is no legacy: a key of another shape is not a v2 key's and maps to
//! nothing.

use serde_json::{Value, json};

const V2_PREFIX: &str = "runtara:v2:";

/// Suffixes a step appends to its result key for per-attempt rows.
const ATTEMPT_SUFFIXES: [&str; 3] = ["::attempt::", "::retry_sleep::", "::retry::"];

/// Longest address a store keeps. A btree entry holds about 2.7 KB, so a
/// longer address is not stored and its row is never collapsed.
pub const MAX_SCOPE_BYTES: usize = 2048;

type Loop = (String, String, u32);
/// A loop path is `null` where the source carried none: the same as empty.
type Loops = Option<Vec<Loop>>;
type Frame = (String, String, Loops, Value);
type Tuple = (String, String, Vec<Frame>, Loops, Value);

/// The address of `checkpoint_id`, or `None` when it is not a canonical
/// version 2 key or its address is longer than [`MAX_SCOPE_BYTES`]. A row
/// with no address is never collapsed.
pub fn scope(checkpoint_id: &str) -> Option<String> {
    if let Some(address) = module_address(checkpoint_id) {
        return bounded(address.to_string());
    }
    let key = Key::parse(checkpoint_id)?;
    let mut segments = key.position();
    segments.extend(key.tag());
    bounded(encode(&segments))
}

/// What parts a key of a workflow compiled to a module from its address
/// (`docs/lisp-module.md`): the key its plug wrote, then this, then where the
/// record is among the workflow's steps.
pub const MODULE_ADDRESS: &str = "@m:";

/// What the address of a step's outcome ends with. Everything recorded
/// inside the step, on the same pass, has the address less this, then `/`,
/// before its own.
pub const MODULE_STEP_OUTCOME: &str = "=";

/// The address a module's runtime gave `checkpoint_id`, with its mark.
fn module_address(checkpoint_id: &str) -> Option<&str> {
    if checkpoint_id.starts_with(V2_PREFIX) {
        return None;
    }
    let at = checkpoint_id.find(MODULE_ADDRESS)?;
    Some(&checkpoint_id[at + 1..])
}

/// A module's key as its plug wrote it, without the address after it.
pub fn module_key(checkpoint_id: &str) -> &str {
    match module_address(checkpoint_id) {
        Some(address) => &checkpoint_id[..checkpoint_id.len() - address.len() - 1],
        None => checkpoint_id,
    }
}

/// What recording a result row makes obsolete: the rows its step owns, and
/// everything inside the step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeClosure {
    /// The exact address of the rows the step keeps for itself.
    pub owned: String,
    /// A byte prefix of every address inside the step.
    pub inner: String,
    /// The calling step, when `inner` is a child namespace (an EmbedWorkflow
    /// or an Agent result, an AiAgent's tool or memory calls); `None` for a
    /// loop's iterations. A child namespace names its step by id alone, so
    /// another step with that id at the same position may share it (see
    /// [`SharedChildSteps`]).
    pub child_step: Option<String>,
}

impl ScopeClosure {
    /// Whether a row at `scope` is obsolete. A store keeps the row being
    /// recorded whatever this says: an AiAgent's turn snapshot sits at the
    /// `owned` address its closure deletes.
    pub fn covers(&self, scope: &str) -> bool {
        scope == self.owned || scope.starts_with(&self.inner)
    }

    /// [`Self::covers`] in a run that knows `shared`: the step's own rows
    /// always go, its child namespace only when no other step can share it.
    pub fn covers_in(&self, scope: &str, shared: &SharedChildSteps) -> bool {
        scope == self.owned || (self.deletes_inner(shared) && scope.starts_with(&self.inner))
    }

    /// Whether the rows under `inner` go in a run that knows `shared`.
    pub fn deletes_inner(&self, shared: &SharedChildSteps) -> bool {
        self.child_step
            .as_deref()
            .is_none_or(|step| !shared.keeps(step))
    }

    /// `inner` as a half-open byte range `[low, high)`, for an index range
    /// scan under a bytewise ("C") collation.
    pub fn inner_bounds(&self) -> (&str, String) {
        (&self.inner, byte_successor(&self.inner))
    }
}

/// The steps of a run whose child namespace another step may share: every
/// step id that occurs inside an `onWait` graph anywhere in the run's
/// workflow, its embedded children and the workflow-agents it calls.
///
/// An `onWait` graph keeps its wait step's position, so a step there that
/// reuses an id of the graph around it shares that step's child namespace,
/// and either one's result would delete the other's child rows. When the
/// other step has no result to replay from (`durable: false`, a failure its
/// `onError` handled, or still in progress), its child steps would run again.
/// So a child namespace whose step is listed here is never collapsed.
///
/// Unknown (the default) lists every step: a run whose workflow could not be
/// read, or that started before runs recorded this, keeps every child
/// namespace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharedChildSteps(Option<std::collections::BTreeSet<String>>);

impl SharedChildSteps {
    /// Nothing is known: every child namespace is kept.
    pub fn unknown() -> Self {
        Self(None)
    }

    /// Exactly `steps` may share their child namespace.
    pub fn known<S: Into<String>>(steps: impl IntoIterator<Item = S>) -> Self {
        Self(Some(steps.into_iter().map(Into::into).collect()))
    }

    /// The listed steps, or `None` when unknown.
    pub fn steps(&self) -> Option<&std::collections::BTreeSet<String>> {
        self.0.as_ref()
    }

    /// Whether `step`'s child namespace must be kept.
    pub fn keeps(&self, step: &str) -> bool {
        self.0.as_ref().is_none_or(|steps| steps.contains(step))
    }
}

/// The closure for a step result recorded as `checkpoint_id`, if its kind
/// collapses its scope. Only an unsuffixed result key closes anything: a
/// failed attempt is a suffixed row, so it never deletes the work a retry
/// will reuse.
pub fn closure(checkpoint_id: &str) -> Option<ScopeClosure> {
    if let Some(address) = module_address(checkpoint_id) {
        // A step's outcome stands for everything recorded inside the step:
        // replay takes the outcome and enters the step no more.
        let inside = address.strip_suffix(MODULE_STEP_OUTCOME)?;
        return Some(ScopeClosure {
            owned: bounded(address.to_string())?,
            inner: bounded(format!("{inside}/"))?,
            child_step: None,
        });
    }
    let key = Key::parse(checkpoint_id).filter(|key| !key.suffixed)?;
    let (_, rule) = RULES.iter().find(|(kind, _)| *kind == key.kind)?;
    rule(&key)
}

/// How a recorded result key of one kind closes its scope.
type Rule = fn(&Key) -> Option<ScopeClosure>;

/// Result kinds that close their scope when recorded, and how. A kind is
/// added here only once replay is known never to read the rows its closure
/// names after the result exists.
///
/// - `split`: a Split's result is saved only once its loop has finished
///   (every item succeeded, or with `dontStopOnFailed` every item ran and
///   the result records the failures), and replay looks it up before
///   entering the loop, its deadline or its retries, so its iterations and
///   its own rows are never read again.
/// - `while`: a While's result is saved only once its loop has exited, its
///   condition false or its maximum reached; a failure, a timeout or a
///   suspension inside it saves none. Replay looks it up before the first
///   condition and its deadline, so its iterations and its own rows are never
///   read again.
/// - `embed_workflow`: an EmbedWorkflow's result is saved only once its child
///   has finished (it succeeded, or, as an AiAgent tool, its failure became
///   the tool result), never when the child parks or an enclosing deadline
///   unwinds. Replay looks it up before mapping the child's input, its
///   deadline or its retries, so the child's rows and its own are never read
///   again.
/// - `agent`: an Agent's result is saved only when its call succeeded, and
///   replay looks it up before its deadline, its retries, its continuation
///   and the call itself. A workflow-agent's child rows are never read again,
///   and neither are the attempt, retry and retry-sleep rows of any Agent
///   that retried: the key does not say whether the agent is a workflow.
/// - `ai_turn_slot`: an AiAgent saves each turn whose tools it dispatched in
///   one of two slots, alternating, and replay restores the newer slot before
///   the first turn. The other slot, the model responses and the tool calls
///   the turn's snapshot holds are never read again, so at most one slot
///   remains. A store that keeps the other slot (an address over
///   [`MAX_SCOPE_BYTES`]) makes the slot write find it, and the step falls
///   back to its per-turn snapshots, which replay follows then, as it does in
///   a run begun on an artifact compiled before the slots.
/// - `ai_agent`: an AiAgent's result is saved once its loop and its memory
///   save have finished, and replay looks it up before loading memory, so
///   its last slot, its responses, its memory summary and its memory calls
///   are never read again.
const RULES: &[(&str, Rule)] = &[
    ("split", Key::loop_closure),
    ("while", Key::loop_closure),
    ("embed_workflow", Key::child_closure),
    ("agent", Key::child_closure),
    ("ai_turn_slot", Key::turn_closure),
    ("ai_agent", Key::ai_agent_closure),
];

/// The closure of a Split's or While's result: its own rows and every
/// iteration it ran.
pub fn loop_closure(checkpoint_id: &str) -> Option<ScopeClosure> {
    Key::parse(checkpoint_id)?.loop_closure()
}

/// The closure of a result that stands for a child invocation (an
/// EmbedWorkflow, or an Agent calling a workflow-agent): its own rows and the
/// child's namespace, which is empty for an Agent that calls no workflow.
///
/// The child namespace names the calling step by its id alone, so the closure
/// carries that id: a store keeps the namespace when the run lists the step
/// in its [`SharedChildSteps`].
pub fn child_closure(checkpoint_id: &str) -> Option<ScopeClosure> {
    Key::parse(checkpoint_id)?.child_closure()
}

/// Extract the root-level workflow step id that owns `checkpoint_id` (whether
/// directly at root, inside a root loop, inside a child/embedded workflow frame,
/// or inside an AiAgent tool/memory frame, including `::attempt::N` /
/// `::retry::N` / `::retry_sleep::N` suffixes).
pub fn root_step_id(checkpoint_id: &str) -> Option<String> {
    let key = Key::parse(checkpoint_id)?;
    if let Some((_, _, frame_loops, frame_parts)) = key.frames.first() {
        if let Some((_, step_id, _)) = frame_loops.as_ref().and_then(|loops| loops.first()) {
            return Some(step_id.clone());
        }
        if let Some(step_id) = frame_parts
            .as_array()
            .and_then(|parts| parts.get(1))
            .and_then(Value::as_str)
        {
            return Some(step_id.to_string());
        }
        return None;
    }
    if let Some((_, step_id, _)) = key.loops.first() {
        return Some(step_id.clone());
    }
    key.step().map(str::to_string)
}

/// Extract `(step_id, loop_path)` for a canonical v2 checkpoint/signal/wait ID.
///
/// For root steps, `loop_path` is empty; for steps inside `Split`/`While`
/// subgraphs, `loop_path` holds `(kind, loop_step_id)` from outermost to
/// innermost. For `EmbedWorkflow` / `AiAgent` child frames, returns the
/// enclosing workflow-level step and its `loop_path`.
pub fn step_id_and_loop_path(checkpoint_id: &str) -> Option<(String, Vec<(String, String)>)> {
    let key = Key::parse(checkpoint_id)?;
    if let Some((_, _, frame_loops, frame_parts)) = key.frames.first() {
        let step_id = frame_parts
            .as_array()
            .and_then(|parts| parts.get(1))
            .and_then(Value::as_str)?
            .to_string();
        let loop_path = frame_loops
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|(k, s, _)| (k.clone(), s.clone()))
            .collect();
        return Some((step_id, loop_path));
    }
    let loop_path = key
        .loops
        .iter()
        .map(|(k, s, _)| (k.clone(), s.clone()))
        .collect();
    let step_id = key.step()?.to_string();
    Some((step_id, loop_path))
}

/// Return `true` when `checkpoint_id` (or signal/wait ID) belongs to any
/// scope-qualified target in `targets` (either directly matching
/// `(step_id, loop_path)` or nested inside a targeted `Split`/`While`
/// container step).
pub fn checkpoint_matches_targets(checkpoint_id: &str, targets: &[super::RetryStepTarget]) -> bool {
    let Some((step_id, loop_path)) = step_id_and_loop_path(checkpoint_id) else {
        return false;
    };
    targets.iter().any(|t| {
        (t.step_id == step_id && t.loop_path == loop_path)
            || (loop_path.len() > t.loop_path.len()
                && loop_path[..t.loop_path.len()] == t.loop_path[..]
                && loop_path[t.loop_path.len()].1 == t.step_id)
    })
}

fn consume_sc_prefix<'a>(mut rest: &'a str, loop_ids: &[&str]) -> Option<&'a str> {
    rest = rest.strip_prefix("sc_")?;
    for (i, loop_id) in loop_ids.iter().enumerate() {
        rest = rest.strip_prefix(loop_id)?;
        rest = rest.strip_prefix('_')?;
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        rest = &rest[digits..];
        if i + 1 < loop_ids.len() {
            rest = rest.strip_prefix('_')?;
        }
    }
    Some(rest)
}

fn consume_colon_prefix<'a>(mut rest: &'a str, loop_ids: &[&str]) -> Option<&'a str> {
    for (i, loop_id) in loop_ids.iter().enumerate() {
        rest = rest.strip_prefix(loop_id)?;
        rest = rest.strip_prefix(':')?;
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        rest = &rest[digits..];
        if i + 1 < loop_ids.len() {
            rest = rest.strip_prefix('/').or_else(|| rest.strip_prefix(':'))?;
        }
    }
    Some(rest)
}

fn is_valid_nested_sc_suffix(rest: &str) -> bool {
    if rest.is_empty() {
        return true;
    }
    let Some(s) = rest.strip_prefix('_') else {
        return false;
    };
    if s.is_empty() || s.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    for (idx, _) in s.match_indices('_') {
        let child_id = &s[..idx];
        if child_id.is_empty() || child_id.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        // Reject a leading numeric segment such as `"0_w"` that actually came
        // from consuming a parent step's prefix (e.g. `sc_step_1_0_w_2` vs `"step"`).
        if child_id
            .split('_')
            .next()
            .is_some_and(|head| !head.is_empty() && head.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let after = &s[idx + 1..];
        let digits = after.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            continue;
        }
        let tail = &after[digits..];
        if tail.is_empty() || is_valid_nested_sc_suffix(tail) {
            return true;
        }
    }
    false
}

fn scope_ancestry_details(
    scope_id: &str,
    scope_parent: &std::collections::HashMap<String, Option<String>>,
    scope_step: &std::collections::HashMap<String, String>,
) -> (Vec<String>, bool) {
    let mut chain = Vec::new();
    let mut cur = Some(scope_id.to_string());
    let mut hops = 0usize;
    let mut complete = true;
    while let Some(id) = cur {
        if hops > 64 {
            complete = false;
            break;
        }
        hops += 1;
        if let Some(sid) = scope_step.get(&id) {
            chain.push(sid.clone());
        } else {
            complete = false;
        }
        cur = scope_parent.get(&id).and_then(|p| p.clone());
    }
    chain.reverse();
    (chain, complete)
}

/// Return `true` if `scope_id` matches the enclosing `loop_path` exactly
/// (for `sc_{id}_{idx}...`, `{id}:{idx}...`, or `scope_enter` ancestry).
pub fn scope_id_matches_loop_path(
    scope_id: &str,
    loop_path: &[(String, String)],
    scope_parent: Option<&std::collections::HashMap<String, Option<String>>>,
    scope_step: Option<&std::collections::HashMap<String, String>>,
) -> bool {
    if loop_path.is_empty() {
        return false;
    }
    let loop_ids: Vec<&str> = loop_path.iter().map(|(_, id)| id.as_str()).collect();
    if let (Some(parents), Some(steps)) = (scope_parent, scope_step) {
        let (chain, complete) = scope_ancestry_details(scope_id, parents, steps);
        if !chain.is_empty() {
            if complete {
                return chain
                    .iter()
                    .map(String::as_str)
                    .eq(loop_ids.iter().copied());
            }
            if let Some(leaf_step) = steps.get(scope_id)
                && Some(leaf_step.as_str()) != loop_ids.last().copied()
            {
                return false;
            }
        }
    }
    consume_sc_prefix(scope_id, &loop_ids) == Some("")
        || consume_colon_prefix(scope_id, &loop_ids) == Some("")
}

/// Return `true` if `scope_id` is inside (or opens) the scope of `target`
/// (i.e. `scope_id`'s loop chain starts with `target.loop_path` + `target.step_id`).
pub fn scope_id_passes_through_target(
    scope_id: &str,
    target: &super::RetryStepTarget,
    scope_parent: Option<&std::collections::HashMap<String, Option<String>>>,
    scope_step: Option<&std::collections::HashMap<String, String>>,
) -> bool {
    let mut prefix_ids: Vec<&str> = target.loop_path.iter().map(|(_, id)| id.as_str()).collect();
    prefix_ids.push(target.step_id.as_str());

    if let (Some(parents), Some(steps)) = (scope_parent, scope_step) {
        let (chain, complete) = scope_ancestry_details(scope_id, parents, steps);
        if !chain.is_empty() {
            let chain_matches = chain.len() >= prefix_ids.len()
                && chain[..prefix_ids.len()]
                    .iter()
                    .map(String::as_str)
                    .eq(prefix_ids.iter().copied());
            if complete {
                return chain_matches;
            }
            if chain_matches {
                return true;
            }
        }
    }

    if let Some(rest) = consume_sc_prefix(scope_id, &prefix_ids)
        && is_valid_nested_sc_suffix(rest)
    {
        return true;
    }
    if let Some(rest) = consume_colon_prefix(scope_id, &prefix_ids)
        && (rest.is_empty() || rest.starts_with('/') || rest.starts_with(':'))
    {
        return true;
    }
    false
}

/// Return `true` if `scope_id` looks like a structured loop scope ID
/// (`sc_...` or `id:digit...`), as opposed to a legacy opaque test scope string.
pub fn is_structured_scope_id(scope_id: &str) -> bool {
    if scope_id.starts_with("sc_") {
        return true;
    }
    if let Some((_, tail)) = scope_id.split_once(':') {
        return tail.bytes().next().is_some_and(|b| b.is_ascii_digit());
    }
    false
}

/// Whether `checkpoint_id` is a canonical v2 `SetState` checkpoint (`"state"` or
/// `"state-local"`), whose `SHA-256(checkpoint_id)` corresponds to an
/// `instance_state_writes.operation_id`.
pub fn is_state_checkpoint_kind(checkpoint_id: &str) -> bool {
    Key::parse(checkpoint_id)
        .is_some_and(|key| matches!(key.kind.as_str(), "state" | "state-local"))
}

/// Compute the 64-char lowercase hex `SHA-256` `operation_id` for a canonical
/// `SetState` key/checkpoint ID.
pub fn state_operation_id_hash(key: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(key.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// A parsed version 2 key.
struct Key {
    kind: String,
    workflow: String,
    frames: Vec<Frame>,
    loops: Vec<Loop>,
    parts: Value,
    suffixed: bool,
}

impl Key {
    /// Parse the canonical form only. A re-encoding that differs from the
    /// stored bytes is not the compiler's, and could otherwise give two keys
    /// one address.
    fn parse(checkpoint_id: &str) -> Option<Self> {
        let encoded = checkpoint_id.strip_prefix(V2_PREFIX)?;
        let mut decoder = serde_json::Deserializer::from_str(encoded).into_iter::<Tuple>();
        let tuple = decoder.next()?.ok()?;
        let end = decoder.byte_offset();
        if serde_json::to_string(&tuple).ok()? != encoded[..end] {
            return None;
        }
        let suffixed = attempt_suffix(&encoded[end..])?;
        let (kind, workflow, frames, loops, parts) = tuple;
        let loops = loops.unwrap_or_default();
        let loop_kinds = frames
            .iter()
            .flat_map(|frame| frame.2.iter().flatten())
            .chain(&loops)
            .all(|(kind, _, _)| matches!(kind.as_str(), "Split" | "While"));
        loop_kinds.then_some(Self {
            kind,
            workflow,
            frames,
            loops,
            parts,
            suffixed,
        })
    }

    /// The address segments of the key's position: its namespace levels and
    /// loop iterations, without the tag.
    fn position(&self) -> Vec<Value> {
        let mut segments = Vec::new();
        for (kind, workflow, loops, parts) in &self.frames {
            segments.push(json!(["wf", workflow]));
            segments.extend(loops.iter().flatten().map(loop_segment));
            segments.push(json!(["ns", kind, parts]));
        }
        segments.push(json!(["wf", self.workflow]));
        segments.extend(self.loops.iter().map(loop_segment));
        segments
    }

    /// The step a key belongs to: the second of its parts, after the scope.
    fn step(&self) -> Option<&str> {
        self.parts.as_array()?.get(1)?.as_str()
    }

    /// The position parts `[scope, step]` of this key's step.
    fn site(&self) -> Option<Value> {
        let parts = self.parts.as_array()?;
        let [scope, Value::String(step), ..] = parts.as_slice() else {
            return None;
        };
        Some(json!([scope, step]))
    }

    /// The step id of a result key (Agent, Split, While, EmbedWorkflow,
    /// AiAgent): its parts are exactly its position.
    fn result_step(&self) -> Option<&str> {
        match (self.kind.as_str(), self.parts.as_array()?.as_slice()) {
            ("agent" | "split" | "while" | "embed_workflow" | "ai_agent", [_, step]) => {
                step.as_str()
            }
            _ => None,
        }
    }

    /// The result a row that is not one belongs to, as that result key's kind
    /// and parts.
    fn owner(&self) -> Option<(&'static str, Value)> {
        self.ai_agent_row()
            .and_then(|_| self.site())
            .map(|site| ("ai_agent", site))
            .or_else(|| self.deadline_result())
    }

    /// The AiAgent step whose turn slot (`[scope, step, slot]`), model response
    /// (`[scope, step, turn]`) or memory summary (`[scope, step]`) this row is. The
    /// per-turn `ai_turn` snapshot is not one: it keeps its position-only
    /// address, since artifacts compiled before the slots replay through it.
    fn ai_agent_row(&self) -> Option<&str> {
        match (self.kind.as_str(), self.parts.as_array()?.as_slice()) {
            ("ai_turn_slot" | "ai_turn_response", [_, step, Value::Number(_)])
            | ("ai_summary", [_, step]) => step.as_str(),
            _ => None,
        }
    }

    /// The result a Split's, While's, EmbedWorkflow's or Agent's deadline row
    /// belongs to, as that result key's kind and parts: the kind names the
    /// owner's type, and the parts are the same position.
    fn deadline_result(&self) -> Option<(&'static str, Value)> {
        let result_kind = match self.kind.as_str() {
            "split-deadline" | "split-complete" => "split",
            "while-deadline" | "while-complete" => "while",
            "embed-deadline" => "embed_workflow",
            "agent-deadline" => "agent",
            _ => return None,
        };
        let [_, Value::String(_)] = self.parts.as_array()?.as_slice() else {
            return None;
        };
        Some((result_kind, self.parts.clone()))
    }

    fn tag(&self) -> Option<Value> {
        if self.result_step().is_some() {
            let tag = if self.suffixed { "own" } else { "base" };
            return Some(json!([tag, self.kind, self.parts]));
        }
        if self.suffixed {
            return None;
        }
        let (kind, parts) = self.owner()?;
        Some(json!(["own", kind, parts]))
    }

    /// A Split's or While's result closure: its own rows and every iteration
    /// it ran.
    fn loop_closure(&self) -> Option<ScopeClosure> {
        let loop_kind = match self.kind.as_str() {
            "split" => "Split",
            "while" => "While",
            _ => return None,
        };
        let step = self.result_step()?;
        self.closure(opened(encode(&json!([loop_kind, step]))), None)
    }

    /// A child-invoking result's closure: its own rows and the child's
    /// namespace.
    fn child_closure(&self) -> Option<ScopeClosure> {
        if !matches!(self.kind.as_str(), "agent" | "embed_workflow") {
            return None;
        }
        let step = self.result_step()?;
        self.closure(encode(&json!(["ns", "child", self.parts])), Some(step))
    }

    /// An AiAgent turn slot's closure: the step's own rows (the other slot,
    /// its model responses) and every tool call it dispatched.
    fn turn_closure(&self) -> Option<ScopeClosure> {
        if self.kind != "ai_turn_slot" || self.suffixed {
            return None;
        }
        let step = self.ai_agent_row()?;
        let site = self.site()?;
        self.closure_of(
            "ai_agent",
            &site,
            ai_agent_frames("tool-child", &site),
            Some(step),
        )
    }

    /// An AiAgent result's closure: its own rows (its last slot, its model
    /// responses, its memory summary) and every memory call it made.
    fn ai_agent_closure(&self) -> Option<ScopeClosure> {
        if self.kind != "ai_agent" {
            return None;
        }
        let step = self.result_step()?;
        self.closure(ai_agent_frames("agent-aux", &self.parts), Some(step))
    }

    /// The closure of this result key: its `own` rows, plus every address
    /// starting with the position followed by `inner`, which is the child
    /// namespace of `child_step` when there is one.
    fn closure(&self, inner: String, child_step: Option<&str>) -> Option<ScopeClosure> {
        if self.suffixed || self.result_step().is_none() {
            return None;
        }
        self.closure_of(&self.kind, &self.parts, inner, child_step)
    }

    /// The closure of the result `kind` and `parts` at this key's position.
    fn closure_of(
        &self,
        kind: &str,
        parts: &Value,
        inner: String,
        child_step: Option<&str>,
    ) -> Option<ScopeClosure> {
        let mut owned = self.position();
        owned.push(json!(["own", kind, parts]));
        let owned = bounded(encode(&owned))?;
        let inner = opened(encode(&self.position())) + &inner;
        Some(ScopeClosure {
            owned,
            inner,
            child_step: child_step.map(str::to_string),
        })
    }
}

/// A byte prefix of every frame marker of `kind` (`tool-child` or
/// `agent-aux`) an AiAgent step opens: their parts start with its position
/// `site` (`[scope, step]`).
fn ai_agent_frames(kind: &str, site: &Value) -> String {
    format!(r#"["ns",{},{}"#, encode(kind), opened(encode(site)))
}

/// `Some(true)` for a well-formed attempt suffix, `Some(false)` for none.
fn attempt_suffix(rest: &str) -> Option<bool> {
    if rest.is_empty() {
        return Some(false);
    }
    let counter = ATTEMPT_SUFFIXES
        .iter()
        .find_map(|suffix| rest.strip_prefix(suffix))?;
    let parsed: u32 = counter.parse().ok()?;
    (parsed.to_string() == counter).then_some(true)
}

fn loop_segment((kind, step, index): &Loop) -> Value {
    json!([kind, step, index])
}

fn encode<T: serde::Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("JSON values always encode")
}

/// An encoded non-empty array with its closing bracket replaced by a
/// separator: a prefix of the same array with more elements. Opening a
/// position makes room for one more segment; opening a loop segment matches
/// any of its iterations.
fn opened(mut encoded: String) -> String {
    debug_assert!(encoded.ends_with(']') && encoded != "[]");
    encoded.pop();
    encoded.push(',');
    encoded
}

fn bounded(address: String) -> Option<String> {
    (address.len() <= MAX_SCOPE_BYTES).then_some(address)
}

/// The least string greater than every string starting with `prefix`, in
/// byte order. Prefixes here end in an ASCII `,` or `]`.
fn byte_successor(prefix: &str) -> String {
    let mut bytes = prefix.as_bytes().to_vec();
    let last = bytes.pop().expect("closure prefixes are never empty");
    assert!(last < 0x7f, "closure prefixes end in an ASCII separator");
    bytes.push(last + 1);
    String::from_utf8(bytes).expect("bumping an ASCII byte keeps UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(kind: &str, workflow: &str, frames: Value, loops: Value, parts: Value) -> String {
        format!(
            "{V2_PREFIX}{}",
            json!([kind, workflow, frames, loops, parts])
        )
    }

    fn agent(step: &str, frames: Value, loops: Value) -> String {
        key("agent", "wf", frames, loops, json!([[], step]))
    }

    fn child(step: &str, loops: Value) -> Value {
        json!(["child", "wf", loops, [[], step]])
    }

    #[test]
    fn a_root_agent_result_is_tagged_with_its_step() {
        assert_eq!(
            scope(&agent("a", json!([]), json!([]))).unwrap(),
            r#"[["wf","wf"],["base","agent",[[],"a"]]]"#
        );
    }

    #[test]
    fn loop_iterations_follow_the_workflow_segment() {
        assert_eq!(
            scope(&agent("each", json!([]), json!([["Split", "items", 3]]))).unwrap(),
            r#"[["wf","wf"],["Split","items",3],["base","agent",[[],"each"]]]"#
        );
    }

    #[test]
    fn composite_results_are_tagged_with_their_key() {
        assert_eq!(
            scope(&key(
                "split",
                "wf",
                json!([]),
                json!([]),
                json!([[], "items"])
            ))
            .unwrap(),
            r#"[["wf","wf"],["base","split",[[],"items"]]]"#
        );
        assert_eq!(
            scope(&key(
                "embed_workflow",
                "wf",
                json!([]),
                json!([]),
                json!([[], "e"])
            ))
            .unwrap(),
            r#"[["wf","wf"],["base","embed_workflow",[[],"e"]]]"#
        );
    }

    #[test]
    fn a_child_namespace_sits_under_its_call_site() {
        let frames = json!([child("e", json!([["Split", "items", 3]]))]);
        assert_eq!(
            scope(&agent("c1", frames, json!([]))).unwrap(),
            r#"[["wf","wf"],["Split","items",3],["ns","child",[[],"e"]],["wf","wf"],["base","agent",[[],"c1"]]]"#
        );
    }

    #[test]
    fn keys_the_stdlib_emits_have_addresses() {
        // Literals asserted by the stdlib's own key tests.
        let cases = [
            (
                r#"runtara:v2:["wait","wf",[],[["While","a/::[]\"λ",0]],[[],"wait","instance"]]"#,
                r#"[["wf","wf"],["While","a/::[]\"λ",0]]"#,
            ),
            (
                r#"runtara:v2:["wait-instances","wf",[],null,[[],"wait"]]"#,
                r#"[["wf","wf"]]"#,
            ),
            (
                r#"runtara:v2:["state","wf",[],[],[[],"set"]]"#,
                r#"[["wf","wf"]]"#,
            ),
        ];
        for (id, address) in cases {
            assert_eq!(scope(id).as_deref(), Some(address), "{id}");
        }
    }

    #[test]
    fn attempt_rows_are_owned_by_their_step() {
        let result = agent("a", json!([]), json!([]));
        for suffix in ["::attempt::2", "::retry::3", "::retry_sleep::3"] {
            assert_eq!(
                scope(&format!("{result}{suffix}")).unwrap(),
                r#"[["wf","wf"],["own","agent",[[],"a"]]]"#,
                "{suffix}"
            );
        }
    }

    #[test]
    fn loop_and_embed_deadline_rows_are_owned_by_their_result() {
        let cases = [
            ("split-deadline", r#"["own","split",[[],"items"]]"#),
            ("split-complete", r#"["own","split",[[],"items"]]"#),
            ("while-deadline", r#"["own","while",[[],"items"]]"#),
            ("while-complete", r#"["own","while",[[],"items"]]"#),
            ("embed-deadline", r#"["own","embed_workflow",[[],"items"]]"#),
            ("agent-deadline", r#"["own","agent",[[],"items"]]"#),
        ];
        for (kind, tag) in cases {
            let id = key(kind, "wf", json!([]), json!([]), json!([[], "items"]));
            assert_eq!(
                scope(&id).unwrap(),
                format!(r#"[["wf","wf"],{tag}]"#),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_deadline_kind_that_names_no_owner_carries_its_position_only() {
        for kind in ["loop-deadline", "loop-complete", "deadline"] {
            let id = key(kind, "wf", json!([]), json!([]), json!([[], "s"]));
            assert_eq!(scope(&id).unwrap(), r#"[["wf","wf"]]"#, "{kind}");
        }
    }

    #[test]
    fn other_kinds_carry_their_position_only() {
        for kind in ["wait", "delay", "breakpoint", "state-local", "ai_turn"] {
            let id = key(
                kind,
                "wf",
                json!([]),
                json!([["While", "w", 0]]),
                json!(["s"]),
            );
            assert_eq!(
                scope(&id).unwrap(),
                r#"[["wf","wf"],["While","w",0]]"#,
                "{kind}"
            );
        }
    }

    #[test]
    fn keys_outside_the_canonical_grammar_have_no_address() {
        let result = agent("a", json!([]), json!([]));
        let rejected = [
            "wf::agent::utils::return-input::a::[0]".to_string(),
            "runtara:loop:v1:[\"loop-deadline\"]".to_string(),
            format!(
                "runtara:scope:v2:[{}]::agent::utils::x::a",
                child("e", json!([]))
            ),
            result.replace(r#"["agent","#, r#"[ "agent","#),
            format!("{result}::attempt::01"),
            format!("{result}::attempt::"),
            format!("{result}::other::1"),
            key(
                "agent",
                "wf",
                json!(["opaque-prefix"]),
                json!([]),
                json!([[], "a"]),
            ),
            key(
                "agent",
                "wf",
                json!([]),
                json!([["Loop", "x", 0]]),
                json!([[], "a"]),
            ),
            agent(&"x".repeat(MAX_SCOPE_BYTES), json!([]), json!([])),
        ];
        for id in rejected {
            assert_eq!(scope(&id), None, "{id}");
        }
    }

    #[test]
    fn only_composite_results_have_a_closure_rule() {
        let split = key(
            "split",
            "wf",
            json!([]),
            json!([["Split", "outer", 2]]),
            json!([[], "items"]),
        );
        let embed = key(
            "embed_workflow",
            "wf",
            json!([]),
            json!([]),
            json!([[], "e"]),
        );
        let call = agent("a", json!([]), json!([]));
        let repeat = key("while", "wf", json!([]), json!([]), json!([[], "w"]));
        assert_eq!(closure(&split), loop_closure(&split));
        assert_eq!(closure(&embed), child_closure(&embed));
        assert_eq!(closure(&call), child_closure(&call));
        assert_eq!(closure(&repeat), loop_closure(&repeat));
        for id in [&split, &embed, &call, &repeat] {
            assert!(closure(id).is_some(), "{id}");
        }
        for id in [
            format!("{split}::attempt::1"),
            key(
                "while-complete",
                "wf",
                json!([]),
                json!([]),
                json!([[], "w"]),
            ),
            format!("{embed}::retry_sleep::2"),
            format!("{call}::retry::3"),
            key(
                "split-complete",
                "wf",
                json!([]),
                json!([]),
                json!([[], "items"]),
            ),
            key(
                "embed-deadline",
                "wf",
                json!([]),
                json!([]),
                json!([[], "e"]),
            ),
            key(
                "agent-deadline",
                "wf",
                json!([]),
                json!([]),
                json!([[], "a"]),
            ),
            key(
                "wait",
                "wf",
                json!([]),
                json!([]),
                json!([[], "w", "instance"]),
            ),
            key("ai_turn", "wf", json!([]), json!([]), json!([[], "ai", 0])),
            key(
                "ai_turn_response",
                "wf",
                json!([]),
                json!([]),
                json!([[], "ai", 0]),
            ),
            key("ai_summary", "wf", json!([]), json!([]), json!([[], "ai"])),
            format!(
                "{}::attempt::1",
                key(
                    "ai_turn_slot",
                    "wf",
                    json!([]),
                    json!([]),
                    json!([[], "ai", 0])
                )
            ),
            key("state", "wf", json!([]), json!([]), json!([[], "set"])),
        ] {
            assert_eq!(closure(&id), None, "{id}");
        }
        for id in [
            key(
                "ai_turn_slot",
                "wf",
                json!([]),
                json!([]),
                json!([[], "ai", 1]),
            ),
            key("ai_agent", "wf", json!([]), json!([]), json!([[], "ai"])),
        ] {
            assert!(closure(&id).is_some(), "{id}");
        }
    }

    #[test]
    fn a_child_closure_names_its_step_and_a_loop_closure_none() {
        let split = key("split", "wf", json!([]), json!([]), json!([[], "items"]));
        let embed = key(
            "embed_workflow",
            "wf",
            json!([]),
            json!([]),
            json!([[], "e"]),
        );
        assert_eq!(loop_closure(&split).unwrap().child_step, None);
        assert_eq!(
            child_closure(&embed).unwrap().child_step.as_deref(),
            Some("e")
        );
        assert_eq!(
            child_closure(&agent("a", json!([]), json!([])))
                .unwrap()
                .child_step
                .as_deref(),
            Some("a")
        );
    }

    #[test]
    fn a_shared_child_namespace_is_kept_and_owned_rows_still_go() {
        let call = agent("x", json!([]), json!([]));
        let closure = child_closure(&call).unwrap();
        let child_row = scope(&agent("c1", json!([child("x", json!([]))]), json!([]))).unwrap();
        let retry = scope(&format!("{call}::retry::1")).unwrap();
        for (shared, deletes) in [
            (SharedChildSteps::unknown(), false),
            (SharedChildSteps::known(["x"]), false),
            (SharedChildSteps::known(["y"]), true),
            (SharedChildSteps::known::<&str>([]), true),
        ] {
            assert_eq!(closure.deletes_inner(&shared), deletes, "{shared:?}");
            assert_eq!(
                closure.covers_in(&child_row, &shared),
                deletes,
                "{shared:?}"
            );
            assert!(closure.covers_in(&retry, &shared), "{shared:?}");
        }
        let split = key("split", "wf", json!([]), json!([]), json!([[], "items"]));
        assert!(
            loop_closure(&split)
                .unwrap()
                .deletes_inner(&SharedChildSteps::unknown()),
            "a loop's iterations go whatever the run knows"
        );
    }

    #[test]
    fn an_agent_closure_keeps_its_tool_and_memory_calls() {
        // An AiAgent's tool calls and memory calls run under their own frames,
        // not the child namespace its result closes.
        let ai = agent("ai", json!([]), json!([]));
        let closure = child_closure(&ai).unwrap();
        for frame in [
            json!(["tool-child", "wf", [], [[], "ai", "lookup", 0]]),
            json!(["agent-aux", "wf", [], [[], "ai", "memory", "load-memory"]]),
        ] {
            let call = agent("ai", json!([frame]), json!([]));
            assert!(!closure.covers(&scope(&call).unwrap()), "{call}");
        }
    }

    fn ai_row(kind: &str, loops: Value, parts: Value) -> String {
        key(kind, "wf", json!([]), loops, parts)
    }

    /// A row an AiAgent's call `label` (a tool or a memory phase) writes under
    /// the frame `kind` the stdlib opens for it.
    fn ai_call_row(kind: &str, step: &str, loops: Value, label: &str) -> String {
        let frame = match kind {
            "tool-child" => json!(["tool-child", "wf", loops, [[], step, label, 0]]),
            _ => json!(["agent-aux", "wf", loops, [[], step, label]]),
        };
        agent("call", json!([frame]), json!([]))
    }

    #[test]
    fn an_ai_agents_rows_are_owned_by_its_result() {
        let loops = json!([["While", "w", 0]]);
        for (kind, parts) in [
            ("ai_turn_slot", json!([[], "ai", 0])),
            ("ai_turn_slot", json!([[], "ai", 1])),
            ("ai_turn_response", json!([[], "ai", 7])),
            ("ai_summary", json!([[], "ai"])),
        ] {
            assert_eq!(
                scope(&ai_row(kind, loops.clone(), parts)).unwrap(),
                r#"[["wf","wf"],["While","w",0],["own","ai_agent",[[],"ai"]]]"#,
                "{kind}"
            );
        }
        assert_eq!(
            scope(&ai_row("ai_agent", loops, json!([[], "ai"]))).unwrap(),
            r#"[["wf","wf"],["While","w",0],["base","ai_agent",[[],"ai"]]]"#
        );
    }

    #[test]
    fn a_turn_slot_closes_the_other_slot_the_responses_and_the_tool_calls() {
        let at = json!([["Split", "s", 1]]);
        let elsewhere = json!([["Split", "s", 2]]);
        let slot = ai_row("ai_turn_slot", at.clone(), json!([[], "ai", 1]));
        let closure = closure(&slot).unwrap();
        assert_eq!(closure.child_step.as_deref(), Some("ai"));

        let inside = [
            ai_row("ai_turn_slot", at.clone(), json!([[], "ai", 0])),
            ai_row("ai_turn_response", at.clone(), json!([[], "ai", 1])),
            ai_row("ai_turn_response", at.clone(), json!([[], "ai", 12])),
            ai_call_row("tool-child", "ai", at.clone(), "lookup"),
            // A workflow-agent tool's own rows, nested children included.
            agent(
                "deep",
                json!([
                    ["tool-child", "wf", at.clone(), [[], "ai", "lookup", 3]],
                    child("e", json!([["Split", "items", 0]]))
                ]),
                json!([]),
            ),
        ];
        // The slot itself is at the address it deletes; a store keeps the row
        // it records.
        assert!(closure.covers(&scope(&slot).unwrap()));
        let outside = [
            ai_row("ai_agent", at.clone(), json!([[], "ai"])),
            ai_row("ai_turn", at.clone(), json!([[], "ai", 1])),
            ai_row("ai_turn_slot", elsewhere.clone(), json!([[], "ai", 0])),
            ai_row("ai_turn_slot", at.clone(), json!([[], "ai2", 0])),
            ai_row("ai_turn_response", at.clone(), json!([[], "a", 1])),
            ai_call_row("tool-child", "ai", elsewhere, "lookup"),
            ai_call_row("tool-child", "ai2", at.clone(), "lookup"),
            ai_call_row("tool-child", "a", at.clone(), "lookup"),
            ai_call_row("agent-aux", "ai", at.clone(), "load-memory"),
            agent("ai", json!([]), at.clone()),
        ];
        for id in inside {
            assert!(closure.covers(&scope(&id).unwrap()), "should cover {id}");
        }
        for id in outside {
            assert!(!closure.covers(&scope(&id).unwrap()), "should keep {id}");
        }
    }

    #[test]
    fn an_ai_agent_result_closes_its_own_rows_and_its_memory_calls() {
        let at = json!([]);
        let result = ai_row("ai_agent", at.clone(), json!([[], "ai"]));
        let closure = closure(&result).unwrap();
        assert_eq!(closure.child_step.as_deref(), Some("ai"));

        let inside = [
            ai_row("ai_turn_slot", at.clone(), json!([[], "ai", 0])),
            ai_row("ai_turn_slot", at.clone(), json!([[], "ai", 1])),
            ai_row("ai_turn_response", at.clone(), json!([[], "ai", 3])),
            ai_row("ai_summary", at.clone(), json!([[], "ai"])),
            ai_call_row("agent-aux", "ai", at.clone(), "load-memory"),
            ai_call_row("agent-aux", "ai", at.clone(), "save-memory"),
            key(
                "agent-deadline",
                "wf",
                json!([["agent-aux", "wf", [], [[], "ai", "load-memory"]]]),
                json!([]),
                json!([[], "mem"]),
            ),
        ];
        let outside = [
            result.clone(),
            ai_row("ai_turn", at.clone(), json!([[], "ai", 1])),
            ai_row("ai_agent", at.clone(), json!([[], "ai2"])),
            ai_row("ai_summary", at.clone(), json!([[], "ai2"])),
            ai_call_row("agent-aux", "ai2", at.clone(), "load-memory"),
            ai_call_row("tool-child", "ai", at.clone(), "lookup"),
            ai_row(
                "ai_turn_slot",
                json!([["While", "w", 0]]),
                json!([[], "ai", 0]),
            ),
        ];
        for id in inside {
            assert!(closure.covers(&scope(&id).unwrap()), "should cover {id}");
        }
        for id in outside {
            assert!(!closure.covers(&scope(&id).unwrap()), "should keep {id}");
        }
    }

    #[test]
    fn a_shared_ai_agent_keeps_its_calls_and_still_drops_its_own_rows() {
        let slot = closure(&ai_row("ai_turn_slot", json!([]), json!([[], "ai", 0]))).unwrap();
        let result = closure(&ai_row("ai_agent", json!([]), json!([[], "ai"]))).unwrap();
        let other_slot = scope(&ai_row("ai_turn_slot", json!([]), json!([[], "ai", 1]))).unwrap();
        let tool = scope(&ai_call_row("tool-child", "ai", json!([]), "lookup")).unwrap();
        let memory = scope(&ai_call_row("agent-aux", "ai", json!([]), "load-memory")).unwrap();
        for (shared, deletes) in [
            (SharedChildSteps::unknown(), false),
            (SharedChildSteps::known(["ai"]), false),
            (SharedChildSteps::known(["other"]), true),
        ] {
            assert_eq!(slot.covers_in(&tool, &shared), deletes, "{shared:?}");
            assert_eq!(result.covers_in(&memory, &shared), deletes, "{shared:?}");
            assert!(slot.covers_in(&other_slot, &shared), "{shared:?}");
            assert!(result.covers_in(&other_slot, &shared), "{shared:?}");
        }
    }

    #[test]
    fn ai_agent_keys_the_stdlib_emits_have_addresses() {
        // Literals asserted by the stdlib's own key tests.
        let cases = [
            (
                r#"runtara:v2:["ai_turn_slot","wf",[],null,[[],"ai",1]]"#,
                r#"[["wf","wf"],["own","ai_agent",[[],"ai"]]]"#,
            ),
            (
                r#"runtara:v2:["ai_agent","wf",[],null,[[],"ai"]]"#,
                r#"[["wf","wf"],["base","ai_agent",[[],"ai"]]]"#,
            ),
            (
                r#"runtara:v2:["ai_summary","wf",[],null,[[],"ai"]]"#,
                r#"[["wf","wf"],["own","ai_agent",[[],"ai"]]]"#,
            ),
        ];
        for (id, address) in cases {
            assert_eq!(scope(id).as_deref(), Some(address), "{id}");
        }
        let slot = closure(cases[0].0).unwrap();
        let tool_row = r#"runtara:v2:["ai_turn_response","wf",[["tool-child","wf",null,[[],"ai","lookup",4]]],null,[[],"inner",1]]"#;
        assert!(slot.covers(&scope(tool_row).unwrap()), "{tool_row}");
    }

    #[test]
    fn a_loop_closure_covers_its_iterations_and_owned_rows_only() {
        let outer = json!([["Split", "s", 1]]);
        let split = key("split", "wf", json!([]), outer.clone(), json!([[], "t"]));
        let closure = loop_closure(&split).unwrap();

        let inside = [
            agent(
                "x",
                json!([]),
                json!([["Split", "s", 1], ["Split", "t", 0]]),
            ),
            agent(
                "x",
                json!([]),
                json!([["Split", "s", 1], ["Split", "t", 12]]),
            ),
            agent(
                "y",
                json!([child("e", json!([["Split", "s", 1], ["Split", "t", 4]]))]),
                json!([]),
            ),
            format!("{split}::attempt::1"),
            key(
                "split-deadline",
                "wf",
                json!([]),
                outer.clone(),
                json!([[], "t"]),
            ),
            key(
                "split-complete",
                "wf",
                json!([]),
                outer.clone(),
                json!([[], "t"]),
            ),
        ];
        let outside = [
            split.clone(),
            agent(
                "x",
                json!([]),
                json!([["Split", "s", 10], ["Split", "t", 0]]),
            ),
            agent(
                "x",
                json!([]),
                json!([["Split", "s", 1], ["Split", "t2", 0]]),
            ),
            agent(
                "x",
                json!([]),
                json!([["Split", "s", 1], ["While", "t", 0]]),
            ),
            agent("t", json!([]), outer.clone()),
            agent("sibling", json!([]), outer.clone()),
            key("split", "wf", json!([]), outer.clone(), json!([[], "t2"])),
            key(
                "split-deadline",
                "wf",
                json!([]),
                outer.clone(),
                json!([[], "t2"]),
            ),
            key(
                "while-deadline",
                "wf",
                json!([]),
                outer.clone(),
                json!([[], "t"]),
            ),
        ];
        for id in inside {
            assert!(closure.covers(&scope(&id).unwrap()), "should cover {id}");
        }
        for id in outside {
            assert!(!closure.covers(&scope(&id).unwrap()), "should keep {id}");
        }
    }

    #[test]
    fn a_while_closure_covers_its_iterations_and_owned_rows_only() {
        let outer = json!([["Split", "s", 1]]);
        let repeat = key("while", "wf", json!([]), outer.clone(), json!([[], "t"]));
        let closure = loop_closure(&repeat).unwrap();
        let iteration = |i: u64| json!([["Split", "s", 1], ["While", "t", i]]);
        let deadline =
            |kind: &str, step: &str| key(kind, "wf", json!([]), outer.clone(), json!([[], step]));

        let inside = [
            agent("x", json!([]), iteration(0)),
            agent("x", json!([]), iteration(999)),
            agent(
                "y",
                json!([]),
                json!([["Split", "s", 1], ["While", "t", 3], ["Split", "inner", 2]]),
            ),
            agent("z", json!([child("e", iteration(4))]), json!([])),
            key(
                "state-local",
                "wf",
                json!([]),
                iteration(5),
                json!([[], "set"]),
            ),
            deadline("while-deadline", "t"),
            deadline("while-complete", "t"),
        ];
        let outside = [
            repeat.clone(),
            agent(
                "x",
                json!([]),
                json!([["Split", "s", 2], ["While", "t", 0]]),
            ),
            agent(
                "x",
                json!([]),
                json!([["Split", "s", 1], ["While", "t2", 0]]),
            ),
            agent(
                "x",
                json!([]),
                json!([["Split", "s", 1], ["Split", "t", 0]]),
            ),
            agent("t", json!([]), outer.clone()),
            key("split", "wf", json!([]), outer.clone(), json!([[], "t"])),
            deadline("while-deadline", "t2"),
            deadline("split-deadline", "t"),
        ];
        for id in inside {
            assert!(closure.covers(&scope(&id).unwrap()), "should cover {id}");
        }
        for id in outside {
            assert!(!closure.covers(&scope(&id).unwrap()), "should keep {id}");
        }
    }

    #[test]
    fn a_child_closure_covers_its_namespace_and_owned_rows_only() {
        let call = agent("e", json!([]), json!([["Split", "s", 2]]));
        let closure = child_closure(&call).unwrap();
        let site = json!([["Split", "s", 2]]);
        let inside = [
            agent("c1", json!([child("e", site.clone())]), json!([])),
            agent(
                "c2",
                json!([child("e", site.clone())]),
                json!([["Split", "inner", 7]]),
            ),
            agent(
                "deep",
                json!([child("e", site.clone()), child("e2", json!([]))]),
                json!([]),
            ),
            format!("{call}::retry_sleep::2"),
            // Its deadline row has its position, so it is the call's own.
            key(
                "agent-deadline",
                "wf",
                json!([]),
                site.clone(),
                json!([[], "e"]),
            ),
        ];
        let outside = [
            call.clone(),
            agent(
                "c1",
                json!([child("e", json!([["Split", "s", 3]]))]),
                json!([]),
            ),
            agent("c1", json!([child("e2", site.clone())]), json!([])),
            agent("e", json!([]), json!([["Split", "s", 3]])),
        ];
        for id in inside {
            assert!(closure.covers(&scope(&id).unwrap()), "should cover {id}");
        }
        for id in outside {
            assert!(!closure.covers(&scope(&id).unwrap()), "should keep {id}");
        }
    }

    #[test]
    fn an_embed_closure_covers_its_child_attempts_and_deadline() {
        let site = json!([["Split", "s", 2]]);
        let call = key(
            "embed_workflow",
            "wf",
            json!([]),
            site.clone(),
            json!([[], "e"]),
        );
        let closure = child_closure(&call).unwrap();
        for id in [
            agent("c1", json!([child("e", site.clone())]), json!([])),
            format!("{call}::attempt::1"),
            key(
                "embed-deadline",
                "wf",
                json!([]),
                site.clone(),
                json!([[], "e"]),
            ),
        ] {
            assert!(closure.covers(&scope(&id).unwrap()), "should cover {id}");
        }
        assert!(!closure.covers(&scope(&call).unwrap()));
    }

    #[test]
    fn a_childs_local_state_rows_go_with_its_caller() {
        // A child keeps its state locally and checkpoints each SetState and
        // GetState under its own namespace, so the caller's result closes them
        // with the rest of the child's rows.
        let state = |kind: &str, frames: Value, loops: Value, step: &str| {
            key(kind, "wf", frames, loops, json!([step]))
        };
        let embed = key(
            "embed_workflow",
            "wf",
            json!([]),
            json!([]),
            json!([[], "e"]),
        );
        let workflow_agent = key("agent", "wf", json!([]), json!([]), json!([[], "e"]));
        for call in [embed, workflow_agent] {
            let closure = child_closure(&call).unwrap();
            for id in [
                state(
                    "state-local",
                    json!([child("e", json!([]))]),
                    json!([]),
                    "s1",
                ),
                state(
                    "state-read-local",
                    json!([child("e", json!([]))]),
                    json!([]),
                    "g",
                ),
                state(
                    "state-local",
                    json!([child("e", json!([]))]),
                    json!([["While", "w", 4]]),
                    "s2",
                ),
                state(
                    "state-local",
                    json!([child("e", json!([])), child("inner", json!([]))]),
                    json!([]),
                    "s3",
                ),
            ] {
                assert!(
                    closure.covers(&scope(&id).unwrap()),
                    "{call} should cover {id}"
                );
            }
            for id in [
                state("state-read", json!([]), json!([]), "g"),
                state(
                    "state-local",
                    json!([child("other", json!([]))]),
                    json!([]),
                    "s1",
                ),
            ] {
                assert!(
                    !closure.covers(&scope(&id).unwrap()),
                    "{call} should keep {id}"
                );
            }
        }
    }

    #[test]
    fn closures_only_come_from_their_own_result_kinds() {
        let split = key("split", "wf", json!([]), json!([]), json!([[], "s"]));
        let embed = key(
            "embed_workflow",
            "wf",
            json!([]),
            json!([]),
            json!([[], "s"]),
        );
        assert!(loop_closure(&agent("s", json!([]), json!([]))).is_none());
        assert!(loop_closure(&embed).is_none());
        assert!(child_closure(&split).is_none());
        assert!(
            child_closure(&key(
                "wait",
                "wf",
                json!([]),
                json!([]),
                json!([[], "s", "i"])
            ))
            .is_none()
        );
    }

    #[test]
    fn a_suffixed_key_closes_nothing() {
        let split = key("split", "wf", json!([]), json!([]), json!([[], "s"]));
        assert_eq!(loop_closure(&format!("{split}::attempt::1")), None);
        assert_eq!(child_closure(&format!("{split}::attempt::1")), None);
    }

    #[test]
    fn a_step_reusing_another_steps_id_keeps_its_rows() {
        // An onWait branch may reuse a main-graph step id at the same loop
        // position; its graph scope tells them apart. Recording the main step
        // names its own rows only: not the onWait step's result, attempts,
        // deadline or child namespace.
        let main = agent("x", json!([]), json!([]));
        let on_wait_scope = json!([["onWait", "w"]]);
        let on_wait = key(
            "agent",
            "wf",
            json!([]),
            json!([]),
            json!([on_wait_scope, "x"]),
        );
        let closure = child_closure(&main).unwrap();
        for id in [
            on_wait.clone(),
            format!("{on_wait}::attempt::1"),
            format!("{on_wait}::retry::2"),
            key(
                "agent-deadline",
                "wf",
                json!([]),
                json!([]),
                json!([on_wait_scope, "x"]),
            ),
            agent(
                "c1",
                json!([["child", "wf", [], [on_wait_scope, "x"]]]),
                json!([]),
            ),
        ] {
            assert!(!closure.covers(&scope(&id).unwrap()), "should keep {id}");
        }
        assert!(closure.covers(&scope(&format!("{main}::retry::2")).unwrap()));
        let main_child = agent("c1", json!([child("x", json!([]))]), json!([]));
        assert!(closure.covers(&scope(&main_child).unwrap()));
    }

    #[test]
    fn a_tool_child_running_another_workflow_never_matches_its_caller() {
        // A workflow-agent tool child shares the caller's tool-child namespace
        // while running its own workflow id.
        let frame = json!([["tool-child", "caller", [], [[], "ai", "lookup", 0]]]);
        let caller_row = key(
            "agent-deadline",
            "caller",
            frame.clone(),
            json!([["Split", "items", 3]]),
            json!([[], "x"]),
        );
        let child_split = key(
            "split",
            "child",
            frame.clone(),
            json!([]),
            json!([[], "items"]),
        );
        let child_step = key("agent", "child", frame, json!([]), json!([[], "x"]));
        let caller = scope(&caller_row).unwrap();
        assert!(!loop_closure(&child_split).unwrap().covers(&caller));
        assert!(!child_closure(&child_step).unwrap().covers(&caller));
    }

    #[test]
    fn escaped_step_ids_keep_their_own_scope() {
        for step in [r#"a"b"#, r"a\b", "ünï", "a,b]"] {
            let split = key("split", "wf", json!([]), json!([]), json!([[], step]));
            let closure = loop_closure(&split).unwrap();
            let item = agent("x", json!([]), json!([["Split", step, 0]]));
            let other = agent("x", json!([]), json!([["Split", format!("{step}x"), 0]]));
            assert!(closure.covers(&scope(&item).unwrap()), "{step}");
            assert!(!closure.covers(&scope(&other).unwrap()), "{step}");
        }
    }

    #[test]
    fn inner_bounds_select_exactly_the_prefixed_addresses() {
        let split = key("split", "wf", json!([]), json!([]), json!([[], "s"]));
        let closure = loop_closure(&split).unwrap();
        let (low, high) = closure.inner_bounds();
        let candidates = [
            agent("x", json!([]), json!([["Split", "s", 0]])),
            agent("x", json!([]), json!([["Split", "s", 99]])),
            agent("x", json!([]), json!([["Split", "s2", 0]])),
            agent("x", json!([]), json!([["Split", "r", 0]])),
            agent("x", json!([]), json!([])),
            split.clone(),
        ];
        for id in candidates {
            let address = scope(&id).unwrap();
            let in_range = low <= address.as_str() && address.as_str() < high.as_str();
            assert_eq!(
                in_range,
                closure.covers(&address) && address != closure.owned,
                "{id}"
            );
        }
    }

    #[test]
    fn root_step_id_extracts_step_across_all_key_shapes() {
        assert_eq!(
            root_step_id(&agent("step_one", json!([]), json!([]))).as_deref(),
            Some("step_one")
        );
        assert_eq!(
            root_step_id(&format!(
                "{}::attempt::2",
                agent("step_two", json!([]), json!([]))
            ))
            .as_deref(),
            Some("step_two")
        );
        assert_eq!(
            root_step_id(&format!(
                "{}::retry_sleep::1",
                agent("step_two", json!([]), json!([]))
            ))
            .as_deref(),
            Some("step_two")
        );
        assert_eq!(
            root_step_id(&key(
                "delay",
                "wf",
                json!([]),
                json!([]),
                json!([[], "sleep_step"])
            ))
            .as_deref(),
            Some("sleep_step")
        );
        assert_eq!(
            root_step_id(&key(
                "wait",
                "wf",
                json!([]),
                json!([]),
                json!([[], "review", "inst-1"])
            ))
            .as_deref(),
            Some("review")
        );
        assert_eq!(
            root_step_id(&key(
                "wait_tool",
                "wf",
                json!([]),
                json!([]),
                json!([[], "ai_step", "inst-1", "lbl", 0])
            ))
            .as_deref(),
            Some("ai_step")
        );
        assert_eq!(
            root_step_id(&key(
                "ai_turn_slot",
                "wf",
                json!([]),
                json!([]),
                json!([[], "ai_step", 0])
            ))
            .as_deref(),
            Some("ai_step")
        );
        assert_eq!(
            root_step_id(&key(
                "agent-deadline",
                "wf",
                json!([]),
                json!([]),
                json!([[], "step_two"])
            ))
            .as_deref(),
            Some("step_two")
        );
        assert_eq!(
            root_step_id(&agent(
                "inner",
                json!([]),
                json!([["Split", "loop_step", 2]])
            ))
            .as_deref(),
            Some("loop_step")
        );
        assert_eq!(
            root_step_id(&agent(
                "child_step",
                json!([child("embed_step", json!([]))]),
                json!([])
            ))
            .as_deref(),
            Some("embed_step")
        );
        assert_eq!(
            root_step_id(&agent(
                "child_step",
                json!([child("embed_step", json!([["While", "outer_loop", 1]]))]),
                json!([])
            ))
            .as_deref(),
            Some("outer_loop")
        );
        assert_eq!(
            root_step_id(&agent(
                "tool",
                json!([["tool-child", "wf", [], [[], "ai_step", "lookup", 0]]]),
                json!([])
            ))
            .as_deref(),
            Some("ai_step")
        );
        assert_eq!(root_step_id("legacy-v1-key"), None);
    }

    #[test]
    fn state_checkpoint_kind_and_hash_detect_root_loop_and_local_state() {
        let root_state = key("state", "wf", json!([]), json!([]), json!([[], "set_a"]));
        let loop_state = key(
            "state",
            "wf",
            json!([]),
            json!([["While", "loop_step", 2]]),
            json!([[], "inner_set"]),
        );
        let local_state = key(
            "state-local",
            "wf",
            json!([child("embed_step", json!([]))]),
            json!([]),
            json!([[], "child_set"]),
        );
        let agent_cp = agent("step1", json!([]), json!([]));

        assert!(is_state_checkpoint_kind(&root_state));
        assert!(is_state_checkpoint_kind(&loop_state));
        assert!(is_state_checkpoint_kind(&local_state));
        assert!(!is_state_checkpoint_kind(&agent_cp));
        assert!(!is_state_checkpoint_kind("not-a-v2-key"));

        let h = state_operation_id_hash(&loop_state);
        assert_eq!(h.len(), 64);
        assert!(h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    }

    #[test]
    fn duplicate_step_id_disambiguation_matches_by_step_id_and_loop_path() {
        use crate::persistence::RetryStepTarget;

        let root_dup = key("state", "wf", json!([]), json!([]), json!([[], "dup"]));
        let split_root = key("split", "wf", json!([]), json!([]), json!([[], "split_1"]));
        let split_dup = key(
            "state",
            "wf",
            json!([]),
            json!([["Split", "split_1", 0]]),
            json!([[], "dup"]),
        );
        let nested_dup = key(
            "state",
            "wf",
            json!([]),
            json!([["Split", "split_1", 0], ["While", "while_1", 2]]),
            json!([[], "dup"]),
        );

        assert_eq!(
            step_id_and_loop_path(&root_dup),
            Some(("dup".to_string(), vec![]))
        );
        assert_eq!(
            step_id_and_loop_path(&split_dup),
            Some((
                "dup".to_string(),
                vec![("Split".to_string(), "split_1".to_string())]
            ))
        );
        assert_eq!(
            step_id_and_loop_path(&nested_dup),
            Some((
                "dup".to_string(),
                vec![
                    ("Split".to_string(), "split_1".to_string()),
                    ("While".to_string(), "while_1".to_string()),
                ]
            ))
        );

        // Retrying from split_1 targets split_1 + subgraph dup, NEVER root dup.
        let targets = vec![
            RetryStepTarget {
                step_id: "split_1".to_string(),
                loop_path: vec![],
            },
            RetryStepTarget {
                step_id: "dup".to_string(),
                loop_path: vec![("Split".to_string(), "split_1".to_string())],
            },
        ];
        assert!(!checkpoint_matches_targets(&root_dup, &targets));
        assert!(checkpoint_matches_targets(&split_root, &targets));
        assert!(checkpoint_matches_targets(&split_dup, &targets));
        assert!(checkpoint_matches_targets(&nested_dup, &targets));

        // Scope ID matching for both `sc_...` and `...:N` formats.
        let split_path = vec![("Split".to_string(), "split_1".to_string())];
        let nested_path = vec![
            ("Split".to_string(), "split_1".to_string()),
            ("While".to_string(), "while_1".to_string()),
        ];
        assert!(scope_id_matches_loop_path(
            "sc_split_1_0",
            &split_path,
            None,
            None
        ));
        assert!(scope_id_matches_loop_path(
            "split_1:0",
            &split_path,
            None,
            None
        ));
        assert!(!scope_id_matches_loop_path(
            "sc_split_1_0_while_1_2",
            &split_path,
            None,
            None
        ));
        assert!(scope_id_matches_loop_path(
            "sc_split_1_0_while_1_2",
            &nested_path,
            None,
            None
        ));
        assert!(scope_id_matches_loop_path(
            "split_1:0/while_1:2",
            &nested_path,
            None,
            None
        ));
        assert!(scope_id_passes_through_target(
            "sc_split_1_0_while_1_2",
            &targets[0],
            None,
            None
        ));
        assert!(!scope_id_passes_through_target(
            "sc_other_0",
            &targets[0],
            None,
            None
        ));
    }

    #[test]
    fn scope_id_prefix_and_underscore_ambiguity_is_rejected() {
        use crate::persistence::RetryStepTarget;
        use std::collections::HashMap;

        let step_target = RetryStepTarget {
            step_id: "step".to_string(),
            loop_path: vec![],
        };

        // Without scope_enter ancestry: "sc_step_1_0" has suffix "_0" after "step_1",
        // which cannot be a nested child loop under "step".
        assert!(!scope_id_passes_through_target(
            "sc_step_1_0",
            &step_target,
            None,
            None
        ));
        assert!(!scope_id_passes_through_target(
            "sc_step_1_0_while_2_1",
            &step_target,
            None,
            None
        ));
        // Legitimate nested loop under "step" still passes through.
        assert!(scope_id_passes_through_target(
            "sc_step_0_while_1_2",
            &step_target,
            None,
            None
        ));

        // With scope_enter ancestry: explicit owner "step_1" must never fall back to
        // string-prefix matching against "step".
        let parents_step_1 = HashMap::from([("sc_step_1_0".to_string(), None)]);
        let steps_step_1 = HashMap::from([("sc_step_1_0".to_string(), "step_1".to_string())]);
        assert!(!scope_id_passes_through_target(
            "sc_step_1_0",
            &step_target,
            Some(&parents_step_1),
            Some(&steps_step_1),
        ));

        // With scope_enter ancestry: "sc_a_1_b_0" owned by single Split "a_1_b"
        // must NOT match [("Split", "a"), ("While", "b")].
        let parents_ab = HashMap::from([("sc_a_1_b_0".to_string(), None)]);
        let steps_ab = HashMap::from([("sc_a_1_b_0".to_string(), "a_1_b".to_string())]);
        let nested_ab_path = vec![
            ("Split".to_string(), "a".to_string()),
            ("While".to_string(), "b".to_string()),
        ];
        assert!(!scope_id_matches_loop_path(
            "sc_a_1_b_0",
            &nested_ab_path,
            Some(&parents_ab),
            Some(&steps_ab),
        ));
        // While genuine nested Split("a") -> While("b") provenance matches.
        let parents_real_ab = HashMap::from([
            ("sc_a_1".to_string(), None),
            ("sc_a_1_b_0".to_string(), Some("sc_a_1".to_string())),
        ]);
        let steps_real_ab = HashMap::from([
            ("sc_a_1".to_string(), "a".to_string()),
            ("sc_a_1_b_0".to_string(), "b".to_string()),
        ]);
        assert!(scope_id_matches_loop_path(
            "sc_a_1_b_0",
            &nested_ab_path,
            Some(&parents_real_ab),
            Some(&steps_real_ab),
        ));
    }

    /// A workflow compiled to a module records under keys of its plug's,
    /// each with the place of the record among the workflow's steps: a
    /// step's outcome closes what was recorded inside the step on its pass,
    /// and nothing else.
    #[test]
    fn a_module_s_step_outcome_closes_what_was_recorded_inside_the_step() {
        // The mapping form 1, whose items' steps are 2 (a call, with its
        // site 0 and a retry's delay at site 1) and 3.
        let form = "g/1@m:1=";
        let closed = closure(form).expect("a step's outcome closes its step");
        assert_eq!(scope(form).as_deref(), Some("m:1="));
        for inside in [
            "g/2/0@m:1/2.0=",
            "e/0/0/1@m:1/2.0/e0.0.1",
            "lisp/delay/1/0/0@m:1/2.0/delay1.0.0",
            "g/3/7@m:1/3.7=",
            "lisp/state/2.0/w3@m:1/2.0/state3",
        ] {
            let address = scope(inside).expect("a module's record has an address");
            assert!(closed.covers(&address), "{inside}");
        }
        // What is outside it, and the form on another pass of a loop around
        // it, are kept.
        for outside in ["g/0@m:0=", "e/9@m:e9", "g/10@m:10=", "g/1/1@m:5.1/1.1="] {
            let address = scope(outside).expect("a module's record has an address");
            assert!(!closed.covers(&address), "{outside}");
        }
        // An effect's outcome closes nothing, and a key with no address has
        // none, as before.
        assert_eq!(closure("e/0/0/1@m:1/2.0/e0.0.1"), None);
        assert_eq!(scope("g/1"), None);
        assert_eq!(module_key(form), "g/1");
        assert_eq!(module_key("g/1"), "g/1");
        let (low, high) = closed.inner_bounds();
        assert!(low < "m:1/2.0=" && "m:1/2.0=" < high.as_str());
    }
}
