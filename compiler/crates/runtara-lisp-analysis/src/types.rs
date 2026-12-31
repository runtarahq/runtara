// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cross-step flow-sensitive occurrence & refinement type inference for Runtara Lisp.
//!
//! Leverages three structural properties of the language:
//! - all values are immutable (`RValue`), so there is no aliasing;
//! - `defn-` helpers are non-recursive, enabling call-site polymorphism without annotations;
//! - `(def config {:inputs ... :outputs ... :variables ...})` and `EffectSignature` carry
//!   structured schemas (fields, items, nullability, enums, and `:required-when` conditions).
//!
//! Every inference rule is conservative: whenever a type is unknown or ambiguous, it widens
//! to [`StaticType::Any`] so valid workflows are never rejected by prover incompleteness.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use runtara_lisp::ast::*;
use runtara_lisp::effect::{EffectDeclarations, EffectInput, EffectType, EffectTypeKind, FormKind};
use runtara_lisp::node_ids::NodeIdMap;
use runtara_lisp::span::{Diagnostic, FixKind, NodeId, Span, Spanned};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::suggest::{format_did_you_mean, suggest};
use crate::validate::{ValidationOptions, fold_constant};

/// Maximum recursion depth when inferring call-site polymorphic `defn-` helpers.
const MAX_HELPER_DEPTH: usize = 8;

/// Static type of a value in Runtara Lisp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StaticType {
    Any,
    Null,
    Boolean,
    Integer,
    Number,
    String {
        enum_values: Option<Vec<String>>,
    },
    Array {
        items: Box<StaticType>,
    },
    Set,
    Object {
        /// `None` = open object (arbitrary keys allowed, e.g. HTTP headers or untyped `data`).
        /// `Some` = closed/known schema fields.
        fields: Option<BTreeMap<String, ObjectField>>,
        /// Whether this object is the workflow's root `:inputs` (`data`), so unknown-field
        /// reads report `E029` rather than `E031`.
        is_workflow_inputs: bool,
    },
    /// Value may be `nil` or the inner non-null type.
    Nullable(Box<StaticType>),
}

/// One field in a known object schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ObjectField {
    pub(crate) ty: StaticType,
    /// Optional `:required-when` condition from workflow `:inputs` schema (`{"field", "equals"|"notEquals"}`).
    pub(crate) required_when: Option<Value>,
}

impl StaticType {
    pub(crate) fn string() -> Self {
        Self::String { enum_values: None }
    }

    pub(crate) fn string_enum(values: Vec<String>) -> Self {
        Self::String {
            enum_values: Some(values),
        }
    }

    pub(crate) fn open_object() -> Self {
        Self::Object {
            fields: None,
            is_workflow_inputs: false,
        }
    }

    pub(crate) fn nullable(inner: Self) -> Self {
        match inner {
            Self::Any | Self::Null | Self::Nullable(_) => inner,
            other => Self::Nullable(Box::new(other)),
        }
    }

    pub(crate) fn strip_nullable(self) -> Self {
        match self {
            Self::Nullable(inner) => *inner,
            other => other,
        }
    }

    pub(crate) fn is_nullable(&self) -> bool {
        matches!(self, Self::Nullable(_))
    }

    pub(crate) fn from_data_type(dt: DataType) -> Self {
        match dt {
            DataType::String | DataType::Connection => Self::string(),
            DataType::Integer => Self::Integer,
            DataType::Number => Self::Number,
            DataType::Boolean => Self::Boolean,
            DataType::Array => Self::Array {
                items: Box::new(Self::Any),
            },
            DataType::Object | DataType::File => Self::open_object(),
        }
    }

    pub(crate) fn from_effect_type(et: &EffectType) -> Self {
        let base = match et.kind {
            EffectTypeKind::Any => Self::Any,
            EffectTypeKind::Null => Self::Null,
            EffectTypeKind::Boolean => Self::Boolean,
            EffectTypeKind::Integer => Self::Integer,
            EffectTypeKind::Number => Self::Number,
            EffectTypeKind::String => Self::String {
                enum_values: et.enum_values.clone(),
            },
            EffectTypeKind::Array => Self::Array {
                items: Box::new(
                    et.items
                        .as_deref()
                        .map(Self::from_effect_type)
                        .unwrap_or(Self::Any),
                ),
            },
            EffectTypeKind::Object => {
                let fields = et.fields.as_ref().map(|map| {
                    map.iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                ObjectField {
                                    ty: Self::from_effect_type(v),
                                    required_when: None,
                                },
                            )
                        })
                        .collect()
                });
                Self::Object {
                    fields,
                    is_workflow_inputs: false,
                }
            }
        };
        if et.nullable {
            Self::nullable(base)
        } else {
            base
        }
    }

    pub(crate) fn from_schema_field(field: &LispSchemaField, is_input_root_field: bool) -> Self {
        let base = match field.field_type {
            DataType::String | DataType::Connection => {
                let enum_values = field.enum_values.as_ref().and_then(|vals| {
                    let strings: Option<Vec<String>> = vals
                        .iter()
                        .map(|v| v.as_str().map(str::to_string))
                        .collect();
                    strings.filter(|s| !s.is_empty())
                });
                Self::String { enum_values }
            }
            DataType::Integer => Self::Integer,
            DataType::Number => Self::Number,
            DataType::Boolean => Self::Boolean,
            DataType::Array => Self::Array {
                items: Box::new(
                    field
                        .items
                        .as_deref()
                        .map(|i| Self::from_schema_field(i, false))
                        .unwrap_or(Self::Any),
                ),
            },
            DataType::Object | DataType::File => {
                let fields = field
                    .properties
                    .as_ref()
                    .filter(|p| !p.is_empty())
                    .map(|props| {
                        props
                            .iter()
                            .map(|(k, v)| {
                                (
                                    k.clone(),
                                    ObjectField {
                                        ty: Self::from_schema_field(v, true),
                                        required_when: v
                                            .required_when
                                            .as_ref()
                                            .and_then(SchemaCondition::to_field_condition),
                                    },
                                )
                            })
                            .collect()
                    });
                Self::Object {
                    fields,
                    is_workflow_inputs: is_input_root_field && fields_present(&field.properties),
                }
            }
        };
        let may_be_null = field.nullable == Some(true)
            || (is_input_root_field && !field.required && field.default.is_none());
        if may_be_null {
            Self::nullable(base)
        } else {
            base
        }
    }

    pub(crate) fn from_json_value(v: &Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::Bool(_) => Self::Boolean,
            Value::Number(n) if n.is_i64() || n.is_u64() => Self::Integer,
            Value::Number(_) => Self::Number,
            Value::String(s) => Self::string_enum(vec![s.clone()]),
            Value::Array(_) => Self::Array {
                items: Box::new(Self::Any),
            },
            Value::Object(_) => Self::open_object(),
        }
    }

    /// Convert this inferred static type into the public serializable [`EffectType`] schema.
    pub(crate) fn to_effect_type(&self) -> EffectType {
        match self {
            Self::Any => EffectType::any(),
            Self::Null => EffectType::null(),
            Self::Boolean => EffectType::boolean(),
            Self::Integer => EffectType::integer(),
            Self::Number => EffectType::number(),
            Self::String { enum_values } => EffectType {
                kind: EffectTypeKind::String,
                nullable: false,
                fields: None,
                items: None,
                enum_values: enum_values.clone(),
            },
            Self::Array { items } => EffectType::array(items.to_effect_type()),
            Self::Set => EffectType::array(EffectType::any()),
            Self::Object {
                fields: Some(fs), ..
            } => EffectType::object(fs.iter().map(|(k, f)| (k.clone(), f.ty.to_effect_type()))),
            Self::Object { fields: None, .. } => EffectType::open_object(),
            Self::Nullable(inner) => {
                let mut out = inner.to_effect_type();
                out.nullable = true;
                out
            }
        }
    }

    pub(crate) fn display_name(&self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Null => "null",
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::String { .. } => "string",
            Self::Array { .. } => "array",
            Self::Set => "set",
            Self::Object { .. } => "object",
            Self::Nullable(inner) => inner.display_name(),
        }
    }

    /// Least upper bound of two branch types.
    pub(crate) fn join(a: Self, b: Self) -> Self {
        if a == b {
            return a;
        }
        match (a, b) {
            (Self::Any, _) | (_, Self::Any) => Self::Any,
            (Self::Null, other) | (other, Self::Null) => Self::nullable(other),
            (Self::Nullable(x), Self::Nullable(y)) => Self::nullable(Self::join(*x, *y)),
            (Self::Nullable(x), y) | (y, Self::Nullable(x)) => Self::nullable(Self::join(*x, y)),
            (Self::Integer, Self::Number) | (Self::Number, Self::Integer) => Self::Number,
            (Self::String { enum_values: ea }, Self::String { enum_values: eb }) => {
                let merged = match (ea, eb) {
                    (Some(mut va), Some(vb)) => {
                        for item in vb {
                            if !va.contains(&item) {
                                va.push(item);
                            }
                        }
                        Some(va)
                    }
                    _ => None,
                };
                Self::String {
                    enum_values: merged,
                }
            }
            (Self::Array { items: ia }, Self::Array { items: ib }) => Self::Array {
                items: Box::new(Self::join(*ia, *ib)),
            },
            (
                Self::Object {
                    fields: Some(fa),
                    is_workflow_inputs: ia,
                },
                Self::Object {
                    fields: Some(fb),
                    is_workflow_inputs: ib,
                },
            ) => {
                let mut merged = BTreeMap::new();
                let all_keys: BTreeSet<&String> = fa.keys().chain(fb.keys()).collect();
                for k in all_keys {
                    let ty = match (fa.get(k), fb.get(k)) {
                        (Some(a), Some(b)) => Self::join(a.ty.clone(), b.ty.clone()),
                        (Some(only), None) | (None, Some(only)) => Self::nullable(only.ty.clone()),
                        (None, None) => unreachable!(),
                    };
                    merged.insert(
                        k.clone(),
                        ObjectField {
                            ty,
                            required_when: None,
                        },
                    );
                }
                Self::Object {
                    fields: Some(merged),
                    is_workflow_inputs: ia && ib,
                }
            }
            (Self::Object { .. }, Self::Object { .. }) => Self::open_object(),
            _ => Self::Any,
        }
    }

    /// Whether a non-null `self` is compatible with a declared `DataType`.
    pub(crate) fn compatible_with_data_type(&self, expected: DataType) -> bool {
        let base = match self {
            Self::Nullable(inner) => inner.as_ref(),
            other => other,
        };
        match (expected, base) {
            (_, Self::Any) => true,
            (DataType::String | DataType::Connection, Self::String { .. }) => true,
            (DataType::Integer, Self::Integer) => true,
            (DataType::Number, Self::Integer | Self::Number) => true,
            (DataType::Boolean, Self::Boolean) => true,
            (DataType::Array, Self::Array { .. }) => true,
            (DataType::Object, Self::Object { .. }) => true,
            // File inputs may be either a file descriptor object or a file ID/path string.
            (DataType::File, Self::Object { .. } | Self::String { .. }) => true,
            _ => false,
        }
    }

    /// Whether a non-null `self` is compatible with a declared [`EffectType`].
    pub(crate) fn compatible_with_effect_type(&self, expected: &EffectType) -> bool {
        let base = match self {
            Self::Nullable(inner) => inner.as_ref(),
            other => other,
        };
        matches!(
            (expected.kind, base),
            (EffectTypeKind::Any, _)
                | (_, Self::Any)
                | (EffectTypeKind::Null, Self::Null)
                | (EffectTypeKind::Boolean, Self::Boolean)
                | (EffectTypeKind::Integer, Self::Integer)
                | (EffectTypeKind::Number, Self::Integer | Self::Number)
                | (EffectTypeKind::String, Self::String { .. })
                | (EffectTypeKind::Array, Self::Array { .. })
                | (EffectTypeKind::Object, Self::Object { .. })
        )
    }
}

fn fields_present(props: &Option<BTreeMap<String, LispSchemaField>>) -> bool {
    props.as_ref().is_some_and(|p| !p.is_empty())
}

/// Flow-sensitive equality/inequality fact active in a branch (`target.field == val` or `!= val`).
#[derive(Debug, Clone, PartialEq)]
struct FieldFact {
    target_var: String,
    field: String,
    equals: bool,
    value: Value,
}

/// Where an in-scope lexical binding originates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BindingOrigin {
    DataParam,
    CtxParam,
    LetBinding,
    StepOutput,
    LoopBinding,
    SplitItem,
    SplitIndex,
    HandlerError,
    FnParam,
}

/// One binding visible in lexical scope at a workflow node, with its inferred [`EffectType`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeBinding {
    pub name: String,
    pub origin: BindingOrigin,
    #[serde(rename = "type")]
    pub value_type: EffectType,
}

/// Summary of a file-local `(defn- ...)` helper visible in the workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelperSummary {
    pub name: String,
    pub arity: usize,
}

/// Complete typed lexical scope at a workflow node (`node_id`), for autocomplete and agent repair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeInfo {
    /// Whether the requested `node_id` was located in `wf`.
    pub found: bool,
    /// Whether the node is inside a `loop` (so `recur` is valid).
    pub in_loop: bool,
    /// Whether the node is in a pure-only position (effect calls are forbidden).
    pub must_be_pure: bool,
    /// Lexical bindings in scope, sorted by name, with inferred schemas.
    pub bindings: Vec<ScopeBinding>,
    /// Workflow `:variables` keys and their schemas (when declared in `def config`).
    pub variables: BTreeMap<String, EffectType>,
    /// File-local `(defn- ...)` helpers visible here.
    pub helpers: Vec<HelperSummary>,
}

/// Query the typed lexical scope at `at` (a node id from [`NodeIdMap`], such as a step id,
/// `if-1`, or a `let` binding id). When `at` is `None` or not found, returns the top-level
/// `run` parameter scope (`found: false` when `at` was `Some` and not located).
pub fn scope_at(wf: &LispWorkflow, at: Option<&str>, options: &ValidationOptions<'_>) -> ScopeInfo {
    let target = at.and_then(|node_id| {
        let ids = NodeIdMap::build(wf);
        ids.expr_node_ids
            .iter()
            .chain(&ids.let_binding_ids)
            .find(|(_, id)| id.as_str() == node_id)
            .map(|(node, _)| *node)
    });

    let mut checker = TypeChecker {
        wf,
        effects: options.effects,
        options,
        diagnostics: Vec::new(),
        emit: false,
        helper_depth: 0,
        recur_stack: Vec::new(),
        probe: target.map(|t| TypeProbe {
            target: t,
            found: None,
        }),
        in_loop: false,
        must_be_pure: false,
    };

    let base_env = build_run_env(wf, &mut checker);
    let (found, env, in_loop, must_be_pure) = if target.is_some() {
        checker.infer(&wf.body, &base_env);
        match checker.probe.take().and_then(|p| p.found) {
            Some(snap) => (true, snap.env, snap.in_loop, snap.must_be_pure),
            None => (false, base_env, false, false),
        }
    } else {
        (at.is_none(), base_env, false, false)
    };

    let mut bindings: Vec<ScopeBinding> = env
        .vars
        .iter()
        .filter(|(name, _)| !name.starts_with("__futures_"))
        .map(|(name, ty)| ScopeBinding {
            name: name.clone(),
            origin: env
                .origins
                .get(name)
                .copied()
                .unwrap_or(BindingOrigin::LetBinding),
            value_type: ty.to_effect_type(),
        })
        .collect();
    bindings.sort_by(|a, b| a.name.cmp(&b.name));

    let variables = wf
        .variables
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                StaticType::from_data_type(v.var_type).to_effect_type(),
            )
        })
        .collect();

    let helpers = wf
        .helpers
        .iter()
        .map(|h| HelperSummary {
            name: h.name.node.clone(),
            arity: h.params.len(),
        })
        .collect();

    ScopeInfo {
        found,
        in_loop,
        must_be_pure,
        bindings,
        variables,
        helpers,
    }
}

struct ScopeSnapshot {
    env: TypeEnv,
    in_loop: bool,
    must_be_pure: bool,
}

struct TypeProbe {
    target: NodeId,
    found: Option<ScopeSnapshot>,
}

#[derive(Debug, Clone, Default)]
struct TypeEnv {
    vars: HashMap<String, StaticType>,
    origins: HashMap<String, BindingOrigin>,
    facts: Vec<FieldFact>,
}

impl TypeEnv {
    fn get(&self, name: &str) -> StaticType {
        self.vars.get(name).cloned().unwrap_or(StaticType::Any)
    }

    fn insert_with_origin(
        &mut self,
        name: impl Into<String>,
        ty: StaticType,
        origin: BindingOrigin,
    ) {
        let name = name.into();
        // Shadowing invalidates prior facts about the old binding of this name.
        self.facts.retain(|f| f.target_var != name);
        self.origins.insert(name.clone(), origin);
        self.vars.insert(name, ty);
    }

    fn narrow_var(&mut self, name: &str, ty: StaticType) {
        self.vars.insert(name.to_string(), ty);
    }

    fn add_fact(&mut self, fact: FieldFact) {
        // If `target_var` is a known Object with `:required-when` fields, narrow matching fields.
        if let Some(StaticType::Object {
            fields: Some(fields),
            ..
        }) = self.vars.get_mut(&fact.target_var)
        {
            // Narrow the tested field itself on positive equality.
            if fact.equals
                && let Some(entry) = fields.get_mut(&fact.field)
            {
                entry.ty = StaticType::from_json_value(&fact.value);
            }
            // Activate `:required-when` on sibling fields whose condition matches `fact`.
            for entry in fields.values_mut() {
                if let Some(cond) = &entry.required_when
                    && condition_satisfied_by(cond, &fact)
                {
                    entry.ty = entry.ty.clone().strip_nullable();
                }
            }
        }
        self.facts.push(fact);
    }

    fn field_type(&self, target_var: &str, field: &str) -> Option<StaticType> {
        let StaticType::Object {
            fields: Some(fields),
            ..
        } = self.vars.get(target_var)?
        else {
            return None;
        };
        fields.get(field).map(|entry| entry.ty.clone())
    }

    fn narrow_field_non_null(&mut self, target_var: &str, field: &str) {
        if let Some(StaticType::Object {
            fields: Some(fields),
            ..
        }) = self.vars.get_mut(target_var)
            && let Some(entry) = fields.get_mut(field)
        {
            entry.ty = entry.ty.clone().strip_nullable();
        }
    }
}

fn condition_satisfied_by(cond: &Value, fact: &FieldFact) -> bool {
    let Some(cond_field) = cond.get("field").and_then(Value::as_str) else {
        return false;
    };
    if cond_field != fact.field {
        return false;
    }
    if let Some(eq) = cond.get("equals") {
        return fact.equals && fact.value == *eq;
    }
    if let Some(neq) = cond.get("notEquals") {
        return (!fact.equals && fact.value == *neq) || (fact.equals && fact.value != *neq);
    }
    false
}

/// Run cross-step flow-sensitive type and schema checking over `wf`, returning any
/// diagnostics (`E025`–`E034`, `W083`).
pub(crate) fn check_workflow_types(
    wf: &LispWorkflow,
    options: &ValidationOptions<'_>,
) -> Vec<Diagnostic> {
    let mut checker = TypeChecker {
        wf,
        effects: options.effects,
        options,
        diagnostics: Vec::new(),
        emit: true,
        helper_depth: 0,
        recur_stack: Vec::new(),
        probe: None,
        in_loop: false,
        must_be_pure: false,
    };

    let env = build_run_env(wf, &mut checker);
    let body_ty = checker.infer(&wf.body, &env);

    // Check workflow `:outputs` schema against inferred return type / tail map literals.
    if !wf.outputs.is_empty() {
        checker.check_workflow_outputs(&wf.body, &body_ty, &env);
    }

    checker.diagnostics
}

fn build_run_env(wf: &LispWorkflow, checker: &mut TypeChecker<'_>) -> TypeEnv {
    let mut env = TypeEnv::default();
    let inputs_obj = build_inputs_type(wf);

    if let Some(ctx_param) = &wf.run_params.ctx {
        let vars_obj = build_variables_type(wf);
        match ctx_param {
            CtxParam::Ident(name) => {
                let mut fields = BTreeMap::new();
                fields.insert(
                    "variables".to_string(),
                    ObjectField {
                        ty: vars_obj,
                        required_when: None,
                    },
                );
                fields.insert(
                    "run".to_string(),
                    ObjectField {
                        ty: StaticType::open_object(),
                        required_when: None,
                    },
                );
                env.insert_with_origin(
                    name.clone(),
                    StaticType::Object {
                        fields: Some(fields),
                        is_workflow_inputs: false,
                    },
                    BindingOrigin::CtxParam,
                );
            }
            CtxParam::Destructured(keys) => {
                for k in keys {
                    if k == "variables" {
                        env.insert_with_origin(
                            k.clone(),
                            vars_obj.clone(),
                            BindingOrigin::CtxParam,
                        );
                    } else {
                        env.insert_with_origin(
                            k.clone(),
                            StaticType::open_object(),
                            BindingOrigin::CtxParam,
                        );
                    }
                }
            }
        }
    }

    match &wf.run_params.data {
        DataParam::Wildcard => {}
        DataParam::Ident(name) => {
            env.insert_with_origin(name.clone(), inputs_obj, BindingOrigin::DataParam);
        }
        DataParam::Destructured {
            keys,
            defaults,
            as_name,
        } => {
            if let Some(a) = as_name {
                env.insert_with_origin(a.clone(), inputs_obj.clone(), BindingOrigin::DataParam);
            }
            for k in keys {
                let default_ty = defaults.get(k).map(|d| checker.infer(d, &env));
                if checker.emit && !wf.inputs.is_empty() && !wf.inputs.contains_key(k) {
                    let suggestions = suggest(k, wf.inputs.keys().map(String::as_str));
                    let mut diag = Diagnostic::error(
                        "E029",
                        format!("The workflow input `{k}` is not declared in `:inputs`"),
                        wf.run_params.span,
                    )
                    .with_param("field", k.as_str())
                    .with_param("path", k.as_str());
                    if let Some(hint) = format_did_you_mean(&suggestions) {
                        diag = diag
                            .with_hint(hint)
                            .with_param("didYouMean", suggestions)
                            .with_fix(FixKind::RenameReference);
                    }
                    checker.diagnostics.push(diag);
                }
                let field_ty = wf
                    .inputs
                    .get(k)
                    .map(|f| {
                        let ty = StaticType::from_schema_field(f, true);
                        if let Some(def_ty) = default_ty {
                            if ty.is_nullable()
                                && !def_ty.is_nullable()
                                && def_ty != StaticType::Null
                            {
                                StaticType::join(ty.strip_nullable(), def_ty)
                            } else {
                                StaticType::join(ty, def_ty)
                            }
                        } else {
                            ty
                        }
                    })
                    .unwrap_or(StaticType::Any);
                env.insert_with_origin(k.clone(), field_ty, BindingOrigin::DataParam);
            }
        }
    }
    env
}

fn build_inputs_type(wf: &LispWorkflow) -> StaticType {
    if wf.inputs.is_empty() {
        return StaticType::open_object();
    }
    let fields = wf
        .inputs
        .iter()
        .map(|(k, f)| {
            (
                k.clone(),
                ObjectField {
                    ty: StaticType::from_schema_field(f, true),
                    required_when: f
                        .required_when
                        .as_ref()
                        .and_then(SchemaCondition::to_field_condition),
                },
            )
        })
        .collect();
    StaticType::Object {
        fields: Some(fields),
        is_workflow_inputs: true,
    }
}

fn build_variables_type(wf: &LispWorkflow) -> StaticType {
    if wf.variables.is_empty() {
        return StaticType::open_object();
    }
    let fields = wf
        .variables
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                ObjectField {
                    ty: StaticType::from_data_type(v.var_type),
                    required_when: None,
                },
            )
        })
        .collect();
    // Variables may also include runtime variables, so keep lookup open for E031 (L043 already
    // reports undeclared variables in `validate.rs`).
    StaticType::Object {
        fields: Some(fields),
        is_workflow_inputs: false,
    }
}

struct TypeChecker<'a> {
    wf: &'a LispWorkflow,
    effects: Option<&'a EffectDeclarations>,
    options: &'a ValidationOptions<'a>,
    diagnostics: Vec<Diagnostic>,
    emit: bool,
    helper_depth: usize,
    /// Per-enclosing-`loop` accumulated `recur` argument types during fixpoint inference.
    recur_stack: Vec<Vec<Option<StaticType>>>,
    /// Optional target node probe for [`scope_at`].
    probe: Option<TypeProbe>,
    in_loop: bool,
    must_be_pure: bool,
}

impl<'a> TypeChecker<'a> {
    fn maybe_record_probe(&mut self, node: NodeId, env: &TypeEnv) {
        if let Some(probe) = &mut self.probe
            && probe.found.is_none()
            && probe.target == node
        {
            probe.found = Some(ScopeSnapshot {
                env: env.clone(),
                in_loop: self.in_loop,
                must_be_pure: self.must_be_pure,
            });
        }
    }

    fn infer(&mut self, expr: &Spanned<Expr>, env: &TypeEnv) -> StaticType {
        self.maybe_record_probe(expr.id, env);
        match &expr.node {
            Expr::Nil => StaticType::Null,
            Expr::Bool(_) => StaticType::Boolean,
            Expr::Int(_) | Expr::BigInt(_) => StaticType::Integer,
            Expr::Float(_) => StaticType::Number,
            Expr::Str(s) | Expr::Keyword(s) => StaticType::string_enum(vec![s.clone()]),
            Expr::Var(name) => env.get(name),
            Expr::Vector(items) => {
                let mut item_ty: Option<StaticType> = None;
                for item in items {
                    let t = self.infer(item, env);
                    item_ty = Some(match item_ty {
                        Some(prev) => StaticType::join(prev, t),
                        None => t,
                    });
                }
                StaticType::Array {
                    items: Box::new(item_ty.unwrap_or(StaticType::Any)),
                }
            }
            Expr::Set(items) => {
                for item in items {
                    self.infer(item, env);
                }
                StaticType::Set
            }
            Expr::Map(entries) => {
                let mut fields = BTreeMap::new();
                for (k, v) in entries {
                    let v_ty = self.infer(v, env);
                    fields.insert(
                        k.node.as_str().to_string(),
                        ObjectField {
                            ty: v_ty,
                            required_when: None,
                        },
                    );
                }
                StaticType::Object {
                    fields: Some(fields),
                    is_workflow_inputs: false,
                }
            }
            Expr::KeywordLookup {
                key,
                target,
                default,
            } => {
                let target_ty = self.infer(target, env);
                let default_ty = default.as_deref().map(|d| self.infer(d, env));
                // Skip unknown-field check on `variables` (L043 already handles undeclared variables
                // including runtime_variables).
                let is_variables_target = self.is_variables_expr(&target.node);
                let looked_up = self.lookup_field(
                    &target_ty,
                    key,
                    expr.span,
                    !is_variables_target,
                    default.is_some(),
                );
                if let Some(def_ty) = default_ty {
                    if looked_up.is_nullable()
                        && !def_ty.is_nullable()
                        && def_ty != StaticType::Null
                    {
                        StaticType::join(looked_up.strip_nullable(), def_ty)
                    } else if looked_up == StaticType::Null {
                        def_ty
                    } else {
                        StaticType::join(looked_up, def_ty)
                    }
                } else {
                    looked_up
                }
            }
            Expr::PureCall { op, args } => {
                let arg_tys: Vec<StaticType> = args.iter().map(|a| self.infer(a, env)).collect();
                if let Some(folded) = fold_constant(&expr.node) {
                    return StaticType::from_json_value(&folded);
                }
                self.infer_pure_op(*op, args, &arg_tys, expr.span)
            }
            Expr::HelperCall { name, args } => {
                let arg_tys: Vec<StaticType> = args.iter().map(|a| self.infer(a, env)).collect();
                self.infer_helper_call(name, &arg_tys)
            }
            Expr::Coll {
                op,
                params,
                body,
                collection,
                init,
            } => {
                let coll_ty = self.infer(collection, env);
                let init_ty = init.as_deref().map(|i| self.infer(i, env));
                let elem_ty = match &coll_ty {
                    StaticType::Array { items } => items.as_ref().clone(),
                    StaticType::Nullable(inner) => match inner.as_ref() {
                        StaticType::Array { items } => items.as_ref().clone(),
                        _ => StaticType::Any,
                    },
                    _ => StaticType::Any,
                };
                let mut body_env = env.clone();
                match op {
                    CollOp::Reduce { .. } => {
                        if let Some(acc_pat) = params.first() {
                            self.bind_pattern(
                                acc_pat,
                                init_ty.clone().unwrap_or(StaticType::Any),
                                &mut body_env,
                            );
                        }
                        if let Some(item_pat) = params.get(1) {
                            self.bind_pattern(item_pat, elem_ty, &mut body_env);
                        }
                    }
                    CollOp::MapIndexed { .. } => {
                        if let Some(idx_pat) = params.first() {
                            self.bind_pattern(idx_pat, StaticType::Integer, &mut body_env);
                        }
                        if let Some(item_pat) = params.get(1) {
                            self.bind_pattern(item_pat, elem_ty, &mut body_env);
                        }
                    }
                    _ => {
                        if let Some(item_pat) = params.first() {
                            self.bind_pattern(item_pat, elem_ty.clone(), &mut body_env);
                        }
                    }
                }
                let body_ty = self.infer(body, &body_env);
                match op {
                    CollOp::Mapv { .. } | CollOp::MapIndexed { .. } => StaticType::Array {
                        items: Box::new(body_ty),
                    },
                    CollOp::Mapcat => match body_ty {
                        StaticType::Array { items } => StaticType::Array { items },
                        _ => StaticType::Array {
                            items: Box::new(StaticType::Any),
                        },
                    },
                    CollOp::Filter | CollOp::SortBy => StaticType::Array {
                        items: Box::new(match coll_ty {
                            StaticType::Array { items } => *items,
                            _ => StaticType::Any,
                        }),
                    },
                    CollOp::GroupBy => StaticType::open_object(),
                    CollOp::Some => StaticType::nullable(body_ty),
                    CollOp::Every => StaticType::Boolean,
                    CollOp::Reduce { .. } => {
                        if let Some(init_t) = init_ty {
                            StaticType::join(init_t, body_ty)
                        } else {
                            body_ty
                        }
                    }
                }
            }
            Expr::Let { bindings, body } => {
                let mut child_env = env.clone();
                for b in bindings {
                    let val_ty = self.infer(&b.value, &child_env);
                    let origin = if b.value.node.is_effectful() {
                        BindingOrigin::StepOutput
                    } else {
                        BindingOrigin::LetBinding
                    };
                    self.bind_pattern_with_origin(&b.pattern, val_ty, origin, &mut child_env);
                }
                self.infer(body, &child_env)
            }
            Expr::Do(exprs) => {
                let mut last = StaticType::Null;
                for e in exprs {
                    last = self.infer(e, env);
                }
                last
            }
            Expr::Parallel { branches } => {
                let mut fields = BTreeMap::new();
                for b in branches {
                    if let Some(t) = &b.timeout_ms {
                        self.infer(t, env);
                    }
                    let b_ty = self.infer(&b.value, env);
                    fields.insert(
                        b.name.node.clone(),
                        ObjectField {
                            ty: b_ty,
                            required_when: None,
                        },
                    );
                }
                StaticType::Object {
                    fields: Some(fields),
                    is_workflow_inputs: false,
                }
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.infer(cond, env);
                if self.emit
                    && let Some((always, reason)) = self.eval_static_cond(cond, env)
                {
                    if !always {
                        self.emit_dead_branch(then_branch.span, "then", reason);
                    } else if let Some(el) = else_branch {
                        self.emit_dead_branch(el.span, "else", reason);
                    }
                }
                let (then_env, else_env) = narrow_from_cond(&cond.node, env);
                let t = self.infer(then_branch, &then_env);
                let e = else_branch
                    .as_deref()
                    .map(|el| self.infer(el, &else_env))
                    .unwrap_or(StaticType::Null);
                StaticType::join(t, e)
            }
            Expr::IfNot {
                cond,
                then_branch,
                else_branch,
            } => {
                self.infer(cond, env);
                if self.emit
                    && let Some((always, reason)) = self.eval_static_cond(cond, env)
                {
                    if always {
                        self.emit_dead_branch(then_branch.span, "then", reason);
                    } else if let Some(el) = else_branch {
                        self.emit_dead_branch(el.span, "else", reason);
                    }
                }
                let (else_env, then_env) = narrow_from_cond(&cond.node, env);
                let t = self.infer(then_branch, &then_env);
                let e = else_branch
                    .as_deref()
                    .map(|el| self.infer(el, &else_env))
                    .unwrap_or(StaticType::Null);
                StaticType::join(t, e)
            }
            Expr::When { cond, body } => {
                self.infer(cond, env);
                if self.emit
                    && let Some((false, reason)) = self.eval_static_cond(cond, env)
                {
                    self.emit_dead_branch(body.span, "then", reason);
                }
                let (then_env, _) = narrow_from_cond(&cond.node, env);
                let t = self.infer(body, &then_env);
                StaticType::nullable(t)
            }
            Expr::WhenNot { cond, body } => {
                self.infer(cond, env);
                if self.emit
                    && let Some((true, reason)) = self.eval_static_cond(cond, env)
                {
                    self.emit_dead_branch(body.span, "then", reason);
                }
                let (_, then_env) = narrow_from_cond(&cond.node, env);
                let t = self.infer(body, &then_env);
                StaticType::nullable(t)
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                let val_ty = self.infer(&binding.value, env);
                let mut then_env = env.clone();
                self.bind_pattern(&binding.pattern, val_ty.strip_nullable(), &mut then_env);
                let t = self.infer(then_branch, &then_env);
                let e = else_branch
                    .as_deref()
                    .map(|el| self.infer(el, env))
                    .unwrap_or(StaticType::Null);
                StaticType::join(t, e)
            }
            Expr::WhenLet { binding, body } => {
                let val_ty = self.infer(&binding.value, env);
                let mut body_env = env.clone();
                self.bind_pattern(&binding.pattern, val_ty.strip_nullable(), &mut body_env);
                let t = self.infer(body, &body_env);
                StaticType::nullable(t)
            }
            Expr::And(items) => {
                let mut cur_env = env.clone();
                let mut last = StaticType::Boolean;
                for item in items {
                    last = self.infer(item, &cur_env);
                    let (next_env, _) = narrow_from_cond(&item.node, &cur_env);
                    cur_env = next_env;
                }
                if items.len() > 1 {
                    StaticType::join(StaticType::Boolean, last)
                } else {
                    last
                }
            }
            Expr::Or(items) => {
                let mut cur_env = env.clone();
                let mut result: Option<StaticType> = None;
                let mut all_nullable = true;
                for (i, item) in items.iter().enumerate() {
                    let t = self.infer(item, &cur_env);
                    let is_last = i + 1 == items.len();
                    let non_null_part = t.clone().strip_nullable();
                    if !t.is_nullable() && t != StaticType::Null && t != StaticType::Boolean {
                        all_nullable = false;
                    }
                    result = Some(match result {
                        Some(prev) => StaticType::join(prev, non_null_part),
                        None => non_null_part,
                    });
                    if !is_last {
                        let (_, next_env) = narrow_from_cond(&item.node, &cur_env);
                        cur_env = next_env;
                    }
                }
                let ty = result.unwrap_or(StaticType::Null);
                if all_nullable && items.iter().all(|it| matches!(it.node, Expr::Nil)) {
                    StaticType::Null
                } else {
                    ty
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                let scrut_ty = self.infer(scrutinee, env);
                self.check_case_enum(scrutinee, &scrut_ty, arms, else_branch.is_some());
                let mut joined: Option<StaticType> = None;
                for (lit, arm) in arms {
                    let mut arm_env = env.clone();
                    if let Expr::KeywordLookup {
                        key,
                        target,
                        default: None,
                    } = &scrutinee.node
                        && let Expr::Var(var) = &target.node
                    {
                        arm_env.add_fact(FieldFact {
                            target_var: var.clone(),
                            field: key.clone(),
                            equals: true,
                            value: lit.node.to_json(),
                        });
                    }
                    let arm_ty = self.infer(arm, &arm_env);
                    joined = Some(match joined {
                        Some(prev) => StaticType::join(prev, arm_ty),
                        None => arm_ty,
                    });
                }
                if let Some(el) = else_branch {
                    let el_ty = self.infer(el, env);
                    joined = Some(match joined {
                        Some(prev) => StaticType::join(prev, el_ty),
                        None => el_ty,
                    });
                }
                joined.unwrap_or(StaticType::Any)
            }
            Expr::Cond { arms, else_branch } => {
                let mut cur_env = env.clone();
                let mut joined: Option<StaticType> = None;
                let mut prior_always_true: Option<&'static str> = None;
                for (test, arm) in arms {
                    self.infer(test, &cur_env);
                    if self.emit {
                        if let Some(reason) = prior_always_true {
                            self.emit_dead_branch(arm.span, "arm", reason);
                        } else if let Some((always, reason)) = self.eval_static_cond(test, &cur_env)
                        {
                            if !always {
                                self.emit_dead_branch(arm.span, "arm", reason);
                            } else {
                                prior_always_true = Some(reason);
                            }
                        }
                    }
                    let (then_env, next_env) = narrow_from_cond(&test.node, &cur_env);
                    let arm_ty = self.infer(arm, &then_env);
                    joined = Some(match joined {
                        Some(prev) => StaticType::join(prev, arm_ty),
                        None => arm_ty,
                    });
                    cur_env = next_env;
                }
                if let Some(el) = else_branch {
                    if self.emit
                        && let Some(reason) = prior_always_true
                    {
                        self.emit_dead_branch(el.span, "else", reason);
                    }
                    let el_ty = self.infer(el, &cur_env);
                    joined = Some(match joined {
                        Some(prev) => StaticType::join(prev, el_ty),
                        None => el_ty,
                    });
                } else if let Some(prev) = joined {
                    joined = Some(StaticType::nullable(prev));
                }
                joined.unwrap_or(StaticType::Null)
            }
            Expr::Try {
                body,
                error_pattern,
                catch_arms,
                else_branch,
            } => {
                let body_ty = self.infer(body, env);
                let mut catch_env = env.clone();
                self.bind_pattern_with_origin(
                    error_pattern,
                    StaticType::open_object(),
                    BindingOrigin::HandlerError,
                    &mut catch_env,
                );
                let mut joined = body_ty;
                for (cond, handler) in catch_arms {
                    self.infer(cond, &catch_env);
                    let (arm_env, _) = narrow_from_cond(&cond.node, &catch_env);
                    let h_ty = self.infer(handler, &arm_env);
                    joined = StaticType::join(joined, h_ty);
                }
                if let Some(el) = else_branch {
                    let el_ty = self.infer(el, &catch_env);
                    joined = StaticType::join(joined, el_ty);
                }
                joined
            }
            Expr::Call(call) => self.check_and_infer_call(call, expr.span, env),
            Expr::Fn { params, body } => {
                let mut inner = env.clone();
                for p in params {
                    self.bind_pattern_with_origin(
                        p,
                        StaticType::Any,
                        BindingOrigin::FnParam,
                        &mut inner,
                    );
                }
                let prev_pure = self.must_be_pure;
                self.must_be_pure = true;
                self.infer(body, &inner);
                self.must_be_pure = prev_pure;
                StaticType::Any
            }
            Expr::Split(s) => {
                let coll_ty = self.infer(&s.collection, env);
                if let Some(t) = &s.timeout_ms {
                    self.infer(t, env);
                }
                let elem_ty = match &coll_ty {
                    StaticType::Array { items } => items.as_ref().clone(),
                    StaticType::Nullable(inner) => match inner.as_ref() {
                        StaticType::Array { items } => items.as_ref().clone(),
                        _ => StaticType::Any,
                    },
                    _ => StaticType::Any,
                };
                let mut body_env = env.clone();
                if let Some(idx) = &s.index_pattern {
                    self.bind_pattern_with_origin(
                        idx,
                        StaticType::Integer,
                        BindingOrigin::SplitIndex,
                        &mut body_env,
                    );
                }
                self.bind_pattern_with_origin(
                    &s.item_pattern,
                    elem_ty,
                    BindingOrigin::SplitItem,
                    &mut body_env,
                );
                let body_ty = self.infer(&s.body, &body_env);
                StaticType::Array {
                    items: Box::new(body_ty),
                }
            }
            Expr::Loop(l) => {
                // 1. Infer initial binding expressions once (with current `emit` so initial
                //    expressions are type-checked).
                let mut init_env = env.clone();
                let mut init_tys = Vec::with_capacity(l.bindings.len());
                for b in &l.bindings {
                    let init_ty = self.infer(&b.value, &init_env);
                    self.bind_pattern_with_origin(
                        &b.pattern,
                        init_ty.clone(),
                        BindingOrigin::LoopBinding,
                        &mut init_env,
                    );
                    init_tys.push(init_ty);
                }
                if let Some(t) = &l.timeout_ms {
                    self.infer(t, env);
                }

                // 2. Two-pass fixpoint over `recur` argument types (quietly) so loops that
                //    preserve object shapes retain exact field schemas, while loops whose
                //    bindings evolve (e.g. adding fields or starting from `nil`) converge cleanly.
                let prev_emit = self.emit;
                let prev_probe = self.probe.take();
                self.emit = false;
                let mut binding_tys: Vec<StaticType> = init_tys
                    .iter()
                    .cloned()
                    .map(widen_literal_for_loop)
                    .collect();
                let mut converged = false;
                for _ in 0..2 {
                    let mut dry_env = env.clone();
                    for (b, ty) in l.bindings.iter().zip(&binding_tys) {
                        self.bind_pattern_with_origin(
                            &b.pattern,
                            ty.clone(),
                            BindingOrigin::LoopBinding,
                            &mut dry_env,
                        );
                    }
                    self.recur_stack.push(vec![None; l.bindings.len()]);
                    self.infer(&l.body, &dry_env);
                    let recur_tys = self.recur_stack.pop().unwrap_or_default();
                    let mut next_tys = Vec::with_capacity(binding_tys.len());
                    for (prev, rec) in binding_tys.iter().zip(recur_tys) {
                        let joined = match rec {
                            Some(r) => widen_literal_for_loop(StaticType::join(prev.clone(), r)),
                            None => prev.clone(),
                        };
                        next_tys.push(joined);
                    }
                    if next_tys == binding_tys {
                        converged = true;
                        break;
                    }
                    binding_tys = next_tys;
                }
                if !converged {
                    // Fall back to conservative widening for bindings that kept growing across
                    // iterations so inference always terminates cleanly.
                    binding_tys = binding_tys.into_iter().map(widen_for_loop).collect();
                }
                self.emit = prev_emit;
                self.probe = prev_probe;

                // 3. Emit diagnostics and compute the loop's return type under converged bindings.
                let mut loop_env = env.clone();
                for (b, ty) in l.bindings.iter().zip(&binding_tys) {
                    self.bind_pattern_with_origin(
                        &b.pattern,
                        ty.clone(),
                        BindingOrigin::LoopBinding,
                        &mut loop_env,
                    );
                }
                let prev_in_loop = self.in_loop;
                self.in_loop = true;
                self.recur_stack.push(vec![None; l.bindings.len()]);
                let body_ty = self.infer(&l.body, &loop_env);
                self.recur_stack.pop();
                self.in_loop = prev_in_loop;
                body_ty
            }
            Expr::Recur(args) => {
                let arg_tys: Vec<StaticType> = args.iter().map(|a| self.infer(a, env)).collect();
                if let Some(frame) = self.recur_stack.last_mut() {
                    for (slot, ty) in frame.iter_mut().zip(arg_tys) {
                        *slot = Some(match slot.take() {
                            Some(prev) => StaticType::join(prev, ty),
                            None => ty,
                        });
                    }
                }
                StaticType::Any
            }
        }
    }

    fn is_variables_expr(&self, expr: &Expr) -> bool {
        match (&self.wf.run_params.ctx, expr) {
            (Some(CtxParam::Destructured(keys)), Expr::Var(name)) => {
                name == "variables" && keys.iter().any(|k| k == "variables")
            }
            (
                Some(CtxParam::Ident(ctx)),
                Expr::KeywordLookup {
                    key,
                    target,
                    default: None,
                },
            ) => key == "variables" && matches!(&target.node, Expr::Var(v) if v == ctx),
            _ => false,
        }
    }

    fn bind_pattern(&mut self, pattern: &LetPattern, val_ty: StaticType, env: &mut TypeEnv) {
        self.bind_pattern_with_origin(pattern, val_ty, BindingOrigin::LetBinding, env);
    }

    fn bind_pattern_with_origin(
        &mut self,
        pattern: &LetPattern,
        val_ty: StaticType,
        origin: BindingOrigin,
        env: &mut TypeEnv,
    ) {
        match pattern {
            LetPattern::Wildcard(_) => {}
            LetPattern::Ident(s) => {
                if s.node != "_" {
                    env.insert_with_origin(s.node.clone(), val_ty, origin);
                }
            }
            LetPattern::Keys {
                keys,
                defaults,
                as_name,
                ..
            } => {
                if let Some(a) = as_name
                    && a.node != "_"
                {
                    env.insert_with_origin(a.node.clone(), val_ty.clone(), origin);
                }
                for k in keys {
                    let def_ty = defaults.get(&k.node).map(|d| self.infer(d, env));
                    let field_ty =
                        self.lookup_field(&val_ty, &k.node, k.span, true, def_ty.is_some());
                    let final_ty = if let Some(def_ty) = def_ty {
                        if field_ty.is_nullable()
                            && !def_ty.is_nullable()
                            && def_ty != StaticType::Null
                        {
                            StaticType::join(field_ty.strip_nullable(), def_ty)
                        } else if field_ty == StaticType::Null {
                            def_ty
                        } else {
                            StaticType::join(field_ty, def_ty)
                        }
                    } else {
                        field_ty
                    };
                    if k.node != "_" {
                        env.insert_with_origin(k.node.clone(), final_ty, origin);
                    }
                }
            }
            LetPattern::Vector {
                items,
                rest,
                as_name,
                ..
            } => {
                if let Some(a) = as_name
                    && a.node != "_"
                {
                    env.insert_with_origin(a.node.clone(), val_ty.clone(), origin);
                }
                let elem_ty = match &val_ty {
                    StaticType::Array { items } => items.as_ref().clone(),
                    StaticType::Nullable(inner) => match inner.as_ref() {
                        StaticType::Array { items } => StaticType::nullable(items.as_ref().clone()),
                        _ => StaticType::Any,
                    },
                    _ => StaticType::Any,
                };
                for item in items {
                    self.bind_pattern_with_origin(item, elem_ty.clone(), origin, env);
                }
                if let Some(r) = rest {
                    self.bind_pattern_with_origin(
                        r,
                        StaticType::Array {
                            items: Box::new(elem_ty),
                        },
                        origin,
                        env,
                    );
                }
            }
        }
    }

    fn lookup_field(
        &mut self,
        target_ty: &StaticType,
        key: &str,
        span: Span,
        check_unknown: bool,
        has_default: bool,
    ) -> StaticType {
        let (was_nullable, base) = match target_ty {
            StaticType::Nullable(inner) => (true, inner.as_ref()),
            other => (false, other),
        };
        match base {
            StaticType::Any => StaticType::Any,
            StaticType::Object {
                fields: None,
                is_workflow_inputs: _,
            } => StaticType::Any,
            StaticType::Object {
                fields: Some(fields),
                is_workflow_inputs,
            } => {
                if let Some(entry) = fields.get(key) {
                    if was_nullable {
                        StaticType::nullable(entry.ty.clone())
                    } else {
                        entry.ty.clone()
                    }
                } else {
                    if self.emit && check_unknown {
                        let suggestions = suggest(key, fields.keys().map(String::as_str));
                        if *is_workflow_inputs {
                            let mut diag = Diagnostic::error(
                                "E029",
                                format!("The workflow input `{key}` is not declared in `:inputs`"),
                                span,
                            )
                            .with_param("field", key)
                            .with_param("path", key);
                            if let Some(hint) = format_did_you_mean(&suggestions) {
                                diag = diag
                                    .with_hint(hint)
                                    .with_param("didYouMean", suggestions)
                                    .with_fix(FixKind::RenameReference);
                            }
                            self.diagnostics.push(diag);
                        } else {
                            let mut diag = Diagnostic::error(
                                "E031",
                                format!("Field `:{key}` does not exist on this object"),
                                span,
                            )
                            .with_param("field", key)
                            .with_param("targetType", "object");
                            if let Some(hint) = format_did_you_mean(&suggestions) {
                                diag = diag
                                    .with_hint(hint)
                                    .with_param("didYouMean", suggestions)
                                    .with_fix(FixKind::RenameReference);
                            }
                            self.diagnostics.push(diag);
                        }
                    }
                    StaticType::Null
                }
            }
            other => {
                // Keyword lookup on Null or a primitive/collection always returns nil (or default).
                if self.emit && check_unknown && !has_default {
                    let kind = other.display_name();
                    let msg = if matches!(other, StaticType::Null) {
                        format!("Reading `:{key}` on a `null` value always evaluates to `nil`")
                    } else {
                        format!("Reading `:{key}` on a `{kind}` value always evaluates to `nil`")
                    };
                    self.diagnostics.push(
                        Diagnostic::error("E031", msg, span)
                            .with_param("field", key)
                            .with_param("targetType", kind),
                    );
                }
                StaticType::Null
            }
        }
    }

    fn infer_pure_op(
        &mut self,
        op: PureOp,
        args: &[Spanned<Expr>],
        arg_tys: &[StaticType],
        span: Span,
    ) -> StaticType {
        if self.emit {
            self.check_pure_op_args(op, args, arg_tys, span);
        }
        match op {
            PureOp::Str
            | PureOp::StrTrim
            | PureOp::StrLowerCase
            | PureOp::StrUpperCase
            | PureOp::StrJoin
            | PureOp::StrReplace
            | PureOp::Subs
            | PureOp::Name
            | PureOp::KeywordFn
            | PureOp::PrStr
            | PureOp::TimeFormat
            | PureOp::TimeFormatIso => StaticType::string(),

            PureOp::Count
            | PureOp::Inc
            | PureOp::Dec
            | PureOp::Quot
            | PureOp::Mod
            | PureOp::Rem
            | PureOp::ParseLong
            | PureOp::IntCast
            | PureOp::TimeParse
            | PureOp::TimeBetween
            | PureOp::TimeField
            | PureOp::TimePlus
            | PureOp::TimeRound
            | PureOp::Compare => StaticType::Integer,

            PureOp::MathRound => {
                if args.len() == 2 {
                    StaticType::Number
                } else {
                    StaticType::Integer
                }
            }

            PureOp::ParseDouble
            | PureOp::DoubleCast
            | PureOp::MathFloor
            | PureOp::MathCeil
            | PureOp::MathPow
            | PureOp::MathSqrt => StaticType::Number,

            PureOp::Add | PureOp::Sub | PureOp::Mul | PureOp::Abs | PureOp::Min | PureOp::Max => {
                if !arg_tys.is_empty() && arg_tys.iter().all(|t| *t == StaticType::Integer) {
                    StaticType::Integer
                } else if arg_tys.iter().any(|t| matches!(t, StaticType::Number)) {
                    StaticType::Number
                } else {
                    StaticType::Any
                }
            }
            PureOp::Div => StaticType::Number,

            PureOp::Not
            | PureOp::Eq
            | PureOp::Ne
            | PureOp::Lt
            | PureOp::Lte
            | PureOp::Gt
            | PureOp::Gte
            | PureOp::NumEq
            | PureOp::StartsWith
            | PureOp::EndsWith
            | PureOp::Includes
            | PureOp::StrBlank
            | PureOp::Contains
            | PureOp::Empty
            | PureOp::Some
            | PureOp::NilPred
            | PureOp::Boolean
            | PureOp::ParseBoolean
            | PureOp::StringPred
            | PureOp::NumberPred
            | PureOp::BooleanPred
            | PureOp::MapPred
            | PureOp::VectorPred
            | PureOp::SetPred
            | PureOp::CollPred
            | PureOp::IntegerPred
            | PureOp::IntPred
            | PureOp::DoublePred
            | PureOp::ZeroPred
            | PureOp::PosPred
            | PureOp::NegPred
            | PureOp::EvenPred
            | PureOp::OddPred => StaticType::Boolean,

            PureOp::StrSplit | PureOp::StrChars => StaticType::Array {
                items: Box::new(StaticType::string()),
            },
            PureOp::Keys => StaticType::Array {
                items: Box::new(StaticType::string()),
            },
            PureOp::Range => StaticType::Array {
                items: Box::new(StaticType::Integer),
            },
            PureOp::Vals | PureOp::VecFn | PureOp::Flatten => StaticType::Array {
                items: Box::new(StaticType::Any),
            },
            PureOp::Rest | PureOp::Take | PureOp::Drop | PureOp::Distinct | PureOp::Reverse => {
                match arg_tys.last() {
                    Some(StaticType::Array { items }) => StaticType::Array {
                        items: items.clone(),
                    },
                    _ => StaticType::Array {
                        items: Box::new(StaticType::Any),
                    },
                }
            }
            PureOp::Concat => {
                let mut joined: Option<StaticType> = None;
                for t in arg_tys {
                    if let StaticType::Array { items } = t {
                        joined = Some(match joined {
                            Some(p) => StaticType::join(p, items.as_ref().clone()),
                            None => items.as_ref().clone(),
                        });
                    } else {
                        joined = Some(StaticType::Any);
                    }
                }
                StaticType::Array {
                    items: Box::new(joined.unwrap_or(StaticType::Any)),
                }
            }
            PureOp::Conj => match arg_tys.first() {
                Some(StaticType::Array { items }) => {
                    let mut elem = items.as_ref().clone();
                    for t in arg_tys.iter().skip(1) {
                        elem = StaticType::join(elem, t.clone());
                    }
                    StaticType::Array {
                        items: Box::new(elem),
                    }
                }
                Some(StaticType::Set) => StaticType::Set,
                _ => StaticType::Any,
            },
            PureOp::First | PureOp::Second | PureOp::Last => match arg_tys.first() {
                Some(StaticType::Array { items }) => StaticType::nullable(items.as_ref().clone()),
                _ => StaticType::Any,
            },
            PureOp::Nth => match arg_tys.first() {
                Some(StaticType::Array { items }) => {
                    if let Some(def) = arg_tys.get(2) {
                        StaticType::join(items.as_ref().clone(), def.clone())
                    } else {
                        items.as_ref().clone()
                    }
                }
                _ => StaticType::Any,
            },
            PureOp::Get => {
                if let (Some(target_ty), Some(key_expr)) = (arg_tys.first(), args.get(1))
                    && let Some(key) = literal_key_name(&key_expr.node)
                {
                    let has_default = args.len() >= 3;
                    let is_vars = args
                        .first()
                        .is_some_and(|a| self.is_variables_expr(&a.node));
                    let looked = self.lookup_field(target_ty, key, span, !is_vars, has_default);
                    if let Some(def_ty) = arg_tys.get(2) {
                        return if looked.is_nullable()
                            && !def_ty.is_nullable()
                            && *def_ty != StaticType::Null
                        {
                            StaticType::join(looked.strip_nullable(), def_ty.clone())
                        } else if looked == StaticType::Null {
                            def_ty.clone()
                        } else {
                            StaticType::join(looked, def_ty.clone())
                        };
                    }
                    return looked;
                }
                StaticType::Any
            }
            PureOp::GetIn => {
                if let (Some(mut cur), Some(path_expr)) = (arg_tys.first().cloned(), args.get(1))
                    && let Expr::Vector(path_items) = &path_expr.node
                {
                    let has_default = args.len() >= 3;
                    let mut all_keys = true;
                    for p in path_items {
                        if let Some(key) = literal_key_name(&p.node) {
                            cur = self.lookup_field(&cur, key, p.span, true, has_default);
                        } else {
                            all_keys = false;
                            break;
                        }
                    }
                    if all_keys {
                        if let Some(def_ty) = arg_tys.get(2) {
                            return StaticType::join(cur.strip_nullable(), def_ty.clone());
                        }
                        return cur;
                    }
                }
                StaticType::Any
            }
            PureOp::Assoc => {
                if let Some(StaticType::Object {
                    fields: Some(existing),
                    ..
                }) = arg_tys.first()
                {
                    let mut fields = existing.clone();
                    let mut all_static_keys = true;
                    let pairs = args
                        .iter()
                        .skip(1)
                        .zip(arg_tys.iter().skip(1))
                        .collect::<Vec<_>>();
                    for chunk in pairs.chunks(2) {
                        if let [(k_expr, _), (_, v_ty)] = chunk {
                            if let Some(k) = literal_key_name(&k_expr.node) {
                                fields.insert(
                                    k.to_string(),
                                    ObjectField {
                                        ty: (*v_ty).clone(),
                                        required_when: None,
                                    },
                                );
                            } else {
                                all_static_keys = false;
                                break;
                            }
                        }
                    }
                    if all_static_keys {
                        return StaticType::Object {
                            fields: Some(fields),
                            is_workflow_inputs: false,
                        };
                    }
                    return StaticType::open_object();
                }
                match arg_tys.first() {
                    Some(StaticType::Array { items }) => {
                        let mut elem = items.as_ref().clone();
                        for v_ty in arg_tys.iter().skip(2).step_by(2) {
                            elem = StaticType::join(elem, v_ty.clone());
                        }
                        StaticType::Array {
                            items: Box::new(elem),
                        }
                    }
                    Some(StaticType::Object { .. } | StaticType::Null) => StaticType::open_object(),
                    _ => StaticType::Any,
                }
            }
            PureOp::AssocIn => StaticType::open_object(),
            PureOp::Dissoc => {
                if let Some(StaticType::Object {
                    fields: Some(existing),
                    ..
                }) = arg_tys.first()
                {
                    let mut fields = existing.clone();
                    let mut all_static = true;
                    for k_expr in args.iter().skip(1) {
                        if let Some(k) = literal_key_name(&k_expr.node) {
                            fields.remove(k);
                        } else {
                            all_static = false;
                            break;
                        }
                    }
                    if all_static {
                        return StaticType::Object {
                            fields: Some(fields),
                            is_workflow_inputs: false,
                        };
                    }
                }
                StaticType::open_object()
            }
            PureOp::Merge => {
                let mut merged: Option<BTreeMap<String, ObjectField>> = Some(BTreeMap::new());
                for t in arg_tys {
                    match t {
                        StaticType::Null => {}
                        StaticType::Object {
                            fields: Some(fs), ..
                        } => {
                            if let Some(acc) = &mut merged {
                                for (k, v) in fs {
                                    acc.insert(k.clone(), v.clone());
                                }
                            }
                        }
                        _ => {
                            merged = None;
                        }
                    }
                }
                StaticType::Object {
                    fields: merged,
                    is_workflow_inputs: false,
                }
            }
            PureOp::SelectKeys => {
                if let (
                    Some(StaticType::Object {
                        fields: Some(existing),
                        ..
                    }),
                    Some(keys_expr),
                ) = (arg_tys.first(), args.get(1))
                    && let Expr::Vector(key_items) = &keys_expr.node
                {
                    let mut selected = BTreeMap::new();
                    let mut all_static = true;
                    for k_expr in key_items {
                        if let Some(k) = literal_key_name(&k_expr.node) {
                            if let Some(entry) = existing.get(k) {
                                selected.insert(k.to_string(), entry.clone());
                            }
                        } else {
                            all_static = false;
                            break;
                        }
                    }
                    if all_static {
                        return StaticType::Object {
                            fields: Some(selected),
                            is_workflow_inputs: false,
                        };
                    }
                }
                StaticType::open_object()
            }
            PureOp::SetFn => StaticType::Set,
            PureOp::Deref => arg_tys.first().cloned().unwrap_or(StaticType::Any),
            PureOp::RaiseUnread => StaticType::Null,
            PureOp::Fail | PureOp::NoMatchingClause => StaticType::Any,
        }
    }

    fn infer_helper_call(&mut self, name: &str, arg_tys: &[StaticType]) -> StaticType {
        if self.helper_depth >= MAX_HELPER_DEPTH {
            return StaticType::Any;
        }
        let Some(helper) = self.wf.helpers.iter().find(|h| h.name.node == name) else {
            return StaticType::Any;
        };
        let mut h_env = TypeEnv::default();
        let prev_emit = self.emit;
        self.emit = false;
        self.helper_depth += 1;
        for (idx, param) in helper.params.iter().enumerate() {
            let ty = arg_tys.get(idx).cloned().unwrap_or(StaticType::Any);
            self.bind_pattern(param, ty, &mut h_env);
        }
        let ret = self.infer(&helper.body, &h_env);
        self.helper_depth -= 1;
        self.emit = prev_emit;
        ret
    }

    fn check_and_infer_call(
        &mut self,
        call: &EffectCallExpr,
        _span: Span,
        env: &TypeEnv,
    ) -> StaticType {
        // Infer arguments and options first so nested expressions get checked too.
        let arg_tys: Vec<StaticType> = call.args.iter().map(|a| self.infer(a, env)).collect();
        for (_, value) in &call.options {
            self.infer(value, env);
        }

        let consumed_options: &[&str] = match self.options.forms.and_then(|f| f(call)) {
            Some(FormKind::Replaces) => return StaticType::Any,
            Some(FormKind::Wraps { consumed_options }) => consumed_options,
            None => &[],
        };

        let Some(effects) = self.effects else {
            return StaticType::Any;
        };
        let Some(effect) = effects.get(&call.namespace, &call.member) else {
            return StaticType::Any;
        };

        let effect_name = format!("{}/{}", call.namespace, call.member);
        if self.emit {
            self.check_call_inputs(call, effect, &effect_name, consumed_options, &arg_tys, env);
        }

        StaticType::from_effect_type(&effect.signature.output)
    }

    fn check_call_inputs(
        &mut self,
        call: &EffectCallExpr,
        effect: &runtara_lisp::effect::EffectDeclaration,
        effect_name: &str,
        consumed_options: &[&str],
        arg_tys: &[StaticType],
        env: &TypeEnv,
    ) {
        if effect.positional.is_empty() {
            let Some(arg0) = call.args.first() else {
                return;
            };
            let Expr::Map(entries) = &arg0.node else {
                return;
            };
            let has_declared_inputs = !effect.signature.inputs.is_empty();
            let input_names: Vec<&str> = effect
                .signature
                .inputs
                .iter()
                .map(|i| i.name.as_str())
                .collect();

            for (key_spanned, val_spanned) in entries {
                let key = key_spanned.node.as_str();
                // 1. Misplaced step metadata option inside input map (`E027`).
                if let Some(canonical_opt) =
                    misplaced_metadata_option(key, consumed_options, has_declared_inputs, effect)
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E027",
                            format!(
                                "`:{key}` is inside the input map of `{}/{}`, not in step metadata `^{{...}}`",
                                call.invoke_alias, call.member
                            ),
                            key_spanned.span,
                        )
                        .with_hint(format!(
                            "move it before the call: `^{{:{canonical_opt} ...}} ({}/{} {{...}})`",
                            call.invoke_alias, call.member
                        ))
                        .with_param("effect", effect_name)
                        .with_param("option", key)
                        .with_fix(FixKind::MoveToMetadata),
                    );
                    continue;
                }

                // 2. Unknown input key (`E026`).
                let Some(declared_input) = effect.signature.input(key) else {
                    if has_declared_inputs {
                        let suggestions = suggest(key, input_names.iter().copied());
                        let mut diag = Diagnostic::error(
                            "E026",
                            format!(
                                "`{}/{}` has no declared input named `{key}`",
                                call.invoke_alias, call.member
                            ),
                            key_spanned.span,
                        )
                        .with_param("effect", effect_name)
                        .with_param("input", key);
                        if let Some(hint) = format_did_you_mean(&suggestions) {
                            diag = diag
                                .with_hint(hint)
                                .with_param("didYouMean", suggestions)
                                .with_fix(FixKind::RenameReference);
                        }
                        self.diagnostics.push(diag);
                    }
                    continue;
                };

                // 3. Value checks: static nil (`E025`), type/enum/nested schema mismatch (`E028`/`E026`), nullable (`E032`).
                let prev_emit = self.emit;
                self.emit = false;
                let val_ty = self.infer(val_spanned, env);
                self.emit = prev_emit;
                self.check_input_value(
                    call,
                    effect_name,
                    declared_input,
                    val_spanned,
                    &val_ty,
                    env,
                );
            }
        } else {
            // Positional inputs.
            for ((name, arg_expr), arg_ty) in
                effect.positional.iter().zip(&call.args).zip(arg_tys.iter())
            {
                if let Some(declared_input) = effect.signature.input(name) {
                    self.check_input_value(
                        call,
                        effect_name,
                        declared_input,
                        arg_expr,
                        arg_ty,
                        env,
                    );
                }
            }
        }
    }

    fn check_input_value(
        &mut self,
        call: &EffectCallExpr,
        effect_name: &str,
        declared: &EffectInput,
        val_expr: &Spanned<Expr>,
        val_ty: &StaticType,
        env: &TypeEnv,
    ) {
        // Static `nil` for required input -> `E025`.
        let is_static_nil = matches!(val_expr.node, Expr::Nil)
            || fold_constant(&val_expr.node) == Some(Value::Null)
            || *val_ty == StaticType::Null;
        if declared.required && is_static_nil {
            self.diagnostics.push(
                Diagnostic::error(
                    "E025",
                    format!(
                        "`{}/{}` requires `{}` to be non-nil, and is given `nil`",
                        call.invoke_alias, call.member, declared.name
                    ),
                    val_expr.span,
                )
                .with_param("effect", effect_name)
                .with_param("input", declared.name.as_str()),
            );
            return;
        }

        // Potentially-nil (`Nullable`) value passed unguarded to required input -> `E032`.
        if declared.required && val_ty.is_nullable() {
            let binding_name = expr_binding_hint(&val_expr.node);
            let mut diag = Diagnostic::error(
                "E032",
                format!(
                    "`{}/{}` requires `{}` to be non-nil, but this value may be `nil`",
                    call.invoke_alias, call.member, declared.name
                ),
                val_expr.span,
            )
            .with_hint(
                "guard with `(when-let ...)` / `(if (some? ...) ...)` or provide a fallback with `(or ... default)`",
            )
            .with_param("effect", effect_name)
            .with_param("input", declared.name.as_str());
            if let Some(b) = binding_name {
                diag = diag.with_param("binding", b);
            }
            self.diagnostics.push(diag);
        }

        // Skip type checks when value is explicitly `nil` for an optional input.
        if !declared.required && is_static_nil {
            return;
        }

        // Enum value check (from `declared.enum_values` or `declared.schema.enum_values`).
        let allowed_enum = declared.enum_values.as_deref().or_else(|| {
            declared
                .schema
                .as_ref()
                .and_then(|s| s.enum_values.as_deref())
        });
        if let Some(allowed) = allowed_enum
            && let Some(lit) = literal_string_or_keyword(&val_expr.node)
            && !allowed.iter().any(|a| a == lit)
        {
            let suggestions = suggest(lit, allowed.iter().map(String::as_str));
            let expected = format!("one of {}", allowed.join(", "));
            let mut diag = Diagnostic::error(
                "E028",
                format!(
                    "Input `{}` of `{}/{}` expects {expected}, and is given `\"{lit}\"`",
                    declared.name, call.invoke_alias, call.member
                ),
                val_expr.span,
            )
            .with_param("effect", effect_name)
            .with_param("input", declared.name.as_str())
            .with_param("expected", expected)
            .with_param("found", lit);
            if let Some(hint) = format_did_you_mean(&suggestions) {
                diag = diag
                    .with_hint(hint)
                    .with_param("didYouMean", suggestions)
                    .with_fix(FixKind::RenameReference);
            }
            self.diagnostics.push(diag);
            return;
        }

        // Schema or DataType compatibility check (`E028`, plus recursive nested object/array
        // schema checks).
        if let Some(schema) = &declared.schema {
            self.check_value_against_schema(
                call,
                effect_name,
                &declared.name,
                schema,
                val_expr,
                val_ty,
                env,
                0,
            );
        } else if let Some(expected_dt) = declared.data_type
            && !val_ty.compatible_with_data_type(expected_dt)
        {
            let expected = expected_dt.as_str();
            let found = val_ty.display_name();
            self.diagnostics.push(
                Diagnostic::error(
                    "E028",
                    format!(
                        "Input `{}` of `{}/{}` expects `{expected}`, and is given `{found}`",
                        declared.name, call.invoke_alias, call.member
                    ),
                    val_expr.span,
                )
                .with_param("effect", effect_name)
                .with_param("input", declared.name.as_str())
                .with_param("expected", expected)
                .with_param("found", found),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_value_against_schema(
        &mut self,
        call: &EffectCallExpr,
        effect_name: &str,
        input_path: &str,
        schema: &EffectType,
        val_expr: &Spanned<Expr>,
        val_ty: &StaticType,
        env: &TypeEnv,
        depth: usize,
    ) {
        if depth > 8 {
            return;
        }
        if *val_ty == StaticType::Null {
            if !schema.nullable
                && schema.kind != EffectTypeKind::Null
                && schema.kind != EffectTypeKind::Any
            {
                let expected = schema.kind.as_str();
                self.diagnostics.push(
                    Diagnostic::error(
                        "E028",
                        format!(
                            "Input `{input_path}` of `{}/{}` expects `{expected}`, and is given `null`",
                            call.invoke_alias, call.member
                        ),
                        val_expr.span,
                    )
                    .with_param("effect", effect_name)
                    .with_param("input", input_path)
                    .with_param("expected", expected)
                    .with_param("found", "null"),
                );
            }
            return;
        }
        if let Some(allowed) = &schema.enum_values
            && let Some(lit) = literal_string_or_keyword(&val_expr.node)
            && !allowed.iter().any(|a| a == lit)
        {
            let suggestions = suggest(lit, allowed.iter().map(String::as_str));
            let expected = format!("one of {}", allowed.join(", "));
            let mut diag = Diagnostic::error(
                "E028",
                format!(
                    "Input `{input_path}` of `{}/{}` expects {expected}, and is given `\"{lit}\"`",
                    call.invoke_alias, call.member
                ),
                val_expr.span,
            )
            .with_param("effect", effect_name)
            .with_param("input", input_path)
            .with_param("expected", expected)
            .with_param("found", lit);
            if let Some(hint) = format_did_you_mean(&suggestions) {
                diag = diag
                    .with_hint(hint)
                    .with_param("didYouMean", suggestions)
                    .with_fix(FixKind::RenameReference);
            }
            self.diagnostics.push(diag);
            return;
        }
        if !val_ty.compatible_with_effect_type(schema) {
            let expected = schema.kind.as_str();
            let found = val_ty.display_name();
            self.diagnostics.push(
                Diagnostic::error(
                    "E028",
                    format!(
                        "Input `{input_path}` of `{}/{}` expects `{expected}`, and is given `{found}`",
                        call.invoke_alias, call.member
                    ),
                    val_expr.span,
                )
                .with_param("effect", effect_name)
                .with_param("input", input_path)
                .with_param("expected", expected)
                .with_param("found", found),
            );
            return;
        }

        // Recursive nested object schema validation.
        if schema.kind == EffectTypeKind::Object
            && let Some(expected_fields) = &schema.fields
            && !expected_fields.is_empty()
        {
            let allowed_keys: Vec<&str> = expected_fields.keys().map(String::as_str).collect();
            if let Expr::Map(entries) = &val_expr.node {
                for (k_spanned, v_spanned) in entries {
                    let k = k_spanned.node.as_str();
                    let child_path = format!("{input_path}.{k}");
                    if let Some(field_schema) = expected_fields.get(k) {
                        let prev_emit = self.emit;
                        self.emit = false;
                        let v_ty = self.infer(v_spanned, env);
                        self.emit = prev_emit;
                        self.check_value_against_schema(
                            call,
                            effect_name,
                            &child_path,
                            field_schema,
                            v_spanned,
                            &v_ty,
                            env,
                            depth + 1,
                        );
                    } else {
                        let suggestions = suggest(k, allowed_keys.iter().copied());
                        let mut diag = Diagnostic::error(
                            "E026",
                            format!(
                                "`{}/{}` input `{input_path}` has no declared field named `{k}`",
                                call.invoke_alias, call.member
                            ),
                            k_spanned.span,
                        )
                        .with_param("effect", effect_name)
                        .with_param("input", child_path);
                        if let Some(hint) = format_did_you_mean(&suggestions) {
                            diag = diag
                                .with_hint(hint)
                                .with_param("didYouMean", suggestions)
                                .with_fix(FixKind::RenameReference);
                        }
                        self.diagnostics.push(diag);
                    }
                }
            } else {
                let base = match val_ty {
                    StaticType::Nullable(inner) => inner.as_ref(),
                    other => other,
                };
                if let StaticType::Object {
                    fields: Some(actual_fields),
                    ..
                } = base
                {
                    for (k, actual_field) in actual_fields {
                        let child_path = format!("{input_path}.{k}");
                        if let Some(field_schema) = expected_fields.get(k) {
                            if !actual_field.ty.compatible_with_effect_type(field_schema) {
                                let expected = field_schema.kind.as_str();
                                let found = actual_field.ty.display_name();
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        "E028",
                                        format!(
                                            "Input `{child_path}` of `{}/{}` expects `{expected}`, and is given `{found}`",
                                            call.invoke_alias, call.member
                                        ),
                                        val_expr.span,
                                    )
                                    .with_param("effect", effect_name)
                                    .with_param("input", child_path)
                                    .with_param("expected", expected)
                                    .with_param("found", found),
                                );
                            }
                        } else {
                            let suggestions = suggest(k, allowed_keys.iter().copied());
                            let mut diag = Diagnostic::error(
                                "E026",
                                format!(
                                    "`{}/{}` input `{input_path}` has no declared field named `{k}`",
                                    call.invoke_alias, call.member
                                ),
                                val_expr.span,
                            )
                            .with_param("effect", effect_name)
                            .with_param("input", child_path);
                            if let Some(hint) = format_did_you_mean(&suggestions) {
                                diag = diag
                                    .with_hint(hint)
                                    .with_param("didYouMean", suggestions)
                                    .with_fix(FixKind::RenameReference);
                            }
                            self.diagnostics.push(diag);
                        }
                    }
                }
            }
        }

        // Recursive array item schema validation.
        if schema.kind == EffectTypeKind::Array
            && let Some(item_schema) = &schema.items
        {
            if let Expr::Vector(items) = &val_expr.node {
                for (i, item_expr) in items.iter().enumerate() {
                    let prev_emit = self.emit;
                    self.emit = false;
                    let item_ty = self.infer(item_expr, env);
                    self.emit = prev_emit;
                    let child_path = format!("{input_path}[{i}]");
                    self.check_value_against_schema(
                        call,
                        effect_name,
                        &child_path,
                        item_schema,
                        item_expr,
                        &item_ty,
                        env,
                        depth + 1,
                    );
                }
            } else {
                let base = match val_ty {
                    StaticType::Nullable(inner) => inner.as_ref(),
                    other => other,
                };
                if let StaticType::Array {
                    items: actual_item_ty,
                } = base
                    && !actual_item_ty.compatible_with_effect_type(item_schema)
                {
                    let expected = item_schema.kind.as_str();
                    let found = actual_item_ty.display_name();
                    let child_path = format!("{input_path}[]");
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E028",
                            format!(
                                "Input `{child_path}` of `{}/{}` expects `{expected}`, and is given `{found}`",
                                call.invoke_alias, call.member
                            ),
                            val_expr.span,
                        )
                        .with_param("effect", effect_name)
                        .with_param("input", child_path)
                        .with_param("expected", expected)
                        .with_param("found", found),
                    );
                }
            }
        }
    }

    fn check_pure_op_args(
        &mut self,
        op: PureOp,
        args: &[Spanned<Expr>],
        arg_tys: &[StaticType],
        span: Span,
    ) {
        let op_name = pure_op_display_name(op);
        let mut check_arg = |idx: usize,
                             expected: &'static str,
                             allows_nil: bool,
                             pred: fn(&StaticType) -> bool| {
            let (Some(arg_expr), Some(ty)) = (args.get(idx), arg_tys.get(idx)) else {
                return;
            };
            match ty {
                StaticType::Any => {}
                StaticType::Null => {
                    if !allows_nil {
                        self.diagnostics.push(
                            Diagnostic::error(
                                "E034",
                                format!("`{op_name}` expects {expected}, and is given `null`"),
                                arg_expr.span,
                            )
                            .with_param("op", op_name)
                            .with_param("expected", expected)
                            .with_param("found", "null"),
                        );
                    }
                }
                other => {
                    let base = match other {
                        StaticType::Nullable(inner) => inner.as_ref(),
                        t => t,
                    };
                    if *base != StaticType::Any && !pred(base) {
                        let found = base.display_name();
                        self.diagnostics.push(
                            Diagnostic::error(
                                "E034",
                                format!("`{op_name}` expects {expected}, and is given `{found}`"),
                                arg_expr.span,
                            )
                            .with_param("op", op_name)
                            .with_param("expected", expected)
                            .with_param("found", found),
                        );
                    }
                }
            }
        };

        let is_number: fn(&StaticType) -> bool =
            |t| matches!(t, StaticType::Integer | StaticType::Number);
        let is_integer: fn(&StaticType) -> bool = |t| matches!(t, StaticType::Integer);
        let is_string: fn(&StaticType) -> bool = |t| matches!(t, StaticType::String { .. });
        let is_object: fn(&StaticType) -> bool = |t| matches!(t, StaticType::Object { .. });
        let is_array: fn(&StaticType) -> bool = |t| matches!(t, StaticType::Array { .. });
        let is_seq: fn(&StaticType) -> bool = |t| {
            matches!(
                t,
                StaticType::Array { .. } | StaticType::Object { .. } | StaticType::Set
            )
        };
        let is_countable: fn(&StaticType) -> bool = |t| {
            matches!(
                t,
                StaticType::Array { .. }
                    | StaticType::Object { .. }
                    | StaticType::Set
                    | StaticType::String { .. }
            )
        };
        let is_assoc_target: fn(&StaticType) -> bool =
            |t| matches!(t, StaticType::Object { .. } | StaticType::Array { .. });

        match op {
            PureOp::Add
            | PureOp::Sub
            | PureOp::Mul
            | PureOp::Div
            | PureOp::Quot
            | PureOp::Mod
            | PureOp::Rem
            | PureOp::Inc
            | PureOp::Dec
            | PureOp::Min
            | PureOp::Max
            | PureOp::Abs
            | PureOp::Lt
            | PureOp::Lte
            | PureOp::Gt
            | PureOp::Gte
            | PureOp::NumEq
            | PureOp::ZeroPred
            | PureOp::PosPred
            | PureOp::NegPred
            | PureOp::IntCast
            | PureOp::DoubleCast
            | PureOp::MathFloor
            | PureOp::MathCeil
            | PureOp::MathPow
            | PureOp::MathSqrt => {
                for i in 0..args.len() {
                    check_arg(i, "a number", false, is_number);
                }
            }
            PureOp::MathRound => {
                check_arg(0, "a number", false, is_number);
                if args.len() >= 2 {
                    check_arg(1, "an integer", false, is_integer);
                }
            }
            PureOp::EvenPred | PureOp::OddPred | PureOp::Range => {
                for i in 0..args.len() {
                    check_arg(i, "an integer", false, is_integer);
                }
            }
            PureOp::StartsWith
            | PureOp::EndsWith
            | PureOp::Includes
            | PureOp::StrSplit
            | PureOp::StrReplace => {
                check_arg(0, "a string", false, is_string);
                check_arg(1, "a string", false, is_string);
            }
            PureOp::StrTrim
            | PureOp::StrLowerCase
            | PureOp::StrUpperCase
            | PureOp::ParseLong
            | PureOp::ParseDouble
            | PureOp::ParseBoolean
            | PureOp::Name => {
                check_arg(0, "a string", false, is_string);
            }
            PureOp::Subs => {
                check_arg(0, "a string", false, is_string);
                check_arg(1, "an integer", false, is_integer);
                if args.len() >= 3 {
                    check_arg(2, "an integer", false, is_integer);
                }
            }
            PureOp::StrBlank | PureOp::StrChars | PureOp::KeywordFn => {
                check_arg(0, "a string or nil", true, is_string);
            }
            PureOp::Count | PureOp::Empty => {
                check_arg(0, "a collection, string, or nil", true, is_countable);
            }
            PureOp::Contains
            | PureOp::First
            | PureOp::Second
            | PureOp::Last
            | PureOp::Rest
            | PureOp::Reverse
            | PureOp::SetFn
            | PureOp::VecFn => {
                check_arg(0, "a collection or nil", true, is_seq);
            }
            PureOp::Distinct => {
                check_arg(0, "a vector or nil", true, is_array);
            }
            PureOp::Concat => {
                for i in 0..args.len() {
                    check_arg(i, "a collection or nil", true, is_seq);
                }
            }
            PureOp::Take | PureOp::Drop => {
                check_arg(0, "an integer", false, is_integer);
                check_arg(1, "a collection or nil", true, is_seq);
            }
            PureOp::Nth => {
                check_arg(0, "a vector or nil", true, is_array);
                check_arg(1, "an integer", false, is_integer);
            }
            PureOp::Keys | PureOp::Vals | PureOp::Dissoc | PureOp::SelectKeys => {
                check_arg(0, "a map or nil", true, is_object);
            }
            PureOp::Merge => {
                for i in 0..args.len() {
                    check_arg(i, "a map or nil", true, is_object);
                }
            }
            PureOp::Assoc => {
                check_arg(0, "a map, vector, or nil", true, is_assoc_target);
            }
            PureOp::StrJoin => {
                let coll_idx = if args.len() == 1 { 0 } else { 1 };
                check_arg(coll_idx, "a collection or nil", true, is_seq);
            }
            PureOp::Get => {
                if let (Some(t0), Some(t1), Some(e1)) =
                    (arg_tys.first(), arg_tys.get(1), args.get(1))
                {
                    let base0 = match t0 {
                        StaticType::Nullable(inner) => inner.as_ref(),
                        t => t,
                    };
                    let base1 = match t1 {
                        StaticType::Nullable(inner) => inner.as_ref(),
                        t => t,
                    };
                    if matches!(base0, StaticType::String { .. })
                        && matches!(base1, StaticType::Integer | StaticType::Number)
                    {
                        self.diagnostics.push(
                            Diagnostic::error(
                                "E034",
                                "`get` cannot index a string by a number; use `subs` or `str/chars`",
                                e1.span,
                            )
                            .with_param("op", "get")
                            .with_param("expected", "a non-string collection or non-numeric key")
                            .with_param("found", base1.display_name()),
                        );
                    }
                }
            }
            PureOp::Eq | PureOp::Ne => {
                self.check_equality_comparison(op, args, arg_tys, span);
            }
            _ => {}
        }
    }

    fn emit_dead_branch(&mut self, span: Span, branch: &'static str, reason: &'static str) {
        self.diagnostics.push(
            Diagnostic::warning(
                "W088",
                format!("This `{branch}` branch is unreachable ({reason})"),
                span,
            )
            .with_param("branch", branch)
            .with_param("reason", reason),
        );
    }

    /// Check `=` / `not=` for provably impossible comparisons:
    /// 1. Disjoint non-null runtime equivalence classes (e.g. `integer` vs `string`).
    /// 2. Comparing a known multi-value string enum against an impossible literal.
    fn check_equality_comparison(
        &mut self,
        op: PureOp,
        args: &[Spanned<Expr>],
        arg_tys: &[StaticType],
        span: Span,
    ) {
        let op_name = if op == PureOp::Eq { "=" } else { "not=" };
        let always_result = if op == PureOp::Eq { "false" } else { "true" };
        for pair in args.windows(2).zip(arg_tys.windows(2)) {
            let ([a_expr, b_expr], [a_ty, b_ty]) = pair else {
                continue;
            };
            if let Some((left_name, right_name)) = disjoint_eq_types(a_ty, b_ty) {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E035",
                        format!(
                            "`{op_name}` compares `{left_name}` with `{right_name}`, which is always `{always_result}`"
                        ),
                        span,
                    )
                    .with_param("op", op_name)
                    .with_param("left", left_name)
                    .with_param("right", right_name)
                    .with_param("reason", "disjoint-types"),
                );
                continue;
            }
            if let Some((lit, lit_span, allowed)) = impossible_enum_eq(a_expr, a_ty, b_expr, b_ty) {
                let suggestions = suggest(lit, allowed.iter().map(String::as_str));
                let mut diag = Diagnostic::error(
                    "E035",
                    format!(
                        "`{op_name}` compares against `\"{lit}\"`, which is not one of the enum values ({})",
                        allowed.join(", ")
                    ),
                    lit_span,
                )
                .with_param("op", op_name)
                .with_param("left", "enum")
                .with_param("right", lit)
                .with_param("reason", "impossible-enum")
                .with_param("allowed", allowed);
                if let Some(hint) = format_did_you_mean(&suggestions) {
                    diag = diag
                        .with_hint(hint)
                        .with_param("didYouMean", suggestions)
                        .with_fix(FixKind::RenameReference);
                }
                self.diagnostics.push(diag);
            }
        }
    }

    /// Statically evaluate a condition expression when its boolean outcome is provable from
    /// inferred types or active [`FieldFact`]s in `env`.
    fn eval_static_cond(
        &mut self,
        cond: &Spanned<Expr>,
        env: &TypeEnv,
    ) -> Option<(bool, &'static str)> {
        let prev_emit = self.emit;
        let prev_probe = self.probe.take();
        self.emit = false;
        let res = self.eval_static_cond_inner(cond, env);
        self.emit = prev_emit;
        self.probe = prev_probe;
        res
    }

    fn eval_static_cond_inner(
        &mut self,
        cond: &Spanned<Expr>,
        env: &TypeEnv,
    ) -> Option<(bool, &'static str)> {
        let Expr::PureCall { op, args } = &cond.node else {
            return None;
        };
        match op {
            PureOp::Not if args.len() == 1 => self
                .eval_static_cond_inner(&args[0], env)
                .map(|(v, reason)| (!v, reason)),
            PureOp::Eq | PureOp::Ne if args.len() == 2 => {
                let a_ty = self.infer(&args[0], env);
                let b_ty = self.infer(&args[1], env);
                if disjoint_eq_types(&a_ty, &b_ty).is_some() {
                    return Some((*op == PureOp::Ne, "disjoint-types"));
                }
                if impossible_enum_eq(&args[0], &a_ty, &args[1], &b_ty).is_some() {
                    return Some((*op == PureOp::Ne, "impossible-enum"));
                }
                // Check against active `FieldFact`s from enclosing `if` / prior `cond` arms.
                let pair = match (&args[0].node, &args[1].node) {
                    (
                        Expr::KeywordLookup {
                            key,
                            target,
                            default: None,
                        },
                        other,
                    )
                    | (
                        other,
                        Expr::KeywordLookup {
                            key,
                            target,
                            default: None,
                        },
                    ) => {
                        if let Expr::Var(var) = &target.node
                            && let Some(lit) = expr_to_json_literal(other)
                        {
                            Some((var.as_str(), key.as_str(), lit))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some((var, key, lit)) = pair {
                    for fact in &env.facts {
                        if fact.target_var == var && fact.field == key {
                            if fact.equals {
                                if fact.value == lit {
                                    return Some((*op == PureOp::Eq, "implied-by-prior-branch"));
                                } else {
                                    return Some((*op == PureOp::Ne, "contradicts-prior-branch"));
                                }
                            } else if fact.value == lit {
                                return Some((*op == PureOp::Ne, "contradicts-prior-branch"));
                            }
                        }
                    }
                }
                None
            }
            PureOp::StringPred
            | PureOp::NumberPred
            | PureOp::IntegerPred
            | PureOp::IntPred
            | PureOp::DoublePred
            | PureOp::BooleanPred
            | PureOp::MapPred
            | PureOp::VectorPred
            | PureOp::SetPred
            | PureOp::CollPred
                if args.len() == 1 =>
            {
                let ty = self.infer(&args[0], env);
                if ty == StaticType::Any || ty == StaticType::Null || ty.is_nullable() {
                    return None;
                }
                let can_match = match op {
                    PureOp::StringPred => matches!(ty, StaticType::String { .. }),
                    PureOp::NumberPred | PureOp::DoublePred => {
                        matches!(ty, StaticType::Integer | StaticType::Number)
                    }
                    PureOp::IntegerPred | PureOp::IntPred => {
                        matches!(ty, StaticType::Integer | StaticType::Number)
                    }
                    PureOp::BooleanPred => matches!(ty, StaticType::Boolean),
                    PureOp::MapPred => matches!(ty, StaticType::Object { .. }),
                    PureOp::VectorPred => matches!(ty, StaticType::Array { .. }),
                    PureOp::SetPred => matches!(ty, StaticType::Set),
                    PureOp::CollPred => matches!(
                        ty,
                        StaticType::Array { .. } | StaticType::Object { .. } | StaticType::Set
                    ),
                    _ => true,
                };
                if !can_match {
                    Some((false, "disjoint-type-predicate"))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn check_case_enum(
        &mut self,
        scrutinee: &Spanned<Expr>,
        scrut_ty: &StaticType,
        arms: &[(Spanned<CaseLiteral>, Spanned<Expr>)],
        has_else: bool,
    ) {
        if !self.emit {
            return;
        }
        let allowed = match scrut_ty {
            StaticType::String {
                enum_values: Some(vals),
            } => vals,
            StaticType::Nullable(inner) => match inner.as_ref() {
                StaticType::String {
                    enum_values: Some(vals),
                } => vals,
                _ => return,
            },
            _ => return,
        };
        // Only check multi-value enums (avoid firing on singleton string literals).
        if allowed.len() < 2 {
            return;
        }
        let mut covered = BTreeSet::new();
        for (lit, _arm_expr) in arms {
            let lit_str = match &lit.node {
                CaseLiteral::Str(s) | CaseLiteral::Keyword(s) => s.as_str(),
                _ => continue,
            };
            if allowed.iter().any(|a| a == lit_str) {
                covered.insert(lit_str.to_string());
            } else {
                let suggestions = suggest(lit_str, allowed.iter().map(String::as_str));
                let mut diag = Diagnostic::error(
                    "E033",
                    format!(
                        "Case arm `{lit_str}` cannot match enum values ({})",
                        allowed.join(", ")
                    ),
                    lit.span,
                )
                .with_param("value", lit_str)
                .with_param("allowed", allowed.clone());
                if let Some(hint) = format_did_you_mean(&suggestions) {
                    diag = diag.with_hint(hint).with_param("didYouMean", suggestions);
                }
                self.diagnostics.push(diag);
            }
        }
        if !has_else {
            let missing: Vec<&str> = allowed
                .iter()
                .map(String::as_str)
                .filter(|v| !covered.contains(*v))
                .collect();
            if !missing.is_empty() {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E033",
                        format!(
                            "`case` does not handle enum value(s): {}",
                            missing.join(", ")
                        ),
                        scrutinee.span,
                    )
                    .with_hint("add arms for the remaining values or a default branch")
                    .with_param("allowed", allowed.clone()),
                );
            }
        }
    }

    fn check_workflow_outputs(
        &mut self,
        body: &Spanned<Expr>,
        inferred: &StaticType,
        _env: &TypeEnv,
    ) {
        let tail_span = tail_expr_span(body);
        let base = match inferred {
            StaticType::Nullable(inner) => inner.as_ref(),
            other => other,
        };
        match base {
            StaticType::Any => {}
            StaticType::Object { fields: None, .. } => {}
            StaticType::Object {
                fields: Some(actual),
                ..
            } => {
                // 1. Missing required output keys (`E030`).
                for (name, schema) in &self.wf.outputs {
                    if schema.required && !actual.contains_key(name) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                "E030",
                                format!(
                                    "Workflow output is missing declared required key `:{name}`"
                                ),
                                tail_span,
                            )
                            .with_param("field", name.as_str())
                            .with_param("reason", "missing-required"),
                        );
                    }
                }
                // 2. Type mismatches (`E030`) & extra undeclared keys (`W083` warning).
                let declared_keys: Vec<&str> = self.wf.outputs.keys().map(String::as_str).collect();
                for (key, actual_field) in actual {
                    let Some(schema) = self.wf.outputs.get(key) else {
                        let suggestions = suggest(key, declared_keys.iter().copied());
                        let mut diag = Diagnostic::warning(
                            "W083",
                            format!("Workflow output key `:{key}` is not declared in `:outputs`"),
                            tail_span,
                        )
                        .with_param("field", key.as_str())
                        .with_param("reason", "unknown-key");
                        if let Some(hint) = format_did_you_mean(&suggestions) {
                            diag = diag.with_hint(hint).with_param("didYouMean", suggestions);
                        }
                        self.diagnostics.push(diag);
                        continue;
                    };
                    if actual_field.ty == StaticType::Null
                        && (!schema.required || schema.nullable == Some(true))
                    {
                        continue;
                    }
                    if !actual_field.ty.compatible_with_data_type(schema.field_type) {
                        let expected = schema.field_type.as_str();
                        let found = actual_field.ty.display_name();
                        self.diagnostics.push(
                            Diagnostic::error(
                                "E030",
                                format!(
                                    "Workflow output `:{key}` expects `{expected}`, and returns `{found}`"
                                ),
                                tail_span,
                            )
                            .with_param("field", key.as_str())
                            .with_param("reason", "type-mismatch")
                            .with_param("expected", expected)
                            .with_param("found", found),
                        );
                    }
                }
            }
            other => {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E030",
                        format!(
                            "Workflow declares `:outputs` fields, but returns `{}` instead of a map",
                            other.display_name()
                        ),
                        tail_span,
                    )
                    .with_param("reason", "not-a-map")
                    .with_param("expected", "object")
                    .with_param("found", other.display_name()),
                );
            }
        }
    }
}

/// Narrow `env` into `(then_env, else_env)` based on a boolean condition expression.
fn narrow_from_cond(cond: &Expr, env: &TypeEnv) -> (TypeEnv, TypeEnv) {
    let mut then_env = env.clone();
    let mut else_env = env.clone();

    match cond {
        Expr::Var(name) => {
            let cur = env.get(name);
            then_env.narrow_var(name, cur.strip_nullable());
        }
        Expr::KeywordLookup {
            key,
            target,
            default: None,
        } => {
            if let Expr::Var(var) = &target.node {
                then_env.narrow_field_non_null(var, key);
                if matches!(
                    env.field_type(var, key).map(StaticType::strip_nullable),
                    Some(StaticType::Boolean)
                ) {
                    then_env.add_fact(FieldFact {
                        target_var: var.clone(),
                        field: key.clone(),
                        equals: true,
                        value: Value::Bool(true),
                    });
                }
            }
        }
        Expr::PureCall {
            op: PureOp::Not,
            args,
        } if args.len() == 1 => {
            let (inner_then, inner_else) = narrow_from_cond(&args[0].node, env);
            return (inner_else, inner_then);
        }
        Expr::PureCall { op, args } if args.len() == 1 => {
            if let Expr::Var(name) = &args[0].node {
                let cur = env.get(name);
                match op {
                    PureOp::NilPred => {
                        then_env.narrow_var(name, StaticType::Null);
                        else_env.narrow_var(name, cur.strip_nullable());
                    }
                    PureOp::Some => {
                        then_env.narrow_var(name, cur.strip_nullable());
                        else_env.narrow_var(name, StaticType::Null);
                    }
                    PureOp::StringPred => {
                        then_env.narrow_var(name, StaticType::string());
                    }
                    PureOp::IntegerPred | PureOp::IntPred => {
                        then_env.narrow_var(name, StaticType::Integer);
                    }
                    PureOp::NumberPred | PureOp::DoublePred => {
                        then_env.narrow_var(name, StaticType::Number);
                    }
                    PureOp::BooleanPred => {
                        then_env.narrow_var(name, StaticType::Boolean);
                    }
                    PureOp::MapPred => {
                        let narrowed = match cur.strip_nullable() {
                            obj @ StaticType::Object { .. } => obj,
                            _ => StaticType::open_object(),
                        };
                        then_env.narrow_var(name, narrowed);
                    }
                    PureOp::VectorPred => {
                        let narrowed = match cur.strip_nullable() {
                            arr @ StaticType::Array { .. } => arr,
                            _ => StaticType::Array {
                                items: Box::new(StaticType::Any),
                            },
                        };
                        then_env.narrow_var(name, narrowed);
                    }
                    PureOp::SetPred => {
                        then_env.narrow_var(name, StaticType::Set);
                    }
                    _ => {}
                }
            } else if let Expr::KeywordLookup {
                key,
                target,
                default: None,
            } = &args[0].node
                && let Expr::Var(var) = &target.node
            {
                match op {
                    PureOp::Some => then_env.narrow_field_non_null(var, key),
                    PureOp::NilPred => else_env.narrow_field_non_null(var, key),
                    _ => {}
                }
            }
        }
        Expr::PureCall {
            op: op @ (PureOp::Eq | PureOp::Ne),
            args,
        } if args.len() == 2 => {
            let eq = matches!(op, PureOp::Eq);
            // `(= x nil)` / `(not= x nil)`
            for (var_side, lit_side) in [
                (&args[0].node, &args[1].node),
                (&args[1].node, &args[0].node),
            ] {
                if matches!(lit_side, Expr::Nil) {
                    if let Expr::Var(name) = var_side {
                        let cur = env.get(name);
                        if eq {
                            then_env.narrow_var(name, StaticType::Null);
                            else_env.narrow_var(name, cur.strip_nullable());
                        } else {
                            then_env.narrow_var(name, cur.strip_nullable());
                            else_env.narrow_var(name, StaticType::Null);
                        }
                    } else if let Expr::KeywordLookup {
                        key,
                        target,
                        default: None,
                    } = var_side
                        && let Expr::Var(var) = &target.node
                    {
                        if eq {
                            else_env.narrow_field_non_null(var, key);
                        } else {
                            then_env.narrow_field_non_null(var, key);
                        }
                    }
                } else if let Expr::KeywordLookup {
                    key,
                    target,
                    default: None,
                } = var_side
                    && let Expr::Var(var) = &target.node
                    && let Some(val) = expr_to_json_literal(lit_side)
                {
                    then_env.add_fact(FieldFact {
                        target_var: var.clone(),
                        field: key.clone(),
                        equals: eq,
                        value: val.clone(),
                    });
                    else_env.add_fact(FieldFact {
                        target_var: var.clone(),
                        field: key.clone(),
                        equals: !eq,
                        value: val,
                    });
                }
            }
        }
        Expr::And(items) => {
            for item in items {
                let (next_then, _) = narrow_from_cond(&item.node, &then_env);
                then_env = next_then;
            }
        }
        _ => {}
    }

    (then_env, else_env)
}

fn misplaced_metadata_option<'a>(
    key: &'a str,
    consumed_options: &[&'a str],
    has_declared_inputs: bool,
    effect: &runtara_lisp::effect::EffectDeclaration,
) -> Option<&'a str> {
    if effect.signature.input(key).is_some() {
        return None;
    }
    if consumed_options.contains(&key) {
        return Some(key);
    }
    // Only flag step metadata keys (`:id`, `:name`, `:timeout-ms`, `:timeoutMs`) as misplaced
    // when the effect declares an explicit input schema without that key; untyped effects
    // (empty `signature.inputs`) may legitimately accept arbitrary keys in their input map.
    if has_declared_inputs {
        if matches!(key, "timeout-ms" | "timeoutMs") {
            return Some("timeout-ms");
        }
        if matches!(key, "id" | "name") {
            return Some(key);
        }
    }
    None
}

fn literal_key_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Keyword(s) | Expr::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

fn literal_string_or_keyword(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Str(s) | Expr::Keyword(s) => Some(s.as_str()),
        _ => None,
    }
}

fn expr_to_json_literal(expr: &Expr) -> Option<Value> {
    Some(match expr {
        Expr::Nil => Value::Null,
        Expr::Bool(b) => Value::Bool(*b),
        Expr::Int(i) => Value::from(*i),
        Expr::Float(f) => serde_json::Number::from_f64(*f).map(Value::Number)?,
        Expr::Str(s) | Expr::Keyword(s) => Value::String(s.clone()),
        _ => return None,
    })
}

/// Light widening for the initial pass of loop fixpoint inference: strip singleton string
/// enums while preserving object field shapes so loops that keep consistent map keys still get
/// field-level checking.
fn widen_literal_for_loop(ty: StaticType) -> StaticType {
    match ty {
        StaticType::String { .. } => StaticType::string(),
        StaticType::Nullable(inner) => StaticType::nullable(widen_literal_for_loop(*inner)),
        StaticType::Array { items } => StaticType::Array {
            items: Box::new(widen_literal_for_loop(*items)),
        },
        StaticType::Object {
            fields: Some(fs),
            is_workflow_inputs,
        } => StaticType::Object {
            fields: Some(
                fs.into_iter()
                    .map(|(k, f)| {
                        (
                            k,
                            ObjectField {
                                ty: widen_literal_for_loop(f.ty),
                                required_when: f.required_when,
                            },
                        )
                    })
                    .collect(),
            ),
            is_workflow_inputs,
        },
        other => other,
    }
}

fn widen_for_loop(ty: StaticType) -> StaticType {
    match ty {
        StaticType::Null => StaticType::Any,
        StaticType::String { .. } => StaticType::string(),
        StaticType::Nullable(inner) => StaticType::nullable(widen_for_loop(*inner)),
        StaticType::Array { items } => StaticType::Array {
            items: Box::new(widen_for_loop(*items)),
        },
        StaticType::Object { .. } => StaticType::open_object(),
        other => other,
    }
}

fn pure_op_display_name(op: PureOp) -> &'static str {
    match op {
        PureOp::Add => "+",
        PureOp::Sub => "-",
        PureOp::Mul => "*",
        PureOp::Div => "/",
        PureOp::Quot => "quot",
        PureOp::Mod => "mod",
        PureOp::Rem => "rem",
        PureOp::Inc => "inc",
        PureOp::Dec => "dec",
        PureOp::Min => "min",
        PureOp::Max => "max",
        PureOp::Abs => "abs",
        PureOp::Lt => "<",
        PureOp::Lte => "<=",
        PureOp::Gt => ">",
        PureOp::Gte => ">=",
        PureOp::NumEq => "==",
        PureOp::ZeroPred => "zero?",
        PureOp::PosPred => "pos?",
        PureOp::NegPred => "neg?",
        PureOp::EvenPred => "even?",
        PureOp::OddPred => "odd?",
        PureOp::IntCast => "int",
        PureOp::DoubleCast => "double",
        PureOp::MathRound => "math/round",
        PureOp::MathFloor => "math/floor",
        PureOp::MathCeil => "math/ceil",
        PureOp::MathPow => "math/pow",
        PureOp::MathSqrt => "math/sqrt",
        PureOp::Range => "range",
        PureOp::StartsWith => "str/starts-with?",
        PureOp::EndsWith => "str/ends-with?",
        PureOp::Includes => "str/includes?",
        PureOp::StrTrim => "str/trim",
        PureOp::StrLowerCase => "str/lower-case",
        PureOp::StrUpperCase => "str/upper-case",
        PureOp::StrJoin => "str/join",
        PureOp::StrSplit => "str/split",
        PureOp::StrReplace => "str/replace",
        PureOp::StrBlank => "str/blank?",
        PureOp::StrChars => "str/chars",
        PureOp::Subs => "subs",
        PureOp::ParseLong => "parse-long",
        PureOp::ParseDouble => "parse-double",
        PureOp::ParseBoolean => "parse-boolean",
        PureOp::Name => "name",
        PureOp::KeywordFn => "keyword",
        PureOp::Count => "count",
        PureOp::Empty => "empty?",
        PureOp::Contains => "contains?",
        PureOp::First => "first",
        PureOp::Second => "second",
        PureOp::Last => "last",
        PureOp::Rest => "rest",
        PureOp::Distinct => "distinct",
        PureOp::Reverse => "reverse",
        PureOp::Concat => "concat",
        PureOp::Take => "take",
        PureOp::Drop => "drop",
        PureOp::Nth => "nth",
        PureOp::Keys => "keys",
        PureOp::Vals => "vals",
        PureOp::Dissoc => "dissoc",
        PureOp::SelectKeys => "select-keys",
        PureOp::Merge => "merge",
        PureOp::Assoc => "assoc",
        PureOp::SetFn => "set",
        PureOp::VecFn => "vec",
        PureOp::Get => "get",
        _ => "op",
    }
}

fn expr_binding_hint(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Var(name) => Some(name.clone()),
        Expr::KeywordLookup { key, target, .. } => {
            if let Expr::Var(name) = &target.node {
                Some(format!("(:{key} {name})"))
            } else {
                Some(format!(":{key}"))
            }
        }
        _ => None,
    }
}

fn tail_expr_span(expr: &Spanned<Expr>) -> Span {
    match &expr.node {
        Expr::Let { body, .. } => tail_expr_span(body),
        Expr::Do(items) => items.last().map(tail_expr_span).unwrap_or(expr.span),
        _ => expr.span,
    }
}

/// Runtime equivalence class for `=`/`not=` (mirrors `runtara_lisp_rt::value::equiv`:
/// `Integer` and `Number` share one class because `(= 1 1.0)` holds).
fn equiv_class(ty: &StaticType) -> Option<u8> {
    match ty {
        StaticType::Boolean => Some(0),
        StaticType::Integer | StaticType::Number => Some(1),
        StaticType::String { .. } => Some(2),
        StaticType::Array { .. } => Some(3),
        StaticType::Set => Some(4),
        StaticType::Object { .. } => Some(5),
        StaticType::Any | StaticType::Null | StaticType::Nullable(_) => None,
    }
}

/// Returns `Some((left_name, right_name))` iff `a` and `b` can never be `equiv` at runtime
/// due to disjoint non-null types. Skips `Any` and direct `Null` comparisons (so defensive
/// `(= x nil)` checks are not rejected as errors).
fn disjoint_eq_types(a: &StaticType, b: &StaticType) -> Option<(&'static str, &'static str)> {
    if matches!(a, StaticType::Any | StaticType::Null)
        || matches!(b, StaticType::Any | StaticType::Null)
    {
        return None;
    }
    if a.is_nullable() && b.is_nullable() {
        // Both sides can be `nil`, so `(= nil nil)` can hold.
        return None;
    }
    let base_a = match a {
        StaticType::Nullable(inner) => inner.as_ref(),
        other => other,
    };
    let base_b = match b {
        StaticType::Nullable(inner) => inner.as_ref(),
        other => other,
    };
    let (ca, cb) = (equiv_class(base_a)?, equiv_class(base_b)?);
    if ca != cb {
        Some((base_a.display_name(), base_b.display_name()))
    } else {
        None
    }
}

/// Returns `Some((literal, literal_span, allowed_values))` iff one side is a known multi-value
/// string enum and the other side is a string/keyword literal not in `allowed_values`.
fn impossible_enum_eq<'a>(
    a_expr: &'a Spanned<Expr>,
    a_ty: &'a StaticType,
    b_expr: &'a Spanned<Expr>,
    b_ty: &'a StaticType,
) -> Option<(&'a str, Span, Vec<String>)> {
    let check = |enum_ty: &StaticType,
                 lit_expr: &'a Spanned<Expr>|
     -> Option<(&'a str, Span, Vec<String>)> {
        let base = match enum_ty {
            StaticType::Nullable(inner) => inner.as_ref(),
            other => other,
        };
        let StaticType::String {
            enum_values: Some(allowed),
        } = base
        else {
            return None;
        };
        if allowed.len() < 2 {
            return None;
        }
        let lit = literal_string_or_keyword(&lit_expr.node)?;
        if !allowed.iter().any(|v| v == lit) {
            Some((lit, lit_expr.span, allowed.clone()))
        } else {
            None
        }
    };
    check(a_ty, b_expr).or_else(|| check(b_ty, a_expr))
}
