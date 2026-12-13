// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara's settings of a workflow: the keys of `(def config {...})` that
//! the language does not read.
//!
//! The language keeps a workflow's name, description, inputs, outputs and
//! variables, and hands every other key over as it was written. These are
//! Runtara's: whether a run is recorded, the shape of its state, how runs
//! with the same label behave, how parked runs behave on upgrade
//! (`:on-upgrade`), and its time limits. A key that is neither the language's
//! nor one of these is refused.

use std::collections::{BTreeMap, HashSet};

use runtara_lisp::ast::{LispSchemaField, LispWorkflow};
use runtara_lisp::sexpr::SExpr;
use runtara_lisp::{Diagnostic, Spanned};
use serde_json::Value;

use super::read::schema_fields;
use crate::{LabelConcurrency, OnUpgrade};

/// How long a run waits on rate limits in all, when its workflow does not say.
pub const DEFAULT_RATE_LIMIT_BUDGET_MS: u64 = 60_000;

/// The keys of a workflow's header that are Runtara's.
pub const SETTING_KEYS: [&str; 10] = [
    "state",
    "durable",
    "rate-limit-budget-ms",
    "execution-timeout-ms",
    "max-lifetime",
    "label-concurrency",
    "label-required",
    "keep-latest-per-label",
    "carry-state-forward",
    "on-upgrade",
];

/// Runtara's settings of a workflow.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowSettings {
    /// The shape of the state a run publishes.
    pub state: BTreeMap<String, LispSchemaField>,
    /// Whether a run's steps are recorded.
    pub durable: Option<bool>,
    /// How long a run waits on rate limits in all, in milliseconds.
    pub rate_limit_budget_ms: u64,
    pub execution_timeout_ms: Option<u64>,
    /// How long a run may live, as written: `"30d"`.
    pub max_lifetime: Option<String>,
    pub label_concurrency: Option<LabelConcurrency>,
    pub label_required: Option<bool>,
    pub keep_latest_per_label: Option<bool>,
    pub carry_state_forward: Option<bool>,
    /// What a run does when the workflow's runs are moved onto a newer
    /// version and a step needs a decision.
    pub on_upgrade: Option<OnUpgrade>,
}

impl Default for WorkflowSettings {
    fn default() -> Self {
        Self {
            state: BTreeMap::new(),
            durable: None,
            rate_limit_budget_ms: DEFAULT_RATE_LIMIT_BUDGET_MS,
            execution_timeout_ms: None,
            max_lifetime: None,
            label_concurrency: None,
            label_required: None,
            keep_latest_per_label: None,
            carry_state_forward: None,
            on_upgrade: None,
        }
    }
}

/// A run's `:max-lifetime` in seconds: a whole number and a unit, `s`, `m`,
/// `h`, `d`, `w` or `y` (365 days). `None` for anything else, and for zero.
pub fn parse_lifetime_secs(text: &str) -> Option<u64> {
    let text = text.trim();
    let unit_at = text.find(|c: char| !c.is_ascii_digit())?;
    let (digits, unit) = text.split_at(unit_at);
    let n: u64 = digits.parse().ok()?;
    let per = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        "y" => 31_536_000,
        _ => return None,
    };
    n.checked_mul(per).filter(|secs| *secs > 0)
}

fn wrong(what: &str, value: &Spanned<SExpr>) -> Diagnostic {
    Diagnostic::error("L023", what.to_string(), value.span)
}

fn flag(value: &Spanned<SExpr>, key: &str) -> Result<bool, Diagnostic> {
    match value.node {
        SExpr::Bool(b) => Ok(b),
        _ => Err(wrong(&format!("`:{key}` must be `true` or `false`"), value)),
    }
}

fn whole(value: &Spanned<SExpr>, key: &str, least: u64) -> Result<u64, Diagnostic> {
    match value.node {
        SExpr::Int(n) if u64::try_from(n).is_ok_and(|n| n >= least) => Ok(n as u64),
        _ => Err(wrong(
            &format!("`:{key}` must be a whole number of at least {least}"),
            value,
        )),
    }
}

/// The JSON a written literal is: of nothing that is computed.
fn literal(value: &SExpr) -> Option<Value> {
    Some(match value {
        SExpr::Nil => Value::Null,
        SExpr::Bool(b) => Value::Bool(*b),
        SExpr::Int(n) => Value::from(*n),
        SExpr::Float(f) => Value::from(*f),
        SExpr::Str(text) | SExpr::Keyword(text) => Value::String(text.clone()),
        SExpr::Vector(items) => Value::Array(
            items
                .iter()
                .map(|item| literal(&item.node))
                .collect::<Option<_>>()?,
        ),
        SExpr::Map(entries) => {
            let mut object = serde_json::Map::new();
            for (key, entry) in entries {
                let (SExpr::Keyword(name) | SExpr::Str(name)) = &key.node else {
                    return None;
                };
                object.insert(name.clone(), literal(&entry.node)?);
            }
            Value::Object(object)
        }
        _ => return None,
    })
}

/// Runtara's settings of `workflow`, from the header keys the language left
/// unread. A key Runtara has no setting for is refused, as is one written
/// twice.
pub fn read_settings(workflow: &LispWorkflow) -> Result<WorkflowSettings, Diagnostic> {
    let mut settings = WorkflowSettings::default();
    let mut seen = HashSet::new();
    for (key, value) in &workflow.settings {
        if !seen.insert(key.as_str()) {
            return Err(Diagnostic::error(
                "L012",
                format!("duplicate config option `:{key}`"),
                value.span,
            ));
        }
        match key.as_str() {
            "state" => {
                let json = literal(&value.node).ok_or_else(|| {
                    wrong("`:state` must be written out as a map of fields", value)
                })?;
                settings.state = schema_fields(&json, value.span)?;
            }
            "durable" => settings.durable = Some(flag(value, key)?),
            "rate-limit-budget-ms" => settings.rate_limit_budget_ms = whole(value, key, 0)?,
            "execution-timeout-ms" => settings.execution_timeout_ms = Some(whole(value, key, 1)?),
            "max-lifetime" => {
                let SExpr::Str(text) = &value.node else {
                    return Err(wrong("`:max-lifetime` must be a string", value));
                };
                if parse_lifetime_secs(text).is_none() {
                    return Err(wrong(
                        "`:max-lifetime` is a positive duration: a whole number and `s`, `m`, `h`, `d`, `w` or `y`",
                        value,
                    )
                    .with_hint("e.g. `:max-lifetime \"30d\"`"));
                }
                settings.max_lifetime = Some(text.clone());
            }
            "label-concurrency" => {
                settings.label_concurrency = Some(match &value.node {
                    SExpr::Keyword(name) => match name.as_str() {
                        "allow" => LabelConcurrency::Allow,
                        "queue" => LabelConcurrency::Queue,
                        "refuse" => LabelConcurrency::Refuse,
                        "once" => LabelConcurrency::Once,
                        other => {
                            return Err(wrong(
                                &format!(
                                    "invalid `:label-concurrency` `:{other}` (expected `:allow`, `:queue`, `:refuse`, or `:once`)"
                                ),
                                value,
                            ));
                        }
                    },
                    _ => return Err(wrong("`:label-concurrency` must be a keyword", value)),
                });
            }
            "label-required" => settings.label_required = Some(flag(value, key)?),
            "keep-latest-per-label" => settings.keep_latest_per_label = Some(flag(value, key)?),
            "carry-state-forward" => settings.carry_state_forward = Some(flag(value, key)?),
            "on-upgrade" => {
                settings.on_upgrade = Some(match &value.node {
                    SExpr::Keyword(name) => OnUpgrade::parse(name).ok_or_else(|| {
                        wrong(
                            &format!(
                                "invalid `:on-upgrade` `:{name}` (expected `:skip`, `:run`, or `:pin`)"
                            ),
                            value,
                        )
                    })?,
                    _ => return Err(wrong("`:on-upgrade` must be a keyword", value)),
                });
            }
            other => {
                let mut accepted = vec!["name", "description", "inputs", "outputs", "variables"];
                accepted.extend(SETTING_KEYS);
                let listed: Vec<String> = accepted.iter().map(|k| format!("`:{k}`")).collect();
                return Err(Diagnostic::error(
                    "L021",
                    format!("unknown workflow config key `:{other}`"),
                    value.span,
                )
                .with_hint(format!("accepted: {}", listed.join(", "))));
            }
        }
    }
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp::parse_workflow;

    fn settings(config: &str) -> Result<WorkflowSettings, Diagnostic> {
        let source = format!("(ns demo)\n(def config {config})\n(defn run [_] nil)");
        read_settings(&parse_workflow(&source).unwrap_or_else(|d| panic!("{d}\n{source}")))
    }

    #[test]
    fn the_header_keys_the_language_leaves_are_runtara_s_settings() {
        let read = settings(
            r#"{:name "Order" :durable false :rate-limit-budget-ms 5000 :execution-timeout-ms 30000
                :max-lifetime "30d" :label-concurrency :queue :label-required true
                :keep-latest-per-label true :carry-state-forward false :on-upgrade :skip
                :state {:stage {:type :string :enum ["new" "done"]} :n {:type :integer :required true}}}"#,
        )
        .unwrap();
        assert_eq!(read.durable, Some(false));
        assert_eq!(read.rate_limit_budget_ms, 5000);
        assert_eq!(read.execution_timeout_ms, Some(30_000));
        assert_eq!(read.max_lifetime.as_deref(), Some("30d"));
        assert_eq!(read.label_concurrency, Some(LabelConcurrency::Queue));
        assert_eq!(read.on_upgrade, Some(OnUpgrade::Skip));
        assert_eq!(
            (
                read.label_required,
                read.keep_latest_per_label,
                read.carry_state_forward
            ),
            (Some(true), Some(true), Some(false))
        );
        assert!(read.state["n"].required);
        assert_eq!(
            read.state["stage"].enum_values.as_ref().map(Vec::len),
            Some(2)
        );

        // With none written, a workflow has the defaults.
        assert_eq!(
            settings(r#"{:name "Order"}"#).unwrap(),
            WorkflowSettings::default()
        );
    }

    #[test]
    fn a_setting_runtara_does_not_have_or_cannot_read_is_refused() {
        let unknown = settings(r#"{:name "x" :retries 3}"#).unwrap_err();
        assert_eq!(unknown.code, "L021");
        assert!(unknown.message.contains("`:retries`"), "{unknown}");
        assert_eq!(settings(r#"{:durable "yes"}"#).unwrap_err().code, "L023");
        assert_eq!(
            settings(r#"{:max-lifetime "soon"}"#).unwrap_err().code,
            "L023"
        );
        assert_eq!(
            settings("{:label-concurrency :sometimes}")
                .unwrap_err()
                .code,
            "L023"
        );
        assert_eq!(
            settings("{:execution-timeout-ms 0}").unwrap_err().code,
            "L023"
        );
        assert_eq!(settings("{:on-upgrade :later}").unwrap_err().code, "L023");
        assert_eq!(
            settings(r#"{:on-upgrade "skip"}"#).unwrap_err().code,
            "L023"
        );
        assert_eq!(parse_lifetime_secs("2w"), Some(1_209_600));
        assert_eq!(parse_lifetime_secs("0d"), None);
    }
}
