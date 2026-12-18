// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Lossless structured projections for visual Studio builders:
//! - [`ConditionSpec`] for `If` / `Cond` / `While` condition builders
//! - [`ReturnPayloadSpec`] for `Finish` (Done) return map builders
//!
//! Any expression that fits the structured grammar projects cleanly to typed
//! fields and round-trips back to canonical Runtara Lisp via `apply_ui_edit`.
//! Any expression outside the structured subset projects to `Raw { expr }`
//! without losing source fidelity.

use runtara_lisp::ast::{Expr, LispWorkflow, PureOp};
use runtara_lisp::span::Spanned;
use runtara_lisp_analysis::format::format_spanned_expr_in_workflow;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Supported comparison operators in the visual Condition builder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum ConditionOp {
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
    Contains,
    Blank,
    Truthy,
    Falsy,
}

/// Lossless structured projection of a boolean condition expression.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ConditionSpec {
    #[serde(rename_all = "camelCase")]
    Compare {
        field_path: Vec<String>,
        op: ConditionOp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<Value>,
    },
    #[serde(rename_all = "camelCase")]
    All { rules: Vec<ConditionSpec> },
    #[serde(rename_all = "camelCase")]
    Any { rules: Vec<ConditionSpec> },
    #[serde(rename_all = "camelCase")]
    Raw { expr: String },
}

/// One key/expression pair in a structured workflow return map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ReturnFieldSpec {
    pub key: String,
    pub expr: String,
}

/// Lossless structured projection of the workflow's `Finish` return value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ReturnPayloadSpec {
    #[serde(rename_all = "camelCase")]
    Fields { fields: Vec<ReturnFieldSpec> },
    #[serde(rename_all = "camelCase")]
    Raw { expr: String },
}

impl ConditionSpec {
    /// Project a Lisp condition AST into a lossless [`ConditionSpec`].
    pub fn from_expr(wf: &LispWorkflow, spanned: &Spanned<Expr>) -> Self {
        if let Some(parsed) = parse_structured_condition(&spanned.node) {
            return parsed;
        }
        Self::Raw {
            expr: format_spanned_expr_in_workflow(wf, spanned),
        }
    }

    /// Whether lowering this spec emits `runtara.string` helpers (`includes?` or `blank?`).
    pub fn needs_string_require(&self) -> bool {
        match self {
            Self::Compare { op, .. } => matches!(op, ConditionOp::Contains | ConditionOp::Blank),
            Self::All { rules } | Self::Any { rules } => {
                rules.iter().any(Self::needs_string_require)
            }
            Self::Raw { .. } => false,
        }
    }

    /// Render this spec into canonical Runtara Lisp source using `str_alias` for string ops.
    pub fn to_lisp(&self, str_alias: &str) -> String {
        match self {
            Self::Raw { expr } => {
                let trimmed = expr.trim();
                if trimmed.is_empty() {
                    "true".to_string()
                } else {
                    trimmed.to_string()
                }
            }
            Self::All { rules } => match rules.len() {
                0 => "true".to_string(),
                1 => rules[0].to_lisp(str_alias),
                _ => {
                    let parts: Vec<String> = rules.iter().map(|r| r.to_lisp(str_alias)).collect();
                    format!("(and {})", parts.join(" "))
                }
            },
            Self::Any { rules } => match rules.len() {
                0 => "false".to_string(),
                1 => rules[0].to_lisp(str_alias),
                _ => {
                    let parts: Vec<String> = rules.iter().map(|r| r.to_lisp(str_alias)).collect();
                    format!("(or {})", parts.join(" "))
                }
            },
            Self::Compare {
                field_path,
                op,
                value,
            } => {
                let field_expr = render_field_path(field_path);
                let val_expr = render_lisp_literal(value.as_ref().unwrap_or(&Value::Null));
                match op {
                    ConditionOp::Eq => format!("(= {field_expr} {val_expr})"),
                    ConditionOp::Neq => format!("(not= {field_expr} {val_expr})"),
                    ConditionOp::Gt => format!("(> {field_expr} {val_expr})"),
                    ConditionOp::Gte => format!("(>= {field_expr} {val_expr})"),
                    ConditionOp::Lt => format!("(< {field_expr} {val_expr})"),
                    ConditionOp::Lte => format!("(<= {field_expr} {val_expr})"),
                    ConditionOp::Contains => {
                        format!("({str_alias}/includes? {field_expr} {val_expr})")
                    }
                    ConditionOp::Blank => format!("({str_alias}/blank? {field_expr})"),
                    ConditionOp::Truthy => field_expr,
                    ConditionOp::Falsy => format!("(not {field_expr})"),
                }
            }
        }
    }
}

impl ReturnPayloadSpec {
    /// Project a workflow tail return expression into a lossless [`ReturnPayloadSpec`].
    pub fn from_expr(wf: &LispWorkflow, spanned: &Spanned<Expr>) -> Self {
        match &spanned.node {
            Expr::Map(entries) => Self::Fields {
                fields: entries
                    .iter()
                    .map(|(k, v)| ReturnFieldSpec {
                        key: k.node.as_str().to_string(),
                        expr: format_spanned_expr_in_workflow(wf, v),
                    })
                    .collect(),
            },
            _ => Self::Raw {
                expr: format_spanned_expr_in_workflow(wf, spanned),
            },
        }
    }

    /// Render this spec into canonical Runtara Lisp source.
    pub fn to_lisp(&self) -> String {
        match self {
            Self::Raw { expr } => {
                let trimmed = expr.trim();
                if trimmed.is_empty() {
                    "nil".to_string()
                } else {
                    trimmed.to_string()
                }
            }
            Self::Fields { fields } => {
                if fields.is_empty() {
                    return "{}".to_string();
                }
                let mut pairs = Vec::with_capacity(fields.len());
                for f in fields {
                    let key = f.key.trim().trim_start_matches(':');
                    if key.is_empty() {
                        continue;
                    }
                    let val = f.expr.trim();
                    let val = if val.is_empty() { "nil" } else { val };
                    pairs.push(format!(":{key} {val}"));
                }
                format!("{{{}}}", pairs.join(" "))
            }
        }
    }
}

fn parse_structured_condition(expr: &Expr) -> Option<ConditionSpec> {
    match expr {
        Expr::And(items) if !items.is_empty() => {
            let mut rules = Vec::with_capacity(items.len());
            for item in items {
                rules.push(parse_structured_condition(&item.node)?);
            }
            Some(ConditionSpec::All { rules })
        }
        Expr::Or(items) if !items.is_empty() => {
            let mut rules = Vec::with_capacity(items.len());
            for item in items {
                rules.push(parse_structured_condition(&item.node)?);
            }
            Some(ConditionSpec::Any { rules })
        }
        Expr::PureCall { op, args } => match (op, args.as_slice()) {
            (PureOp::Eq | PureOp::Ne, [a, b]) => {
                let cond_op = if matches!(op, PureOp::Eq) {
                    ConditionOp::Eq
                } else {
                    ConditionOp::Neq
                };
                if let (Some(field_path), Some(value)) =
                    (extract_field_path(&a.node), extract_literal(&b.node))
                {
                    Some(ConditionSpec::Compare {
                        field_path,
                        op: cond_op,
                        value: Some(value),
                    })
                } else if let (Some(value), Some(field_path)) =
                    (extract_literal(&a.node), extract_field_path(&b.node))
                {
                    Some(ConditionSpec::Compare {
                        field_path,
                        op: cond_op,
                        value: Some(value),
                    })
                } else {
                    None
                }
            }
            (PureOp::Gt | PureOp::Gte | PureOp::Lt | PureOp::Lte | PureOp::Includes, [a, b]) => {
                let field_path = extract_field_path(&a.node)?;
                let value = extract_literal(&b.node)?;
                let cond_op = match op {
                    PureOp::Gt => ConditionOp::Gt,
                    PureOp::Gte => ConditionOp::Gte,
                    PureOp::Lt => ConditionOp::Lt,
                    PureOp::Lte => ConditionOp::Lte,
                    PureOp::Includes => ConditionOp::Contains,
                    _ => unreachable!(),
                };
                Some(ConditionSpec::Compare {
                    field_path,
                    op: cond_op,
                    value: Some(value),
                })
            }
            (PureOp::StrBlank | PureOp::Empty, [a]) => {
                let field_path = extract_field_path(&a.node)?;
                Some(ConditionSpec::Compare {
                    field_path,
                    op: ConditionOp::Blank,
                    value: None,
                })
            }
            (PureOp::Not, [a]) => {
                let field_path = extract_field_path(&a.node)?;
                Some(ConditionSpec::Compare {
                    field_path,
                    op: ConditionOp::Falsy,
                    value: None,
                })
            }
            (PureOp::Boolean | PureOp::Some, [a]) => {
                let field_path = extract_field_path(&a.node)?;
                Some(ConditionSpec::Compare {
                    field_path,
                    op: ConditionOp::Truthy,
                    value: None,
                })
            }
            _ => None,
        },
        other => {
            let field_path = extract_field_path(other)?;
            Some(ConditionSpec::Compare {
                field_path,
                op: ConditionOp::Truthy,
                value: None,
            })
        }
    }
}

fn extract_field_path(expr: &Expr) -> Option<Vec<String>> {
    match expr {
        Expr::Var(name) => Some(vec![name.clone()]),
        Expr::KeywordLookup {
            key,
            target,
            default: None,
        } => {
            let mut path = extract_field_path(&target.node)?;
            path.push(key.clone());
            Some(path)
        }
        Expr::PureCall {
            op: PureOp::Get,
            args,
        } if args.len() == 2 => {
            let mut path = extract_field_path(&args[0].node)?;
            match &args[1].node {
                Expr::Keyword(k) | Expr::Str(k) => {
                    path.push(k.clone());
                    Some(path)
                }
                _ => None,
            }
        }
        Expr::PureCall {
            op: PureOp::GetIn,
            args,
        } if args.len() == 2 => {
            let mut path = extract_field_path(&args[0].node)?;
            let Expr::Vector(keys) = &args[1].node else {
                return None;
            };
            if keys.is_empty() {
                return None;
            }
            for k in keys {
                match &k.node {
                    Expr::Keyword(s) | Expr::Str(s) => path.push(s.clone()),
                    _ => return None,
                }
            }
            Some(path)
        }
        _ => None,
    }
}

fn extract_literal(expr: &Expr) -> Option<Value> {
    Some(match expr {
        Expr::Nil => Value::Null,
        Expr::Bool(b) => Value::Bool(*b),
        Expr::Int(i) => Value::from(*i),
        Expr::Float(f) => serde_json::Number::from_f64(*f).map(Value::Number)?,
        Expr::Str(s) => Value::String(s.clone()),
        Expr::Keyword(k) => Value::String(k.clone()),
        _ => return None,
    })
}

fn render_field_path(path: &[String]) -> String {
    let cleaned: Vec<&str> = path
        .iter()
        .map(|s| s.trim().trim_start_matches(':'))
        .filter(|s| !s.is_empty())
        .collect();
    match cleaned.as_slice() {
        [] => "data".to_string(),
        [root] => (*root).to_string(),
        [root, key] => format!("(:{key} {root})"),
        [root, rest @ ..] => {
            let keys: Vec<String> = rest.iter().map(|k| format!(":{k}")).collect();
            format!("(get-in {root} [{}])", keys.join(" "))
        }
    }
}

fn render_lisp_literal(value: &Value) -> String {
    match value {
        Value::Null => "nil".to_string(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()),
        other => serde_json::to_string(other).unwrap_or_else(|_| "nil".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lisp_steps::parse_workflow;
    use serde_json::json;

    #[test]
    fn condition_spec_round_trips_compare_nested_and_compound() {
        let src = r#"(ns demo (:require [runtara.core :as wf] [runtara.string :as str]))
(def config {:name "Demo"})
(defn run [data]
  (if (and (> (:amount data) 500)
           (str/includes? (get-in data [:customer :email]) "@acme.com")
           (not (:bypass data)))
    {:ok true}
    {:ok false}))"#;
        let wf = parse_workflow(src).unwrap();
        let Expr::If { cond, .. } = &wf.body.node else {
            panic!("expected if");
        };
        let spec = ConditionSpec::from_expr(&wf, cond);
        assert_eq!(
            spec,
            ConditionSpec::All {
                rules: vec![
                    ConditionSpec::Compare {
                        field_path: vec!["data".into(), "amount".into()],
                        op: ConditionOp::Gt,
                        value: Some(json!(500)),
                    },
                    ConditionSpec::Compare {
                        field_path: vec!["data".into(), "customer".into(), "email".into()],
                        op: ConditionOp::Contains,
                        value: Some(json!("@acme.com")),
                    },
                    ConditionSpec::Compare {
                        field_path: vec!["data".into(), "bypass".into()],
                        op: ConditionOp::Falsy,
                        value: None,
                    },
                ],
            }
        );
        assert!(spec.needs_string_require());
        assert_eq!(
            spec.to_lisp("str"),
            r#"(and (> (:amount data) 500) (str/includes? (get-in data [:customer :email]) "@acme.com") (not (:bypass data)))"#
        );
    }

    #[test]
    fn condition_spec_falls_back_to_raw_for_custom_expressions() {
        let src = r#"(ns demo (:require [runtara.core :as wf]))
(def config {:name "Demo"})
(defn run [data]
  (if (> (+ (:a data) (:b data)) 10)
    1
    2))"#;
        let wf = parse_workflow(src).unwrap();
        let Expr::If { cond, .. } = &wf.body.node else {
            panic!("expected if");
        };
        let spec = ConditionSpec::from_expr(&wf, cond);
        assert!(matches!(spec, ConditionSpec::Raw { .. }));
    }

    #[test]
    fn return_payload_spec_round_trips_map_and_raw() {
        let src = r#"(ns demo (:require [runtara.core :as wf]))
(def config {:name "Demo"})
(defn run [data]
  {:approved true :orderId (:orderId data)})"#;
        let wf = parse_workflow(src).unwrap();
        let spec = ReturnPayloadSpec::from_expr(&wf, &wf.body);
        assert_eq!(
            spec,
            ReturnPayloadSpec::Fields {
                fields: vec![
                    ReturnFieldSpec {
                        key: "approved".into(),
                        expr: "true".into(),
                    },
                    ReturnFieldSpec {
                        key: "orderId".into(),
                        expr: "(:orderId data)".into(),
                    },
                ],
            }
        );
        assert_eq!(spec.to_lisp(), "{:approved true :orderId (:orderId data)}");
    }
}
