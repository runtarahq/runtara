// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Durability keys: the names a run's durable records are stored under.
//!
//! A key says which step left a record, on which pass of each loop around it, and which of
//! the step's records it is. This crate is the one place keys are built and read. It has no
//! dependencies, so a store, a server and a runtime module can all use it.
//!
//! # The grammar
//!
//! ```text
//! key     = [path] ["_" record]        ; at least one of the two
//! path    = frame *("." frame)          ; outermost step first
//! frame   = step-id *("~" pass)         ; a step, and the pass it is on, per loop level
//! pass    = 1*DIGIT
//! record  = kind [1*DIGIT]              ; which record of the frame's step
//! kind    = 1*2(%x61-7A)                ; one or two lowercase letters
//! step-id = 1*64 ( %x61-7A / %x30-39 / "-" )
//! ```
//!
//! A number is written without leading zeros, so each record has one key. The characters
//! are `a-z`, `0-9`, `-`, `.`, `~` and `_`: RFC 3986's unreserved set, lowercase. A key
//! never needs percent-encoding, in a URL, a header, a file name or a log.
//!
//! Examples:
//!
//! | Record | Key |
//! |---|---|
//! | Step `charge`'s result, at the root | `charge` |
//! | Its retry attempt 2 | `charge_a2` |
//! | Step `charge` in pass 3 of loop `each-order` | `each-order~3.charge` |
//! | Effect site 7 of step `charge` on that pass | `each-order~3.charge_e7` |
//! | Effect site 4, outside any step | `_e4` |
//! | A child workflow's step `send`, run in place by step `notify` | `notify.send` |
//! | The run's capture, where it last suspended | `_c` |
//!
//! The record kinds are [`Kind`]'s table.
//!
//! # From a place to a key
//!
//! The compiler gives every step a group, and every effect call a site. A hook is called
//! with a place: a group's or a site's id, and a path with one entry for each loop,
//! mapping form and parallel form around it, outermost first. The program's tables say,
//! for each group, its step ID and the group around it (`parent`). For each group and each
//! site, they say what each entry of its path is: an [`Entry`]. [`group_key`] and
//! [`site_key`] read them through [`Tables`].
//!
//! - The frames are the steps around the place, outermost first, from the parent chain.
//! - An [`Entry::Pass`] is a pass of the step that counts it, always a step around the
//!   place: a loop or a mapping form is always some step's. A site on pass 3 of its step's
//!   loop is `step~3_e7`.
//! - An [`Entry::Branch`] is left out. A parallel form's body is always a step of its own,
//!   named after the body (in Runtara Lisp, the future's binding), directly inside it: the
//!   futures `orders` and `customers` of step `x` are `x.orders` and `x.customers`. Their
//!   names tell the bodies apart, so reordering them changes no key.
//! - Nothing is guessed. A group's path is its parent's, then passes of the parent's loops,
//!   then at most the parallel body it is the step of. A site's is its group's, then passes
//!   of the group's loops. A hook's path has exactly the place's entries. Tables that break
//!   this are refused.
//! - A group's own result has no record. A site's outcome is the record `e<ordinal>`, and
//!   only a site's.
//! - A record of the run itself has no frames: [`run_key`]. No group's or site's key is one,
//!   and no step's range takes one in, so a store that drops a step's records keeps it.
//!
//! [`check_tables`] checks a program's tables whole: the above for every group and site,
//! and that steps directly inside one group have distinct IDs and sites inside one group
//! distinct ordinals. Tables that pass give every place a key of its own.
//!
//! A key names steps by ID. The only numbers in it are passes and the effect site, so the
//! same step at the same place has the same keys in a new version of the workflow.
//!
//! # Prefix ranges
//!
//! Everything a step leaves is under its frame path, and the separators never occur in a
//! step ID. So a byte prefix ending in a separator never matches a sibling such as
//! `each-order-2`:
//!
//! - [`own_records`]: the step's records, `X_`;
//! - [`inside`]: everything inside the step, `X.` and `X~`;
//! - [`pass`]: everything inside one pass, `X~3.`, `X~3~` and `X~3_`.

use std::fmt;
use std::str::FromStr;

pub mod codec;
pub mod order;
pub mod places;

pub use order::{KeyOrd, OrderGroup, OrderPass, OrderSite, OrderTables, PassMode, compare};

/// The longest step ID, in characters.
pub const MAX_STEP_ID_LEN: usize = 64;

/// Why a text is not a step ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepIdError {
    Empty,
    /// Longer than [`MAX_STEP_ID_LEN`]: how long it is, in characters.
    TooLong(usize),
    /// A character outside `a-z`, `0-9` and `-`, and its byte offset.
    Character {
        at: usize,
        found: char,
    },
}

impl fmt::Display for StepIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "a step ID is empty"),
            Self::TooLong(len) => write!(
                f,
                "a step ID has {len} characters, more than {MAX_STEP_ID_LEN}"
            ),
            Self::Character { found, .. } => write!(
                f,
                "a step ID holds `{found}`: only lowercase letters, digits and `-` are allowed"
            ),
        }
    }
}

impl std::error::Error for StepIdError {}

/// Why a key could not be read or built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// The text is not a key. Says why.
    Syntax(String),
    /// A frame's step ID breaks the rule.
    StepId(StepIdError),
    /// The tables do not describe the place. Says how.
    Tables(String),
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(why) => write!(f, "not a durability key: {why}"),
            Self::StepId(error) => write!(f, "{error}"),
            Self::Tables(why) => write!(f, "the tables do not describe the place: {why}"),
        }
    }
}

impl std::error::Error for KeyError {}

impl From<StepIdError> for KeyError {
    fn from(error: StepIdError) -> Self {
        Self::StepId(error)
    }
}

fn allowed(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
}

/// Check a step ID: `a-z`, `0-9` and `-`, 1 to [`MAX_STEP_ID_LEN`] characters.
///
/// Whether it is one is decided by [`places::valid_step_id`], which is verified; only the
/// reason it is not is worked out here.
pub fn validate_step_id(id: &str) -> Result<(), StepIdError> {
    if places::valid_step_id(id.as_bytes()) {
        return Ok(());
    }
    if id.is_empty() {
        return Err(StepIdError::Empty);
    }
    if let Some((at, found)) = id.char_indices().find(|(_, c)| !allowed(*c)) {
        return Err(StepIdError::Character { at, found });
    }
    Err(StepIdError::TooLong(id.len()))
}

/// A name made into a step ID: lowercased, each run of other characters made one `-`, a
/// `-` at either end dropped, and cut to [`MAX_STEP_ID_LEN`]. `valid?` becomes `valid` and
/// `order_total` becomes `order-total`. `None` when nothing is left.
pub fn normalize_step_id(name: &str) -> Option<String> {
    let mut id = String::with_capacity(name.len());
    let mut run = false;
    for c in name.chars().map(|c| c.to_ascii_lowercase()) {
        if allowed(c) {
            id.push(c);
            run = false;
        } else if !run {
            id.push('-');
            run = true;
        }
    }
    let id = cut(id.trim_matches('-'), MAX_STEP_ID_LEN);
    (!id.is_empty()).then(|| id.to_string())
}

/// `id` cut to at most `len` bytes, with no `-` left at its end. `id` is ASCII.
fn cut(id: &str, len: usize) -> &str {
    id[..id.len().min(len)].trim_end_matches('-')
}

/// The `n`th step ID made from `base`: `base-n`, with `base` cut so the whole stays within
/// [`MAX_STEP_ID_LEN`]. For a synthetic ID (`call-1`) and a second step that asks for an ID
/// already taken (`order-2`). `base` is a step ID.
pub fn numbered_step_id(base: &str, n: usize) -> String {
    let suffix = format!("-{n}");
    let base = cut(base, MAX_STEP_ID_LEN.saturating_sub(suffix.len()));
    format!("{base}{suffix}")
}

/// Whether a record carries a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Number {
    Never,
    Optional,
    Always,
}

macro_rules! kinds {
    ($($(#[$doc:meta])* $variant:ident = $letters:literal, $number:ident;)*) => {
        /// The kinds of record a step leaves beside its result. This is the only list:
        /// a new kind takes letters no other kind has.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Kind {
            $($(#[$doc])* $variant,)*
        }

        impl Kind {
            /// Every kind.
            pub const ALL: &'static [Kind] = &[$(Kind::$variant),*];

            /// The letters the kind is written with.
            pub const fn letters(self) -> &'static str {
                match self {
                    $(Kind::$variant => $letters,)*
                }
            }

            /// Whether its records carry a number.
            pub const fn number(self) -> Number {
                match self {
                    $(Kind::$variant => Number::$number,)*
                }
            }
        }
    };
}

kinds! {
    /// `e<site>`: an effect's outcome at a site.
    Effect = "e", Always;
    /// `a<n>`: retry attempt `n`'s result.
    Attempt = "a", Always;
    /// `z<n>`: the durable sleep before retry `n`.
    RetrySleep = "z", Always;
    /// `r<n>`: retry record `n`.
    Retry = "r", Always;
    /// `d`: a composite step's deadline row.
    Deadline = "d", Never;
    /// `w`, `w<n>`: a wait, and a wait for instance `n`.
    Wait = "w", Optional;
    /// `s`: a state write.
    State = "s", Never;
    /// `l`: a delay.
    Delay = "l", Never;
    /// `t<n>`: an AI agent's turn slot `n`.
    Turn = "t", Always;
    /// `p<n>`: an AI agent's model response for turn `n`.
    Response = "p", Always;
    /// `m`: an AI agent's memory summary.
    Memory = "m", Never;
    /// `c`: the run's capture, its state where it last suspended. A record of the run:
    /// [`run_key`].
    Capture = "c", Never;
}

impl Kind {
    /// The kind written with `letters`.
    pub fn from_letters(letters: &str) -> Option<Kind> {
        Kind::ALL.iter().copied().find(|k| k.letters() == letters)
    }
}

/// Which record of a step a key names, beside its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Record {
    kind: Kind,
    number: Option<u32>,
}

impl Record {
    /// A record of `kind`, with a number where the kind has one.
    pub fn new(kind: Kind, number: Option<u32>) -> Result<Self, KeyError> {
        match (kind.number(), number) {
            (Number::Never, Some(_)) => Err(KeyError::Syntax(format!(
                "a `{}` record has no number",
                kind.letters()
            ))),
            (Number::Always, None) => Err(KeyError::Syntax(format!(
                "a `{}` record has a number",
                kind.letters()
            ))),
            _ => Ok(Self { kind, number }),
        }
    }

    /// An effect's outcome at `site`.
    pub fn effect(site: u32) -> Self {
        Self {
            kind: Kind::Effect,
            number: Some(site),
        }
    }

    pub fn kind(self) -> Kind {
        self.kind
    }

    pub fn number(self) -> Option<u32> {
        self.number
    }
}

impl Record {
    fn raw(self) -> codec::RawRecord {
        codec::RawRecord {
            letters: self.kind.letters().as_bytes().to_vec(),
            number: self.number,
        }
    }
}

/// Text the codec wrote: only the key's characters, which are ASCII.
fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).expect("a key's text is ASCII")
}

impl fmt::Display for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = Vec::new();
        codec::encode_record(&self.raw(), &mut out);
        f.write_str(&text(out))
    }
}

/// A step, and the pass it is on for each loop level it counts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Frame {
    step_id: String,
    passes: Vec<u32>,
}

impl Frame {
    pub fn new(step_id: impl Into<String>, passes: Vec<u32>) -> Result<Self, KeyError> {
        let step_id = step_id.into();
        validate_step_id(&step_id)?;
        Ok(Self { step_id, passes })
    }

    pub fn step_id(&self) -> &str {
        &self.step_id
    }

    pub fn passes(&self) -> &[u32] {
        &self.passes
    }

    fn raw(&self) -> codec::RawFrame {
        codec::RawFrame {
            step_id: self.step_id.as_bytes().to_vec(),
            passes: self.passes.clone(),
        }
    }
}

impl fmt::Display for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = Vec::new();
        codec::encode_frame(&self.raw(), &mut out);
        f.write_str(&text(out))
    }
}

/// A durability key. Its text is [`fmt::Display`]'s; [`parse`] reads it back.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    frames: Vec<Frame>,
    record: Option<Record>,
}

impl Key {
    /// A key of `frames`, outermost first, and `record`. At least one of the two.
    pub fn new(frames: Vec<Frame>, record: Option<Record>) -> Result<Self, KeyError> {
        if frames.is_empty() && record.is_none() {
            return Err(KeyError::Syntax(
                "a key has a frame or a record".to_string(),
            ));
        }
        Ok(Self { frames, record })
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    pub fn record(&self) -> Option<Record> {
        self.record
    }

    /// The key without its record: the frames, as text. Empty for a record outside every
    /// step.
    pub fn frame_path(&self) -> String {
        let mut out = Vec::new();
        codec::encode_path(&self.raw().frames, &mut out);
        text(out)
    }

    fn raw(&self) -> codec::RawKey {
        codec::RawKey {
            frames: self.frames.iter().map(Frame::raw).collect(),
            record: self.record.map(Record::raw),
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&text(codec::encode(&self.raw())))
    }
}

impl FromStr for Key {
    type Err = KeyError;

    fn from_str(text: &str) -> Result<Self, KeyError> {
        parse(text)
    }
}

/// Read a key from its text. The text is read by [`codec::decode`]; the step ID rule and the
/// record kinds are checked here.
pub fn parse(text: &str) -> Result<Key, KeyError> {
    let raw = codec::decode(text.as_bytes()).map_err(|e| {
        let expected = match e.expected {
            codec::Expected::StepId => "a step ID",
            codec::Expected::Number => "a number with no leading zero, at most 4294967295",
            codec::Expected::Letters => "a record's letters",
            codec::Expected::End => "`.`, `_` or the end",
            codec::Expected::Something => "a frame or a record",
        };
        KeyError::Syntax(format!("expected {expected} at byte {}", e.at))
    })?;
    key_of(raw)
}

/// A key of the codec's: its step IDs checked against the rule, its record against the kinds.
fn key_of(raw: codec::RawKey) -> Result<Key, KeyError> {
    let frames = raw
        .frames
        .into_iter()
        .map(|frame| Frame::new(text_of(frame.step_id)?, frame.passes))
        .collect::<Result<Vec<_>, _>>()?;
    let record = match raw.record {
        Some(record) => {
            let letters = text_of(record.letters)?;
            let kind = Kind::from_letters(&letters)
                .ok_or_else(|| KeyError::Syntax(format!("`{letters}` is not a record kind")))?;
            Some(Record::new(kind, record.number)?)
        }
        None => None,
    };
    Key::new(frames, record)
}

/// Bytes of a step ID or a record's letters, as text: refused where they are not ASCII.
fn text_of(bytes: Vec<u8>) -> Result<String, KeyError> {
    match String::from_utf8(bytes) {
        Ok(text) if text.is_ascii() => Ok(text),
        Ok(text) => Err(KeyError::StepId(StepIdError::Character {
            at: text.find(|c: char| !c.is_ascii()).unwrap_or(0),
            found: text.chars().find(|c| !c.is_ascii()).unwrap_or('?'),
        })),
        Err(_) => Err(KeyError::Syntax("bytes that are no text".to_string())),
    }
}

/// What an entry of a path is: the form around a place that the entry numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Entry {
    /// A loop or a mapping form, counted by this group: the step whose passes it numbers.
    Pass(u32),
    /// A body of a parallel form. Its number is left out of the key.
    Branch,
}

/// What [`group_key`] and [`site_key`] need to know of a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Group<'a> {
    pub step_id: &'a str,
    /// The group this one is directly inside.
    pub parent: Option<u32>,
    /// What each entry of the path where the group is entered is, outermost first. A pass
    /// is counted by a group around this one.
    pub path: &'a [Entry],
}

/// What [`site_key`] needs to know of an effect site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Site<'a> {
    /// The innermost group around the site, or `None` outside every group.
    pub group: Option<u32>,
    /// The site's 0-based ordinal within `group` (independent of sites in other groups).
    pub ordinal: u32,
    /// What each entry of the site's path is, outermost first. A pass is counted by `group`
    /// or a group around it.
    pub path: &'a [Entry],
}

/// A program's site and group tables, as far as keys go.
pub trait Tables {
    /// The group with this id.
    fn group(&self, id: u32) -> Option<Group<'_>>;
    /// The site with this id, or `None` for no such site.
    fn site(&self, site: u32) -> Option<Site<'_>>;
}

/// A program's tables in the form keys are made from: built once from [`Tables`], then read
/// for every key. [`group_key`] and [`site_key`] are [`places`]', which is verified.
pub struct KeyTables(places::RawTables);

fn raw_entries(path: &[Entry]) -> Vec<places::RawEntry> {
    path.iter()
        .map(|entry| match *entry {
            Entry::Pass(group) => places::RawEntry::Pass(group),
            Entry::Branch => places::RawEntry::Branch,
        })
        .collect()
}

impl KeyTables {
    /// The tables' groups and sites, from id 0 up to the first that is missing.
    pub fn new(tables: &impl Tables) -> Self {
        let groups = (0..)
            .map_while(|id| tables.group(id))
            .map(|group| places::RawGroup {
                step_id: group.step_id.as_bytes().to_vec(),
                parent: group.parent,
                path: raw_entries(group.path),
            })
            .collect();
        let sites = (0..)
            .map_while(|id| tables.site(id))
            .map(|site| places::RawSite {
                group: site.group,
                ordinal: site.ordinal,
                path: raw_entries(site.path),
            })
            .collect();
        Self(places::RawTables { groups, sites })
    }
}

fn place_error(error: places::PlaceError) -> KeyError {
    KeyError::Tables(
        match error {
            places::PlaceError::NoGroup => "a group they do not have",
            places::PlaceError::Cycle => "a group inside itself",
            places::PlaceError::NoSite => "a site they do not have",
            places::PlaceError::Nesting => "a path that does not nest in the paths around it",
            places::PlaceError::PathLength => "a path of more or fewer entries than its place",
            places::PlaceError::EffectRecord => {
                "an effect's outcome asked of a group or the run: it is a site's record"
            }
        }
        .to_string(),
    )
}

/// The key of a group at `path`: its step's result, or `record` of that step. An effect's
/// outcome is a site's record, not a group's: [`site_key`].
pub fn group_key(
    group: u32,
    path: &[u32],
    tables: &KeyTables,
    record: Option<Record>,
) -> Result<Key, KeyError> {
    places::group_key(&tables.0, group, path, record.map(Record::raw))
        .map_err(place_error)
        .and_then(key_of)
}

/// The key of `record` of the run itself, outside every step: `_c` for its capture. An
/// effect's outcome is a site's record, not the run's: [`site_key`].
pub fn run_key(record: Record) -> Result<Key, KeyError> {
    places::run_key(record.raw())
        .map_err(place_error)
        .and_then(key_of)
}

/// The pair key (`_c`) of a branch: the run itself (`group = None`), a step (`group = Some(g),
/// item = None`), or an overlapping mapping item (`group = Some(g), item = Some(idx)`).
pub fn pair_key(
    group: Option<u32>,
    path: &[u32],
    item: Option<u32>,
    tables: &KeyTables,
) -> Result<Key, KeyError> {
    places::pair_key(&tables.0, group, path, item)
        .map_err(place_error)
        .and_then(key_of)
}

/// The key of an effect site's outcome at `path`.
pub fn site_key(site: u32, path: &[u32], tables: &KeyTables) -> Result<Key, KeyError> {
    places::site_key(&tables.0, site, path)
        .map_err(place_error)
        .and_then(key_of)
}

/// Check a program's tables whole: every group's and site's place is described, steps
/// directly inside one group have distinct IDs (each one a step ID), and sites inside one
/// group distinct ordinals. Tables that pass give every place a key of its own: this is
/// proved, of [`places::check_tables`], in `proofs/`.
pub fn check_tables(tables: &KeyTables) -> Result<(), KeyError> {
    if places::check_tables(&tables.0) {
        Ok(())
    } else {
        Err(KeyError::Tables(
            "they break a rule that gives every place a key of its own".to_string(),
        ))
    }
}

/// A range of keys: every key that starts with the prefix.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Prefix(String);

impl Prefix {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn contains(&self, key: &str) -> bool {
        codec::starts_with(key.as_bytes(), self.0.as_bytes())
    }

    /// The first text past the range, in byte order: the prefix with its last byte, a
    /// separator, made the next one. For a range scan, `[as_str, end)`.
    pub fn end(&self) -> String {
        text(codec::prefix_end(self.0.as_bytes()))
    }
}

impl fmt::Display for Prefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The records of the step at frame path `path`, beside its result: `X_`.
pub fn own_records(path: &str) -> Prefix {
    Prefix(text(codec::prefix_with(path.as_bytes(), b'_')))
}

/// Everything inside the step at frame path `path`, on every pass: `X.` and `X~`.
pub fn inside(path: &str) -> [Prefix; 2] {
    [
        Prefix(text(codec::prefix_with(path.as_bytes(), b'.'))),
        Prefix(text(codec::prefix_with(path.as_bytes(), b'~'))),
    ]
}

/// Everything inside pass `pass` of the step at frame path `path`: `X~3.`, `X~3~` and
/// `X~3_`.
pub fn pass(path: &str, pass: u32) -> [Prefix; 3] {
    let at = |sep| Prefix(text(codec::pass_prefix(path.as_bytes(), pass, sep)));
    [at(b'.'), at(b'~'), at(b'_')]
}

#[cfg(test)]
mod tests;
