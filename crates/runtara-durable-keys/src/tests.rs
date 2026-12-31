// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use proptest::prelude::*;

// The tests describe tables through `Tables`; the keys are made from them as `KeyTables`.
fn group_key(
    group: u32,
    path: &[u32],
    tables: &impl Tables,
    record: Option<Record>,
) -> Result<Key, KeyError> {
    super::group_key(group, path, &KeyTables::new(tables), record)
}

fn site_key(site: u32, path: &[u32], tables: &impl Tables) -> Result<Key, KeyError> {
    super::site_key(site, path, &KeyTables::new(tables))
}

fn check_tables(tables: &impl Tables) -> Result<(), KeyError> {
    super::check_tables(&KeyTables::new(tables))
}

fn frame(step_id: &str, passes: &[u32]) -> Frame {
    Frame::new(step_id, passes.to_vec()).unwrap()
}

fn key(frames: &[(&str, &[u32])], record: Option<Record>) -> String {
    let frames = frames
        .iter()
        .map(|(id, passes)| frame(id, passes))
        .collect();
    Key::new(frames, record).unwrap().to_string()
}

fn record(kind: Kind, number: Option<u32>) -> Option<Record> {
    Some(Record::new(kind, number).unwrap())
}

#[test]
fn keys_are_written_as_the_grammar_says() {
    assert_eq!(key(&[("charge", &[])], None), "charge");
    assert_eq!(
        key(&[("charge", &[])], record(Kind::Attempt, Some(2))),
        "charge_a2"
    );
    assert_eq!(
        key(&[("charge", &[])], record(Kind::RetrySleep, Some(1))),
        "charge_z1"
    );
    assert_eq!(
        key(&[("each-order", &[3]), ("charge", &[])], None),
        "each-order~3.charge"
    );
    assert_eq!(
        key(
            &[("each-order", &[3]), ("lines", &[0]), ("charge", &[])],
            Some(Record::effect(7))
        ),
        "each-order~3.lines~0.charge_e7"
    );
    assert_eq!(key(&[], Some(Record::effect(4))), "_e4");
    assert_eq!(key(&[("notify", &[]), ("send", &[])], None), "notify.send");
    assert_eq!(
        key(&[("each-order", &[])], record(Kind::Deadline, None)),
        "each-order_d"
    );
    assert_eq!(
        key(&[("approve", &[])], record(Kind::Wait, None)),
        "approve_w"
    );
    assert_eq!(
        key(&[("approve", &[])], record(Kind::Wait, Some(2))),
        "approve_w2"
    );
    assert_eq!(key(&[("save", &[])], record(Kind::State, None)), "save_s");
    assert_eq!(key(&[("pause", &[])], record(Kind::Delay, None)), "pause_l");
    assert_eq!(
        key(&[("assistant", &[])], record(Kind::Turn, Some(4))),
        "assistant_t4"
    );
    assert_eq!(
        key(&[("assistant", &[])], record(Kind::Response, Some(4))),
        "assistant_p4"
    );
    assert_eq!(
        key(&[("assistant", &[])], record(Kind::Memory, None)),
        "assistant_m"
    );
    assert_eq!(key(&[("x", &[3, 1]), ("c", &[])], None), "x~3~1.c");
}

#[test]
fn a_record_has_a_number_where_its_kind_says() {
    assert!(Record::new(Kind::Effect, None).is_err());
    assert!(Record::new(Kind::Deadline, Some(1)).is_err());
    assert!(Record::new(Kind::Wait, None).is_ok());
    assert!(Record::new(Kind::Wait, Some(0)).is_ok());
    assert!(Key::new(Vec::new(), None).is_err());
}

#[test]
fn every_kind_has_letters_of_its_own() {
    for (i, kind) in Kind::ALL.iter().enumerate() {
        let letters = kind.letters();
        assert!((1..=2).contains(&letters.len()), "{kind:?}");
        assert!(letters.bytes().all(|b| b.is_ascii_lowercase()), "{kind:?}");
        assert_eq!(Kind::from_letters(letters), Some(*kind));
        assert!(Kind::ALL[i + 1..].iter().all(|k| k.letters() != letters));
    }
}

#[test]
fn keys_read_back() {
    for text in [
        "charge",
        "charge_a2",
        "each-order~3.lines~0.charge_e7",
        "_e4",
        "notify.send",
        "approve_w",
        "approve_w10",
        "x~0~12.c",
        "_c",
    ] {
        assert_eq!(parse(text).unwrap().to_string(), text);
    }
    let read: Key = "a~1.b_e0".parse().unwrap();
    assert_eq!(read.frames()[0].step_id(), "a");
    assert_eq!(read.frames()[0].passes(), [1]);
    assert_eq!(read.frame_path(), "a~1.b");
    assert_eq!(read.record(), Some(Record::effect(0)));
}

#[test]
fn the_run_has_records_of_its_own() {
    let capture = run_key(Record::new(Kind::Capture, None).unwrap()).unwrap();
    assert_eq!(capture.to_string(), "_c");
    assert!(capture.frames().is_empty());
    assert_eq!(parse("_c"), Ok(capture));
    assert!(matches!(
        run_key(Record::effect(0)),
        Err(KeyError::Tables(_))
    ));
    // A run's record is in no range of any step.
    for path in ["c", "x", "x~0", "each-order~3.charge"] {
        assert!(!own_records(path).contains("_c"));
        assert!(!inside(path).iter().any(|p| p.contains("_c")));
        assert!(!pass(path, 0).iter().any(|p| p.contains("_c")));
    }
}

#[test]
fn texts_that_are_no_keys_are_refused() {
    for text in [
        "",
        "_",
        "Charge",
        "a/b",
        "a..b",
        ".a",
        "a.",
        "a~",
        "a~01",
        "a~x",
        "a_",
        "a_e",
        "a_e07",
        "a_d1",
        "a_q1",
        "a_abc1",
        "a_e1_e2",
        "a_E1",
        "a~4294967296",
        "a b",
        "λ",
        "a%2Fb",
    ] {
        assert!(parse(text).is_err(), "{text:?}");
    }
    let long = "a".repeat(65);
    assert!(parse(&long).is_err());
    assert!(parse(&"a".repeat(64)).is_ok());
}

#[test]
fn step_ids_are_checked() {
    assert_eq!(validate_step_id("order-2"), Ok(()));
    assert_eq!(validate_step_id(""), Err(StepIdError::Empty));
    assert_eq!(
        validate_step_id("Order"),
        Err(StepIdError::Character { at: 0, found: 'O' })
    );
    assert_eq!(
        validate_step_id("a_b"),
        Err(StepIdError::Character { at: 1, found: '_' })
    );
    assert_eq!(
        validate_step_id(&"a".repeat(65)),
        Err(StepIdError::TooLong(65))
    );
}

#[test]
fn names_are_made_into_step_ids() {
    let normalized = |name: &str| normalize_step_id(name);
    assert_eq!(normalized("valid?").as_deref(), Some("valid"));
    assert_eq!(normalized("order_total").as_deref(), Some("order-total"));
    assert_eq!(normalized("Order Total!!").as_deref(), Some("order-total"));
    assert_eq!(normalized("a::b").as_deref(), Some("a-b"));
    assert_eq!(normalized("*x*").as_deref(), Some("x"));
    assert_eq!(normalized("λx").as_deref(), Some("x"));
    assert_eq!(normalized("a-b").as_deref(), Some("a-b"));
    assert_eq!(normalized("??"), None);
    assert_eq!(normalized(""), None);
    // Cut to the longest ID, with no `-` left at the end.
    let long = format!("{}_b", "a".repeat(63));
    assert_eq!(normalized(&long), Some("a".repeat(63)));
}

#[test]
fn numbered_ids_stay_within_the_length() {
    assert_eq!(numbered_step_id("call", 1), "call-1");
    assert_eq!(numbered_step_id("order", 2), "order-2");
    let long = "a".repeat(64);
    let numbered = numbered_step_id(&long, 12);
    assert_eq!(numbered.len(), 64);
    assert!(numbered.ends_with("a-12"));
    assert_eq!(validate_step_id(&numbered), Ok(()));
}

/// A group as a plain tuple: its step ID, parent and path entries.
type GroupRow = (&'static str, Option<u32>, Vec<Entry>);

/// Tables as plain lists: the groups, and each site's group, per-group ordinal and path
/// entries.
struct Fixed {
    groups: Vec<GroupRow>,
    sites: Vec<(Option<u32>, u32, Vec<Entry>)>,
}

impl Tables for Fixed {
    fn group(&self, id: u32) -> Option<Group<'_>> {
        self.groups
            .get(id as usize)
            .map(|(step_id, parent, path)| Group {
                step_id,
                parent: *parent,
                path,
            })
    }

    fn site(&self, site: u32) -> Option<Site<'_>> {
        self.sites
            .get(site as usize)
            .map(|(group, ordinal, path)| Site {
                group: *group,
                ordinal: *ordinal,
                path,
            })
    }
}

use Entry::{Branch, Pass};

fn fixed() -> Fixed {
    Fixed {
        groups: vec![
            // 0: a loop at the root.
            ("each-order", None, vec![]),
            // 1: a loop in its body.
            ("lines", Some(0), vec![Pass(0)]),
            // 2: a call in that one's body.
            ("charge", Some(1), vec![Pass(0), Pass(1)]),
            // 3: a parallel form's body outside every step: a step of its own.
            ("a", None, vec![Branch]),
            // 4: a call retried in a loop of its own.
            ("x", None, vec![]),
            // 5: a parallel form's body, inside a loop step.
            ("c", Some(0), vec![Pass(0), Branch]),
            // 6: a step whose body is a parallel form.
            ("y", None, vec![]),
            // 7, 8: that form's bodies, the futures `orders` and `customers`.
            ("orders", Some(6), vec![Branch]),
            ("customers", Some(6), vec![Branch]),
            // 9, 10: a step `fetch` in each of them.
            ("fetch", Some(7), vec![Branch]),
            ("fetch", Some(8), vec![Branch]),
        ],
        sites: vec![
            // 0: in step `charge`.
            (Some(2), 0, vec![Pass(0), Pass(1)]),
            // 1: outside every step.
            (None, 0, vec![]),
            // 2: in step `x`, on a pass of its own loop.
            (Some(4), 0, vec![Pass(4)]),
            // 3: in step `a`.
            (Some(3), 0, vec![Branch]),
            // 4: outside every step.
            (None, 1, vec![]),
            // 5, 6: directly in the futures `orders` and `customers`.
            (Some(7), 0, vec![Branch]),
            (Some(8), 0, vec![Branch]),
        ],
    }
}

#[test]
fn a_place_is_keyed_by_the_steps_around_it() {
    let tables = fixed();
    assert_eq!(check_tables(&tables), Ok(()));
    let text = |key: Result<Key, KeyError>| key.unwrap().to_string();
    assert_eq!(text(group_key(0, &[], &tables, None)), "each-order");
    assert_eq!(
        text(group_key(0, &[], &tables, record(Kind::Deadline, None))),
        "each-order_d"
    );
    assert_eq!(
        text(group_key(1, &[3], &tables, None)),
        "each-order~3.lines"
    );
    assert_eq!(
        text(group_key(2, &[3, 0], &tables, None)),
        "each-order~3.lines~0.charge"
    );
    assert_eq!(
        text(site_key(0, &[3, 0], &tables)),
        "each-order~3.lines~0.charge_e0"
    );
    assert_eq!(text(site_key(1, &[], &tables)), "_e0");
    assert_eq!(text(site_key(4, &[], &tables)), "_e1");
    // A parallel body is a step named after it; its number is left out.
    assert_eq!(text(group_key(3, &[1], &tables, None)), "a");
    assert_eq!(text(site_key(3, &[1], &tables)), "a_e0");
    assert_eq!(text(group_key(5, &[3, 1], &tables, None)), "each-order~3.c");
    // An entry past the group's own path is a pass of its own loop.
    assert_eq!(text(site_key(2, &[2], &tables)), "x~2_e0");
    // The same step ID in two bodies, and a site directly in each: the bodies' steps tell
    // them apart, and each site is numbered within its body.
    assert_eq!(text(group_key(9, &[0], &tables, None)), "y.orders.fetch");
    assert_eq!(
        text(group_key(10, &[1], &tables, None)),
        "y.customers.fetch"
    );
    assert_eq!(text(site_key(5, &[0], &tables)), "y.orders_e0");
    assert_eq!(text(site_key(6, &[1], &tables)), "y.customers_e0");

    let refused = |key: Result<Key, KeyError>| matches!(key, Err(KeyError::Tables(_)));
    assert!(refused(group_key(99, &[], &tables, None)));
    assert!(refused(site_key(99, &[], &tables)));
    // A path has exactly the entries the tables list for its place.
    assert!(refused(group_key(2, &[3], &tables, None)));
    assert!(refused(group_key(0, &[3], &tables, None)));
    assert!(refused(site_key(2, &[], &tables)));
    // An effect's outcome is a site's record.
    assert!(refused(group_key(0, &[], &tables, Some(Record::effect(0)))));
}

/// Tables of `groups` and `sites`, which `check_tables` refuses.
fn refused(groups: Vec<GroupRow>, sites: Vec<(Option<u32>, u32, Vec<Entry>)>) -> Fixed {
    let tables = Fixed { groups, sites };
    assert!(check_tables(&tables).is_err());
    tables
}

#[test]
fn tables_that_break_the_rules_give_no_key() {
    let bad = |key: Result<Key, KeyError>| key.is_err();

    // A step ID that breaks the rule.
    let t = refused(vec![("Bad", None, vec![])], vec![]);
    assert!(matches!(
        group_key(0, &[], &t, None),
        Err(KeyError::StepId(_))
    ));

    // Groups inside each other.
    let t = refused(vec![("a", Some(1), vec![]), ("b", Some(0), vec![])], vec![]);
    assert!(bad(group_key(0, &[], &t, None)));

    // A group counting a pass of its own place: its passes are its parent's.
    let t = refused(vec![("a", None, vec![Pass(0)])], vec![]);
    assert!(bad(group_key(0, &[0], &t, None)));

    // A pass counted by a group further out than the one directly around.
    let t = refused(
        vec![
            ("a", None, vec![]),
            ("b", Some(0), vec![]),
            ("c", Some(1), vec![Pass(0)]),
        ],
        vec![],
    );
    assert!(bad(group_key(2, &[0], &t, None)));

    // A path that does not begin with the parent's.
    let t = refused(
        vec![("a", None, vec![Branch]), ("b", Some(0), vec![])],
        vec![],
    );
    assert!(bad(group_key(1, &[], &t, None)));

    // A parallel body with no step of its own: for a group, the body is not the last entry;
    // for a site, there is no step between.
    let t = refused(
        vec![("a", None, vec![]), ("b", Some(0), vec![Branch, Pass(0)])],
        vec![(Some(0), 0, vec![Branch])],
    );
    assert!(bad(group_key(1, &[0, 0], &t, None)));
    assert!(bad(site_key(0, &[0], &t)));

    // A loop outside every step: no group can count it.
    let t = refused(vec![("a", None, vec![])], vec![(None, 0, vec![Pass(0)])]);
    assert!(bad(site_key(0, &[0], &t)));

    // Two steps with one ID directly inside one group. Each place alone is fine; the tables
    // as a whole are not.
    let t = refused(
        vec![
            ("a", None, vec![]),
            ("b", Some(0), vec![]),
            ("b", Some(0), vec![Pass(0)]),
        ],
        vec![],
    );
    assert!(group_key(1, &[], &t, None).is_ok());

    // Two sites with one ordinal in one group.
    refused(
        vec![("a", None, vec![])],
        vec![(Some(0), 0, vec![]), (Some(0), 0, vec![Pass(0)])],
    );
}

#[test]
fn prefixes_cut_out_a_step_s_records() {
    assert_eq!(own_records("each-order").as_str(), "each-order_");
    assert_eq!(own_records("each-order").end(), "each-order`");
    let [children, passes] = inside("each-order");
    assert_eq!(
        (children.as_str(), passes.as_str()),
        ("each-order.", "each-order~")
    );
    assert_eq!(children.end(), "each-order/");
    let [frames, deeper, records] = pass("each-order", 3);
    assert_eq!(
        [frames.as_str(), deeper.as_str(), records.as_str()],
        ["each-order~3.", "each-order~3~", "each-order~3_"]
    );
    assert!(frames.contains("each-order~3.charge"));
    assert!(!frames.contains("each-order~30.charge"));
    assert!(!passes.contains("each-order-2~3.charge"));
    assert!(own_records("each-order").contains("each-order_d"));
    assert!(!own_records("each-order").contains("each-order-2_d"));
}

/// Step IDs from a small set, so that siblings that share a beginning are common.
fn step_id() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("a".to_string()),
        Just("a-2".to_string()),
        Just("a2".to_string()),
        Just("ab".to_string()),
        Just("b".to_string()),
        "[a-z0-9-]{1,64}",
    ]
}

fn frames() -> impl Strategy<Value = Vec<Frame>> {
    prop::collection::vec(
        (step_id(), prop::collection::vec(0u32..40, 0..3))
            .prop_map(|(id, passes)| Frame::new(id, passes).unwrap()),
        0..4,
    )
}

fn any_record() -> impl Strategy<Value = Option<Record>> {
    prop::option::of(
        (prop::sample::select(Kind::ALL), any::<u32>()).prop_map(|(kind, n)| {
            let number = match kind.number() {
                Number::Never => None,
                Number::Optional if n % 2 == 0 => None,
                _ => Some(n),
            };
            Record::new(kind, number).unwrap()
        }),
    )
}

fn any_key() -> impl Strategy<Value = Key> {
    (frames(), any_record())
        .prop_filter("a key has a frame or a record", |(f, r)| {
            !f.is_empty() || r.is_some()
        })
        .prop_map(|(f, r)| Key::new(f, r).unwrap())
}

/// Whether `inner`'s frames are `outer`'s, with more after: in its passes or in frames.
fn strictly_inside(inner: &[Frame], outer: &[Frame]) -> bool {
    let Some((last, before)) = outer.split_last() else {
        return false;
    };
    if inner.len() < outer.len() || inner[..before.len()] != *before {
        return false;
    }
    let at = &inner[before.len()];
    at.step_id == last.step_id
        && at.passes.starts_with(&last.passes)
        && (at.passes.len() > last.passes.len() || inner.len() > outer.len())
}

proptest! {
    #[test]
    fn a_key_reads_back_as_it_was_built(key in any_key()) {
        prop_assert_eq!(parse(&key.to_string()), Ok(key));
    }

    #[test]
    fn a_key_never_needs_encoding(key in any_key()) {
        let text = key.to_string();
        prop_assert!(text.bytes().all(|b| b.is_ascii_lowercase()
            || b.is_ascii_digit()
            || matches!(b, b'-' | b'.' | b'_' | b'~')), "{}", text);
    }

    #[test]
    fn ranges_cover_only_what_is_inside(
        outer in frames().prop_filter("a step", |f| !f.is_empty()),
        key in any_key(),
        n in 0u32..40,
    ) {
        let path = Key::new(outer.clone(), None).unwrap().frame_path();
        let text = key.to_string();
        let own = key.frames() == outer.as_slice() && key.record().is_some();
        prop_assert_eq!(own_records(&path).contains(&text), own);
        let within = strictly_inside(key.frames(), &outer);
        prop_assert_eq!(inside(&path).iter().any(|p| p.contains(&text)), within);
        let mut on_pass = outer.clone();
        on_pass.last_mut().unwrap().passes.push(n);
        let in_pass = key.frames() == on_pass.as_slice() && key.record().is_some()
            || strictly_inside(key.frames(), &on_pass);
        prop_assert_eq!(pass(&path, n).iter().any(|p| p.contains(&text)), in_pass);
        // No range of a step takes in a record of the run's.
        let run = run_key(Record::new(Kind::Capture, None).unwrap()).unwrap().to_string();
        prop_assert!(!own_records(&path).contains(&run));
        prop_assert!(!inside(&path).iter().any(|p| p.contains(&run)));
        prop_assert!(!pass(&path, n).iter().any(|p| p.contains(&run)));
        // A range scan between a prefix and its end finds the same keys.
        for prefix in inside(&path) {
            let scanned = prefix.as_str() <= text.as_str() && text < prefix.end();
            prop_assert_eq!(scanned, prefix.contains(&text));
        }
    }

    #[test]
    fn a_normalized_name_is_a_step_id(name in ".{0,80}") {
        if let Some(id) = normalize_step_id(&name) {
            prop_assert_eq!(validate_step_id(&id), Ok(()));
            prop_assert_eq!(normalize_step_id(&id), Some(id.clone()));
            prop_assert_eq!(validate_step_id(&numbered_step_id(&id, 1000)), Ok(()));
        }
    }
}

/// Texts close to keys: a key with one character put in, taken out or changed, or text
/// made of a key's characters.
fn near_key() -> impl Strategy<Value = String> {
    let alphabet = prop::sample::select(b"az09-._~ew".to_vec());
    prop_oneof![
        (
            any_key(),
            any::<prop::sample::Index>(),
            alphabet.clone(),
            0..3u8
        )
            .prop_map(|(key, at, c, edit)| {
                let mut text = key.to_string().into_bytes();
                let i = at.index(text.len() + 1);
                match edit {
                    0 => text.insert(i, c),
                    1 if i < text.len() => {
                        text.remove(i);
                    }
                    _ if i < text.len() => text[i] = c,
                    _ => text.push(c),
                }
                String::from_utf8(text).unwrap()
            }),
        "[a-z0-9._~-]{0,12}",
        "(a|0|00|1|01|-|\\.|_|~|e|w|w0|ee|ew){0,8}",
    ]
}

/// A program, as far as keys go: what makes groups, sites and path entries.
#[derive(Debug, Clone)]
enum Node {
    /// An effect call.
    Site,
    /// A step, and its body.
    Step(String, Vec<Node>),
    /// A loop or mapping form: its body runs once on each pass, a pass of the innermost
    /// step around it. Where no step is around it, it is made a step of its own.
    Loop(Vec<Node>),
    /// A parallel form: each body runs once. Each has a name, distinct within the form, as a
    /// future has its binding.
    Parallel(Vec<(String, Vec<Node>)>),
}

/// Names of parallel bodies: mostly their own, now and then one a step also has.
fn branch_name() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("orders".to_string()),
        Just("customers".to_string()),
        Just("fetch".to_string()),
        Just("a".to_string()),
        "[a-z0-9-]{1,12}",
    ]
}

fn program() -> impl Strategy<Value = Vec<Node>> {
    let leaf = prop_oneof![
        Just(Node::Site),
        step_id().prop_map(|id| Node::Step(id, Vec::new())),
    ];
    let node = leaf.prop_recursive(5, 32, 3, |inner| {
        let body = prop::collection::vec(inner, 0..3);
        prop_oneof![
            (step_id(), body.clone()).prop_map(|(id, body)| Node::Step(id, body)),
            body.clone().prop_map(Node::Loop),
            prop::collection::vec((branch_name(), body), 1..4).prop_map(|bodies| {
                let mut names = Vec::new();
                let bodies = bodies
                    .into_iter()
                    .enumerate()
                    .map(|(i, (name, body))| {
                        let name = if names.contains(&name) {
                            format!("{name}-x{i}")
                        } else {
                            name
                        };
                        names.push(name.clone());
                        (name, body)
                    })
                    .collect();
                Node::Parallel(bodies)
            }),
        ]
    });
    prop::collection::vec(node, 1..4)
}

/// A program with its ids given: as [`Node`], with a group's or a site's id.
enum Given {
    Site(u32),
    Step(u32, Vec<Given>),
    Loop(Vec<Given>),
    Parallel(Vec<Vec<Given>>),
}

/// Tables as the compiler writes them.
#[derive(Default)]
struct Compiled {
    groups: Vec<(String, Option<u32>, Vec<Entry>)>,
    sites: Vec<(Option<u32>, u32, Vec<Entry>)>,
    /// For each group around steps, or none, the step IDs taken directly inside it.
    taken: std::collections::HashMap<Option<u32>, Vec<String>>,
    ordinals: std::collections::HashMap<Option<u32>, u32>,
    /// Whether a parallel body's name was already taken by a sibling. The compiler refuses
    /// such a program: numbering the name would depend on the order of the bodies.
    clash: bool,
}

impl Tables for Compiled {
    fn group(&self, id: u32) -> Option<Group<'_>> {
        self.groups
            .get(id as usize)
            .map(|(step_id, parent, path)| Group {
                step_id,
                parent: *parent,
                path,
            })
    }

    fn site(&self, site: u32) -> Option<Site<'_>> {
        self.sites
            .get(site as usize)
            .map(|(group, ordinal, path)| Site {
                group: *group,
                ordinal: *ordinal,
                path,
            })
    }
}

impl Compiled {
    /// Give ids to `body`, inside `groups` (innermost last), where the path's entries are
    /// `entries`. A loop's entry is a pass of the innermost group. A parallel form's body is
    /// a branch, and a step named after it: the body's one step, where it is one step, as a
    /// future that is one step is named by its binding. A step ID already taken by a sibling
    /// is numbered, and a body's name already taken is noted in `clash`.
    fn give(
        &mut self,
        body: &[Node],
        groups: &mut Vec<u32>,
        entries: &mut Vec<Entry>,
    ) -> Vec<Given> {
        body.iter()
            .map(|node| match node {
                Node::Site => {
                    let group = groups.last().copied();
                    let ordinal = self.ordinals.entry(group).or_insert(0);
                    self.sites.push((group, *ordinal, entries.clone()));
                    *ordinal += 1;
                    Given::Site(self.sites.len() as u32 - 1)
                }
                Node::Step(id, body) => {
                    let parent = groups.last().copied();
                    let taken = self.taken.entry(parent).or_default();
                    let mut step_id = id.clone();
                    let mut n = 2;
                    while taken.contains(&step_id) {
                        step_id = numbered_step_id(id, n);
                        n += 1;
                    }
                    taken.push(step_id.clone());
                    self.groups.push((step_id, parent, entries.clone()));
                    let group = self.groups.len() as u32 - 1;
                    groups.push(group);
                    let body = self.give(body, groups, entries);
                    groups.pop();
                    Given::Step(group, body)
                }
                Node::Loop(body) if groups.is_empty() => {
                    let step = Node::Step("loop".to_string(), vec![Node::Loop(body.clone())]);
                    self.give(std::slice::from_ref(&step), groups, entries)
                        .pop()
                        .unwrap()
                }
                Node::Loop(body) => {
                    entries.push(Pass(*groups.last().unwrap()));
                    let body = self.give(body, groups, entries);
                    entries.pop();
                    Given::Loop(body)
                }
                Node::Parallel(bodies) => {
                    entries.push(Branch);
                    let bodies = bodies
                        .iter()
                        .map(|(name, body)| {
                            let parent = groups.last().copied();
                            self.clash |= self.taken.get(&parent).is_some_and(|t| t.contains(name));
                            let step = match body.as_slice() {
                                [Node::Step(_, inner)] => Node::Step(name.clone(), inner.clone()),
                                _ => Node::Step(name.clone(), body.clone()),
                            };
                            self.give(std::slice::from_ref(&step), groups, entries)
                        })
                        .collect();
                    entries.pop();
                    Given::Parallel(bodies)
                }
            })
            .collect()
    }
}

/// `body` with the bodies of every parallel form in the opposite order: a new version of the
/// program that reorders its futures.
fn reordered(body: &[Node]) -> Vec<Node> {
    body.iter()
        .map(|node| match node {
            Node::Site => Node::Site,
            Node::Step(id, body) => Node::Step(id.clone(), reordered(body)),
            Node::Loop(body) => Node::Loop(reordered(body)),
            Node::Parallel(bodies) => Node::Parallel(
                bodies
                    .iter()
                    .rev()
                    .map(|(name, body)| (name.clone(), reordered(body)))
                    .collect(),
            ),
        })
        .collect()
}

/// The tables of `program`, and every place in it.
fn compiled(program: &[Node]) -> (Compiled, Vec<Place>) {
    let mut tables = Compiled::default();
    let given = tables.give(program, &mut Vec::new(), &mut Vec::new());
    let mut all = Vec::new();
    places(&given, &mut Vec::new(), &mut all);
    (tables, all)
}

/// The key of `place`.
fn key_of(place: &Place, tables: &Compiled) -> Result<Key, KeyError> {
    match place {
        Place::Group(group, path) => group_key(*group, path, tables, None),
        Place::Site(site, path) => site_key(*site, path, tables),
    }
}

/// A place a hook can be called with: a group or a site, and a path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Place {
    Group(u32, Vec<u32>),
    Site(u32, Vec<u32>),
}

/// Every place in `body` at `path`, with passes 0, 1 and 10 of each loop.
fn places(body: &[Given], path: &mut Vec<u32>, out: &mut Vec<Place>) {
    for node in body {
        match node {
            Given::Site(site) => out.push(Place::Site(*site, path.clone())),
            Given::Step(group, body) => {
                out.push(Place::Group(*group, path.clone()));
                places(body, path, out);
            }
            Given::Loop(body) => {
                for pass in [0, 1, 10] {
                    path.push(pass);
                    places(body, path, out);
                    path.pop();
                }
            }
            Given::Parallel(bodies) => {
                for (branch, body) in bodies.iter().enumerate() {
                    path.push(branch as u32);
                    places(body, path, out);
                    path.pop();
                }
            }
        }
    }
}

proptest! {
    // The reorder property skips programs the compiler refuses: allow as many as it runs.
    #![proptest_config(ProptestConfig {
        max_global_rejects: 1 << 20,
        ..ProptestConfig::default()
    })]

    #[test]
    fn a_key_has_one_text(text in near_key()) {
        if let Ok(key) = parse(&text) {
            prop_assert_eq!(key.to_string(), text);
        }
    }

    #[test]
    fn places_have_keys_of_their_own(program in program()) {
        let (tables, all) = compiled(&program);
        prop_assert_eq!(check_tables(&tables), Ok(()));
        let mut seen = std::collections::HashMap::new();
        for place in all {
            let key = key_of(&place, &tables)
                .map_err(|e| TestCaseError::fail(format!("{place:?}: {e}")))?;
            let text = key.to_string();
            prop_assert_eq!(parse(&text), Ok(key));
            if let Some(other) = seen.insert(text.clone(), place.clone()) {
                prop_assert!(false, "{:?} and {:?} are both `{}`", other, place, text);
            }
        }
        // No place's key is a record of the run's.
        for kind in Kind::ALL.iter().filter(|k| k.number() != Number::Always) {
            let run = run_key(Record::new(*kind, None).unwrap()).unwrap().to_string();
            prop_assert!(!seen.contains_key(&run), "a place's key is `{}`", run);
        }
    }

    #[test]
    fn reordering_futures_changes_no_key(program in program()) {
        let keys = |program: &[Node]| {
            let (tables, all) = compiled(program);
            let keys = all
                .iter()
                .map(|place| key_of(place, &tables).unwrap().to_string())
                .collect::<std::collections::BTreeSet<_>>();
            (tables.clash, keys)
        };
        let (clash, before) = keys(&program);
        let (clash_after, after) = keys(&reordered(&program));
        // The compiler refuses a body named like a sibling step.
        prop_assume!(!clash && !clash_after);
        prop_assert_eq!(before, after);
    }
}

fn pair_key(
    group: Option<u32>,
    path: &[u32],
    item: Option<u32>,
    tables: &impl Tables,
) -> Result<Key, KeyError> {
    super::pair_key(group, path, item, &KeyTables::new(tables))
}

#[test]
fn pair_keys_cover_run_steps_and_mapping_items() {
    let tables = fixed();
    assert_eq!(check_tables(&tables), Ok(()));

    // Run itself: `_c`.
    assert_eq!(
        pair_key(None, &[], None, &tables).unwrap().to_string(),
        "_c"
    );
    assert!(matches!(
        pair_key(None, &[0], None, &tables),
        Err(KeyError::Tables(_))
    ));
    assert!(matches!(
        pair_key(None, &[], Some(0), &tables),
        Err(KeyError::Tables(_))
    ));

    // Step group: `<step>_c`.
    assert_eq!(
        pair_key(Some(0), &[], None, &tables).unwrap().to_string(),
        "each-order_c"
    );
    assert_eq!(
        pair_key(Some(1), &[3], None, &tables).unwrap().to_string(),
        "each-order~3.lines_c"
    );

    // Overlapping mapping item: `<each>~<i>_c`.
    let item3 = pair_key(Some(0), &[], Some(3), &tables).unwrap();
    assert_eq!(item3.to_string(), "each-order~3_c");
    let nested_item = pair_key(Some(1), &[3], Some(7), &tables).unwrap();
    assert_eq!(nested_item.to_string(), "each-order~3.lines~7_c");

    // Error cases.
    assert!(matches!(
        pair_key(Some(99), &[], None, &tables),
        Err(KeyError::Tables(_))
    ));
    assert!(matches!(
        pair_key(Some(1), &[], Some(0), &tables),
        Err(KeyError::Tables(_))
    ));

    // Prefix range and disjointness laws for `each~3_c`.
    let item3_text = item3.to_string();
    assert!(inside("each-order").iter().any(|p| p.contains(&item3_text)));
    assert!(
        pass("each-order", 3)
            .iter()
            .any(|p| p.contains(&item3_text))
    );
    assert!(!own_records("each-order").contains(&item3_text));
    assert!(
        !pass("each-order", 4)
            .iter()
            .any(|p| p.contains(&item3_text))
    );

    let each_outcome = group_key(0, &[], &tables, None).unwrap();
    let each_pair = pair_key(Some(0), &[], None, &tables).unwrap();
    let item4 = pair_key(Some(0), &[], Some(4), &tables).unwrap();
    let child = group_key(1, &[3], &tables, None).unwrap();
    assert_ne!(item3, each_outcome);
    assert_ne!(item3, each_pair);
    assert_ne!(item3, item4);
    assert_ne!(item3, child);
}

fn order_tables_fixture() -> OrderTables {
    // Root:
    //   seq_rank 0: site 0 (`_e0`)
    //   seq_rank 1: group 0 (`each`, pass 0 is Chunked(2) at rank 1, site 0 inside at rank 0, child `inner` at rank 2)
    //   seq_rank 2: group 1 (`a`, parallel sibling 1) & group 2 (`b`, parallel sibling 2)
    //   seq_rank 3: group 3 (`c`, second parallel form) & group 4 (`d`, second parallel form)
    //   seq_rank 4: group 5 (`seq`, sequential pass 0 at rank 1, child `pre` at rank 0, child `post` at rank 2)
    OrderTables {
        groups: vec![
            OrderGroup {
                step_id: "each".to_string(),
                parent: None,
                seq_rank: 1,
                passes: vec![OrderPass {
                    mode: PassMode::Chunked(2),
                    seq_rank: 1,
                }],
            },
            OrderGroup {
                step_id: "a".to_string(),
                parent: None,
                seq_rank: 2,
                passes: vec![],
            },
            OrderGroup {
                step_id: "b".to_string(),
                parent: None,
                seq_rank: 2,
                passes: vec![],
            },
            OrderGroup {
                step_id: "c".to_string(),
                parent: None,
                seq_rank: 3,
                passes: vec![],
            },
            OrderGroup {
                step_id: "d".to_string(),
                parent: None,
                seq_rank: 3,
                passes: vec![],
            },
            OrderGroup {
                step_id: "seq".to_string(),
                parent: None,
                seq_rank: 4,
                passes: vec![OrderPass {
                    mode: PassMode::Sequential,
                    seq_rank: 1,
                }],
            },
            // 6: `inner` inside `each`
            OrderGroup {
                step_id: "inner".to_string(),
                parent: Some(0),
                seq_rank: 2,
                passes: vec![],
            },
            // 7: `pre` inside `seq`
            OrderGroup {
                step_id: "pre".to_string(),
                parent: Some(5),
                seq_rank: 0,
                passes: vec![],
            },
            // 8: `post` inside `seq`
            OrderGroup {
                step_id: "post".to_string(),
                parent: Some(5),
                seq_rank: 2,
                passes: vec![],
            },
            // 9: `par-each` with Concurrent pass mode
            OrderGroup {
                step_id: "par-each".to_string(),
                parent: None,
                seq_rank: 5,
                passes: vec![OrderPass {
                    mode: PassMode::Concurrent,
                    seq_rank: 0,
                }],
            },
        ],
        sites: vec![
            OrderSite {
                group: None,
                ordinal: 0,
                seq_rank: 0,
            },
            // Clock read inside `each` before pass 0
            OrderSite {
                group: Some(0),
                ordinal: 0,
                seq_rank: 0,
            },
            // Site inside `each` after pass 0
            OrderSite {
                group: Some(0),
                ordinal: 1,
                seq_rank: 2,
            },
            // Sites inside `seq`
            OrderSite {
                group: Some(5),
                ordinal: 0,
                seq_rank: 0,
            },
            OrderSite {
                group: Some(5),
                ordinal: 1,
                seq_rank: 1,
            },
        ],
    }
}

#[test]
fn order_handles_chunked_sequential_parallel_interleaved_and_host_records() {
    let t = order_tables_fixture();

    // Flip duality on all KeyOrd variants.
    for ord in [
        KeyOrd::Equal,
        KeyOrd::Ancestor,
        KeyOrd::Descendant,
        KeyOrd::Before,
        KeyOrd::After,
        KeyOrd::Concurrent,
    ] {
        assert_eq!(ord.flip().flip(), ord);
    }

    // Chunked(2): items 0 and 1 concurrent, both before items 2 and 3.
    let e0 = parse("each~0_c").unwrap();
    let e1 = parse("each~1_c").unwrap();
    let e2 = parse("each~2_c").unwrap();
    let e3 = parse("each~3_c").unwrap();
    assert_eq!(compare(&e0, &e1, &t), KeyOrd::Concurrent);
    assert_eq!(compare(&e0, &e2, &t), KeyOrd::Before);
    assert_eq!(compare(&e2, &e1, &t), KeyOrd::After);
    assert_eq!(compare(&e2, &e3, &t), KeyOrd::Concurrent);

    // Concurrent pass mode: any distinct passes are concurrent.
    assert_eq!(
        compare(
            &parse("par-each~0_c").unwrap(),
            &parse("par-each~10_c").unwrap(),
            &t
        ),
        KeyOrd::Concurrent
    );

    // Sequential vs sibling Parallel forms.
    let a = parse("a_e0").unwrap();
    let b = parse("b_e0").unwrap();
    let c = parse("c_e0").unwrap();
    let d = parse("d_e0").unwrap();
    assert_eq!(compare(&a, &b, &t), KeyOrd::Concurrent);
    assert_eq!(compare(&c, &d, &t), KeyOrd::Concurrent);
    assert_eq!(compare(&a, &c, &t), KeyOrd::Before);
    assert_eq!(compare(&b, &d, &t), KeyOrd::Before);
    assert_eq!(compare(&d, &a, &t), KeyOrd::After);

    // Interleaved sites, passes, and child steps inside `seq` and `each`.
    let each_clock = parse("each_e0").unwrap();
    let each_pass0 = parse("each~0_c").unwrap();
    let each_after = parse("each_e1").unwrap();
    assert_eq!(compare(&each_clock, &each_pass0, &t), KeyOrd::Before);
    assert_eq!(compare(&each_pass0, &each_after, &t), KeyOrd::Before);
    assert_eq!(compare(&each_clock, &each_after, &t), KeyOrd::Before);

    let seq_pre = parse("seq.pre").unwrap();
    let seq_pass0 = parse("seq~0_e0").unwrap();
    let seq_pass9 = parse("seq~9_e0").unwrap();
    let seq_pass10 = parse("seq~10_e0").unwrap();
    let seq_post = parse("seq.post").unwrap();
    assert_eq!(compare(&seq_pre, &seq_pass0, &t), KeyOrd::Before);
    assert_eq!(compare(&seq_pass9, &seq_pass10, &t), KeyOrd::Before);
    assert_eq!(compare(&seq_pass10, &seq_post, &t), KeyOrd::Before);
    assert_eq!(compare(&seq_pre, &seq_post, &t), KeyOrd::Before);

    // Inside / pass containment.
    let each_out = parse("each").unwrap();
    let each_pair = parse("each_c").unwrap();
    let each_item_child = parse("each~0.inner").unwrap();
    assert_eq!(compare(&each_out, &each_pass0, &t), KeyOrd::Ancestor);
    assert_eq!(compare(&each_pass0, &each_out, &t), KeyOrd::Descendant);
    assert_eq!(compare(&each_pair, &each_pass0, &t), KeyOrd::Ancestor);
    assert_eq!(compare(&each_pass0, &each_item_child, &t), KeyOrd::Ancestor);
    assert_eq!(
        compare(&each_item_child, &each_pass0, &t),
        KeyOrd::Descendant
    );

    // Host records on `seq`: Before outcome, After capture, Concurrent with effects/passes/children/other host records.
    let seq_att1 = parse("seq_a1").unwrap();
    let seq_att2 = parse("seq_a2").unwrap();
    let seq_dead = parse("seq_d").unwrap();
    let seq_pair = parse("seq_c").unwrap();
    let seq_out = parse("seq").unwrap();
    let seq_eff = parse("seq_e0").unwrap();
    assert_eq!(compare(&seq_pair, &seq_att1, &t), KeyOrd::Before);
    assert_eq!(compare(&seq_att1, &seq_out, &t), KeyOrd::Before);
    assert_eq!(compare(&seq_att1, &seq_att1, &t), KeyOrd::Equal);
    assert_eq!(compare(&seq_att1, &seq_att2, &t), KeyOrd::Concurrent);
    assert_eq!(compare(&seq_att1, &seq_dead, &t), KeyOrd::Concurrent);
    assert_eq!(compare(&seq_att1, &seq_eff, &t), KeyOrd::Concurrent);
    assert_eq!(compare(&seq_att1, &seq_pass0, &t), KeyOrd::Concurrent);
    assert_eq!(compare(&seq_att1, &seq_pre, &t), KeyOrd::Concurrent);

    // Unknown step or site falls back to Concurrent (and Equal for identical keys).
    let unk1 = parse("unknown_e0").unwrap();
    let unk2 = parse("unknown_e1").unwrap();
    assert_eq!(compare(&unk1, &unk1, &t), KeyOrd::Equal);
    assert_eq!(compare(&unk1, &unk2, &t), KeyOrd::Concurrent);
    assert_eq!(compare(&unk1, &a, &t), KeyOrd::Concurrent);

    // Chunked(0) treated as Chunked(1) without division by zero.
    let zero_chunk = OrderTables {
        groups: vec![OrderGroup {
            step_id: "z".to_string(),
            parent: None,
            seq_rank: 0,
            passes: vec![OrderPass {
                mode: PassMode::Chunked(0),
                seq_rank: 0,
            }],
        }],
        sites: vec![],
    };
    assert_eq!(
        compare(
            &parse("z~0_c").unwrap(),
            &parse("z~1_c").unwrap(),
            &zero_chunk
        ),
        KeyOrd::Before
    );
}

fn order_tables_and_keys() -> impl Strategy<Value = (OrderTables, Vec<Key>)> {
    let mode_strat = prop_oneof![
        Just(PassMode::Sequential),
        Just(PassMode::Concurrent),
        (1u32..=4).prop_map(PassMode::Chunked),
    ];
    (mode_strat.clone(), mode_strat).prop_flat_map(|(m_outer, m_each)| {
        let mut tables = OrderTables::default();
        // 0: `root-seq` (Sequential pass 0 rank 1, child `init` rank 0, child `tail` rank 2, site 0 rank 0, site 1 rank 2)
        tables.groups.push(OrderGroup {
            step_id: "root-seq".to_string(),
            parent: None,
            seq_rank: 0,
            passes: vec![OrderPass {
                mode: m_outer,
                seq_rank: 1,
            }],
        });
        // 1: `init` inside `root-seq`
        tables.groups.push(OrderGroup {
            step_id: "init".to_string(),
            parent: Some(0),
            seq_rank: 0,
            passes: vec![],
        });
        // 2: `each` inside `root-seq`
        tables.groups.push(OrderGroup {
            step_id: "each".to_string(),
            parent: Some(0),
            seq_rank: 1,
            passes: vec![OrderPass {
                mode: m_each,
                seq_rank: 0,
            }],
        });
        // 3: `tail` inside `root-seq`
        tables.groups.push(OrderGroup {
            step_id: "tail".to_string(),
            parent: Some(0),
            seq_rank: 2,
            passes: vec![],
        });
        // 4, 5: sibling futures `f1`, `f2` at root
        tables.groups.push(OrderGroup {
            step_id: "f1".to_string(),
            parent: None,
            seq_rank: 1,
            passes: vec![],
        });
        tables.groups.push(OrderGroup {
            step_id: "f2".to_string(),
            parent: None,
            seq_rank: 1,
            passes: vec![],
        });
        // 6: `after` at root
        tables.groups.push(OrderGroup {
            step_id: "after".to_string(),
            parent: None,
            seq_rank: 2,
            passes: vec![],
        });
        // 7: `item-step` inside `each`
        tables.groups.push(OrderGroup {
            step_id: "item-step".to_string(),
            parent: Some(2),
            seq_rank: 0,
            passes: vec![],
        });
        tables.sites = vec![
            OrderSite {
                group: None,
                ordinal: 0,
                seq_rank: 3,
            },
            OrderSite {
                group: Some(0),
                ordinal: 0,
                seq_rank: 0,
            },
            OrderSite {
                group: Some(0),
                ordinal: 1,
                seq_rank: 2,
            },
            OrderSite {
                group: Some(2),
                ordinal: 0,
                seq_rank: 1,
            },
            OrderSite {
                group: Some(4),
                ordinal: 0,
                seq_rank: 0,
            },
            OrderSite {
                group: Some(5),
                ordinal: 0,
                seq_rank: 0,
            },
        ];

        let pool = vec![
            parse("_c").unwrap(),
            parse("_e0").unwrap(),
            parse("root-seq").unwrap(),
            parse("root-seq_c").unwrap(),
            parse("root-seq_a1").unwrap(),
            parse("root-seq_d").unwrap(),
            parse("root-seq_e0").unwrap(),
            parse("root-seq_e1").unwrap(),
            parse("root-seq.init").unwrap(),
            parse("root-seq~0.each").unwrap(),
            parse("root-seq~0.each_c").unwrap(),
            parse("root-seq~0.each~0_c").unwrap(),
            parse("root-seq~0.each~1_c").unwrap(),
            parse("root-seq~0.each~2_c").unwrap(),
            parse("root-seq~0.each~0.item-step").unwrap(),
            parse("root-seq~0.each~2.item-step").unwrap(),
            parse("root-seq~0.each_e0").unwrap(),
            parse("root-seq~1.each~0_c").unwrap(),
            parse("root-seq~2.tail").unwrap(),
            parse("f1_c").unwrap(),
            parse("f1_e0").unwrap(),
            parse("f1").unwrap(),
            parse("f2_c").unwrap(),
            parse("f2_e0").unwrap(),
            parse("f2").unwrap(),
            parse("after").unwrap(),
        ];

        (
            Just(tables),
            prop::collection::vec(prop::sample::select(pool), 3..=12),
        )
    })
}

proptest! {
    #[test]
    fn order_satisfies_partial_order_and_containment_laws(
        (tables, keys) in order_tables_and_keys()
    ) {
        for a in &keys {
            prop_assert_eq!(compare(a, a, &tables), KeyOrd::Equal);
            prop_assert_ne!(compare(a, a, &tables), KeyOrd::Before);
            prop_assert_ne!(compare(a, a, &tables), KeyOrd::Concurrent);
        }

        for a in &keys {
            for b in &keys {
                let ab = compare(a, b, &tables);
                let ba = compare(b, a, &tables);
                prop_assert_eq!(ab, ba.flip(), "flip duality failed for {} vs {}", a, b);

                if ab == KeyOrd::Before {
                    prop_assert_ne!(ba, KeyOrd::Before);
                }
                if ab == KeyOrd::Concurrent {
                    prop_assert_eq!(ba, KeyOrd::Concurrent);
                }

                // Prefix containment matches `Ancestor` / `Descendant` when comparing against
                // `Outcome` or `Capture` keys (records without `seq_rank` interleaving).
                let b_is_container_record = b.record().is_none()
                    || b.record().is_some_and(|r| r.kind() == Kind::Capture);
                if b_is_container_record && !b.frames().is_empty() {
                    let b_path = b.frame_path();
                    let a_text = a.to_string();
                    let a_inside_b = inside(&b_path).iter().any(|p| p.contains(&a_text));
                    prop_assert_eq!(
                        ab == KeyOrd::Descendant,
                        a_inside_b,
                        "containment mismatch for {} inside {}",
                        a,
                        b
                    );
                }
            }
        }

        // `Before` transitivity across operational keys (excluding `Outcome` and `Capture`
        // boundary records, where `Child < Effect < Outcome` yields `Descendant` on `(Child, Outcome)`).
        let causal_keys: Vec<&Key> = keys
            .iter()
            .filter(|k| k.record().is_some_and(|r| r.kind() != Kind::Capture))
            .collect();
        for a in &causal_keys {
            for b in &causal_keys {
                if compare(a, b, &tables) != KeyOrd::Before {
                    continue;
                }
                for c in &causal_keys {
                    if compare(b, c, &tables) == KeyOrd::Before {
                        prop_assert_eq!(
                            compare(a, c, &tables),
                            KeyOrd::Before,
                            "transitivity failed for {} < {} < {}",
                            a,
                            b,
                            c
                        );
                    }
                }
            }
        }
    }
}
