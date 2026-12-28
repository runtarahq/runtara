// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The visual edits, applied to sources and read back.

use std::collections::BTreeMap;

use runtara_lisp::Diagnostic;
use runtara_lisp::ast::{DataType, EffectCallExpr, LayoutSidecar, LispWorkflow};
use runtara_lisp_analysis::format_workflow;
use runtara_lisp_analysis::validate::{ValidationOptions, validate_workflow_with};
use serde_json::json;

use super::flow_projection::*;
use super::kernel::{expand_with_helpers, invalid_steps};
use super::model::LispLogLevel;
use super::settings::read_settings;
use super::ui_edits::*;
use super::{CORE_NAMESPACE, WORKFLOW_NAMESPACE_PREFIX, parse_workflow};
use crate::{ErrorCategory, ErrorSeverity, LabelConcurrency, WaitForInstancesMode};

const FETCH_CUSTOMER: &str = r#"(ns corpus.fetch-customer
  (:require [runtara.core :as wf]
            [hubspot :as hubspot]))

(def config
  {:name "Fetch Customer"
   :execution-timeout-ms 30000
   :inputs {:customerId {:type :string :required true}
            :crm {:type :connection :integration "hubspot" :required true}}})

(defn run [data]
  (let [customer ^{:connection (:crm data) :timeout-ms 5000} (hubspot/get-order
                   {:id (:customerId data)})]
    {:id (:customerId data)
     :name (:name customer)}))"#;

/// A call the language's analysis does not check against a declaration: Runtara reads it.
fn read_by_runtara(call: &EffectCallExpr) -> Option<runtara_lisp_analysis::FormKind> {
    (call.namespace == CORE_NAMESPACE || call.namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX))
        .then_some(runtara_lisp_analysis::FormKind::Replaces)
}

/// Everything a workflow's check finds with no agent catalog at hand: the language's rules,
/// Runtara's settings, and that each call is a step Runtara can read.
fn check(wf: &LispWorkflow) -> Vec<Diagnostic> {
    let mut found = validate_workflow_with(
        wf,
        &ValidationOptions {
            effects: None,
            runtime_variables: &[],
            forms: Some(&read_by_runtara),
            ..ValidationOptions::default()
        },
    );
    if let Err(refusal) = read_settings(wf) {
        found.push(refusal);
    }
    let mut invalid = Vec::new();
    invalid_steps(&expand_with_helpers(&wf.body, &wf.helpers), &mut invalid);
    found.extend(invalid);
    found
}

fn assert_round_trip_idempotent(src: &str) -> LispWorkflow {
    let wf = parse_workflow(src).unwrap_or_else(|d| panic!("parse failed: {d}\nsource:\n{src}"));
    let fmt = format_workflow(&wf);
    let reparsed =
        parse_workflow(&fmt).unwrap_or_else(|d| panic!("reparse failed: {d}\nformatted:\n{fmt}"));
    assert_eq!(fmt, format_workflow(&reparsed), "format not idempotent");
    wf
}

#[test]
fn ui_edits_mutate_ast_and_round_trip_to_valid_canonical_source() {
    let src = FETCH_CUSTOMER;

    let edited = apply_ui_edit(
        src,
        UiEdit::SetStepName {
            step_id: "customer".into(),
            name: Some("Load Customer".into()),
        },
    )
    .unwrap();
    let edited = apply_ui_edit(
        &edited,
        UiEdit::SetTimeoutMs {
            step_id: "customer".into(),
            timeout_ms: Some(15000),
        },
    )
    .unwrap();
    let edited = apply_ui_edit(
        &edited,
        UiEdit::InsertAfter {
            after_step_id: "customer".into(),
            binding_name: "_".into(),
            expr_source: r#"^{:id "log-loaded"} (wf/log :info (str "Loaded " (:name customer)))"#
                .into(),
        },
    )
    .unwrap();

    let wf = parse_workflow(&edited).expect("edited source parses");
    assert!(check(&wf).is_empty());
    assert!(edited.contains(":name \"Load Customer\""));
    assert!(edited.contains(":timeout-ms 15000"));
    assert!(edited.contains(":id \"log-loaded\""));

    let deleted = apply_ui_edit(
        &edited,
        UiEdit::DeleteStep {
            step_id: "log-loaded".into(),
        },
    )
    .unwrap();
    assert!(!deleted.contains("log-loaded"));
    parse_workflow(&deleted).expect("after delete parses");

    let with_bp = apply_ui_edit(
        &deleted,
        UiEdit::SetBreakpoint {
            step_id: "customer".into(),
            breakpoint: true,
        },
    )
    .unwrap();
    assert!(with_bp.contains(":breakpoint true"));
    let wrapped = apply_ui_edit(
        &with_bp,
        UiEdit::WrapInIf {
            node_id: "customer".into(),
            cond_source: "(some? (:customerId data))".into(),
            else_source: Some("{:name \"Guest\" :email nil}".into()),
        },
    )
    .unwrap();
    assert!(wrapped.contains("(if (some? (:customerId data))"));
    let wrapped_wf = parse_workflow(&wrapped).expect("wrapped source parses");
    assert!(check(&wrapped_wf).is_empty());
}

#[test]
fn mapv_and_map_indexed_round_trip_and_promote_to_split() {
    let src = r#"(ns demo.map-shorthands
  (:require [common.utils :as utils]))

(def config
  {:name "Map Shorthands"
   :inputs {:items {:type :array :required true}}})

(defn run [data]
  (let [plain   (mapv (fn [item]
                        ^{:id "echo-item"} (utils/echo {:value item}))
                      (:items data))
        indexed (vec (map-indexed (fn [idx item]
                                    {:idx idx :val item})
                                  (:items data)))
        bare    (map-indexed (fn [i x] {:i i :x x}) (:items data))]
    {:plain plain :indexed indexed :bare bare}))"#;

    let wf = parse_workflow(src).expect("parses mapv and map-indexed");
    assert!(check(&wf).is_empty());

    // Round-trip formatting preserves mapv, vec+map-indexed, and bare map-indexed idempotently
    let fmt1 = format_workflow(&wf);
    assert!(fmt1.contains("(mapv (fn [item]"), "{fmt1}");
    assert!(fmt1.contains("(vec (map-indexed (fn [idx item]"), "{fmt1}");
    assert!(fmt1.contains("(map-indexed (fn [i x]"), "{fmt1}");
    let reparsed = parse_workflow(&fmt1).expect("reparses cleanly");
    assert_eq!(fmt1, format_workflow(&reparsed));

    // A UI edit adding `:timeout-ms` keeps the `mapv` and gives it the option as metadata.
    let promoted = apply_ui_edit(
        src,
        UiEdit::SetTimeoutMs {
            step_id: "plain".into(),
            timeout_ms: Some(5000),
        },
    )
    .expect("promote mapv on timeout edit");
    assert!(!promoted.contains("wf/split"), "{promoted}");
    assert!(promoted.contains("^{:timeout-ms 5000}"), "{promoted}");
    assert!(promoted.contains("(mapv (fn [item]"), "{promoted}");
}

#[test]
fn ui_edits_insert_delete_move_across_anchors_and_auto_requires() {
    // 1. Minimal single-expr workflow without `runtara.core` or `runtara.string`
    let minimal = r#"(ns demo.minimal
  (:require [runtara.string :as str]))

(defn run [data]
  (str/trim (:name data "world")))"#;

    // InsertAt WorkflowStart auto-wraps single-expr into (let [...] ...) and auto-adds runtara.core
    let s1 = apply_ui_edit(
        minimal,
        UiEdit::InsertAt {
            anchor: InsertAnchor::WorkflowStart,
            binding_name: Some("trimmed".into()),
            expr_source: r#"(str/upper-case (:name data "world"))"#.into(),
            ensure_requires: vec![],
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s1);
    assert!(s1.contains("(let [trimmed"));

    // InsertAt AfterNode targeting pure Binding chip `trimmed` introduces wf/log -> auto-adds runtara.core
    let s2 = apply_ui_edit(
        &s1,
        UiEdit::InsertAt {
            anchor: InsertAnchor::AfterNode {
                after_node_id: "trimmed".into(),
            },
            binding_name: None,
            expr_source: r#"^{:id "log-trimmed"} (wf/log :info trimmed)"#.into(),
            ensure_requires: vec![],
        },
    )
    .unwrap();
    let wf2 = assert_round_trip_idempotent(&s2);
    assert!(wf2.requires.iter().any(|r| r.namespace == CORE_NAMESPACE));
    assert!(check(&wf2).is_empty());

    // InsertAt with explicit ensure_requires + conflicting alias rejection (L012)
    let conflict = apply_ui_edit(
        &s2,
        UiEdit::InsertAt {
            anchor: InsertAnchor::WorkflowStart,
            binding_name: Some("_".into()),
            expr_source: "1".into(),
            ensure_requires: vec![RequireSpecInput {
                namespace: "other.pkg".into(),
                alias: Some("wf".into()),
            }],
        },
    );
    assert_eq!(conflict.unwrap_err().code, "L012");

    // MoveBinding Up/Down within let block
    let moved_down = apply_ui_edit(
        &s2,
        UiEdit::MoveBinding {
            node_id: "trimmed".into(),
            direction: MoveDirection::Down,
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&moved_down);
    let pos_log = moved_down.find("wf/log").unwrap();
    let pos_trim = moved_down.find("trimmed (str/upper-case").unwrap();
    assert!(pos_log < pos_trim, "{moved_down}");

    let moved_up = apply_ui_edit(
        &moved_down,
        UiEdit::MoveBinding {
            node_id: "trimmed".into(),
            direction: MoveDirection::Up,
        },
    )
    .unwrap();
    assert!(moved_up.find("trimmed (str/upper-case").unwrap() < moved_up.find("wf/log").unwrap());

    // DeleteNode removes pure binding and step; deleting last binding unwraps empty `let`
    let del1 = apply_ui_edit(
        &s2,
        UiEdit::DeleteNode {
            node_id: "log-trimmed".into(),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&del1);
    let del2 = apply_ui_edit(
        &del1,
        UiEdit::DeleteNode {
            node_id: "trimmed".into(),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&del2);
    assert!(
        !del2.contains("(let ["),
        "expected empty let unwrap:\n{del2}"
    );

    // Structural nodes reject DeleteNode / MoveBinding
    assert_eq!(
        apply_ui_edit(
            &s2,
            UiEdit::DeleteNode {
                node_id: "start".into()
            }
        )
        .unwrap_err()
        .code,
        "L040"
    );
}

#[test]
fn ui_edits_insert_into_all_container_slots_and_merge_anchor() {
    let base = r#"(ns demo.slots
  (:require [runtara.core :as wf]))

(def config {:name "Slots" :durable true})

(defn run [data]
  (let [cond-res (if (:ok data)
                   ^{:id "then-log"} (wf/log :info "then"))
        c-res (cond
                (:a data) ^{:id "c1-log"} (wf/log :info "c1")
                :else ^{:id "ce-log"} (wf/log :info "ce"))
        k-res (case (:k data)
                :x ^{:id "kx-log"} (wf/log :info "kx")
                ^{:id "kd-log"} (wf/log :info "kd"))
        p-res (let [b1 (future ^{:id "b1-log"} (wf/log :info "b1")) b2 (future ^{:id "b2-log"} (wf/log :info "b2"))] {:b1 @b1 :b2 @b2})
        t-res (try
                (fn [] ^{:id "tb-log"} (wf/log :info "tb"))
                (fn [err]
                  (cond
                    (= (:code err) "E1") ^{:id "tc-log"} (wf/log :warning "tc")
                    :else ^{:id "te-log"} (wf/log :error "te"))))
        s-res ^{:id "sp"} (mapv (fn [item] ^{:id "sp-log"} (wf/log :info "sp")) (:items data))
        w-res ^{:id "wh"} (loop [p nil i 0] (if (and (< i 10) (< i 1)) (recur ^{:id "wh-log"} (wf/log :info "wh") (inc i)) p))
        sig ^{:id "ws" :on-wait (fn [sig] ^{:id "ow-log"} (wf/log :info "ow"))} (wf/wait-for-signal {})]
    [cond-res c-res k-res p-res t-res s-res w-res sig]))"#;

    let wf = parse_workflow(base).unwrap();
    let view = project_flow_graph(&wf, None);
    let merge_id = view
        .nodes
        .iter()
        .find(|n| matches!(&n.detail, FlowNodeDetail::Merge { branch_owner_id } if branch_owner_id == "cond-res"))
        .map(|n| n.id.clone())
        .expect("merge node for if");

    // InsertAfter merge:N resolves to owning If node in `let`
    let after_merge = apply_ui_edit(
        base,
        UiEdit::InsertAt {
            anchor: InsertAnchor::AfterNode {
                after_node_id: merge_id,
            },
            binding_name: Some("post_if".into()),
            expr_source: "42".into(),
            ensure_requires: vec![],
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&after_merge);
    assert!(after_merge.contains("post_if 42"));

    // Insert into every slot kind (including creating missing `if` else branch)
    let slots = [
        ("cond-res", "then", "in-if-then"),
        ("cond-res", "else", "in-if-else"),
        ("c-res", "arm:0", "in-cond-0"),
        ("c-res", "else", "in-cond-else"),
        ("k-res", "arm:0", "in-case-0"),
        ("k-res", "else", "in-case-else"),
        ("p-res", "branch:b1", "in-par-b1"),
        ("t-res", "body", "in-try-body"),
        ("t-res", "catch:0", "in-try-c0"),
        ("t-res", "catch:else", "in-try-else"),
        ("sp", "body", "in-split"),
        ("wh", "body", "in-while"),
        ("ws", "on-wait", "in-on-wait"),
    ];
    let mut cur = base.to_string();
    for (cid, slot, var_name) in slots {
        cur = apply_ui_edit(
            &cur,
            UiEdit::InsertAt {
                anchor: InsertAnchor::IntoSlot {
                    container_node_id: cid.into(),
                    slot: slot.into(),
                },
                binding_name: Some(var_name.into()),
                expr_source: "1".into(),
                ensure_requires: vec![],
            },
        )
        .unwrap_or_else(|e| panic!("IntoSlot ({cid}, {slot}) failed: {e}"));
        assert_round_trip_idempotent(&cur);
        assert!(cur.contains(var_name), "missing `{var_name}` in:\n{cur}");
    }
}

#[test]
fn ui_edits_inspector_updates_for_steps_agent_embed_control_binding_and_return() {
    let src = r#"(ns demo.inspector
  (:require [runtara.core :as wf]
            [http :as http]
            [workflow.child-a :as child-a]))

(def config
  {:name "Inspector"
   :durable true
   :state {:stage {:type :string}}})

(defn- add-one [n]
  (+ n 1))

(defn run [data]
  (let [x 10
        ag ^{:timeout-ms 1000} (http/http-request {:url (:url data)})
        emb ^{:id "emb-1"} (child-a/run {:v 1})
        dl ^{:id "dl-1"} (wf/delay 100)
        lg ^{:id "lg-1"} (wf/log :info "hi")
        st ^{:id "st-1"} (wf/set-state {:stage "a"})
        ws ^{:id "ws-1"} (wf/wait-for-signal {})
        wi ^{:id "wi-1"} (wf/wait-for-instances [(:id data)])
        sp (mapv (fn [item] ^{:id "sp-http"} (http/http-request {:url item})) (:items data))
        wh ^{:id "wh-1"} (loop [p nil i 0] (if (and (< i 10) (< i 2)) (recur ^{:id "wh-dl"} (wf/delay 10) (inc i)) p))
        cond-v (if (:flag data) 1 2)
        case-v (case (:k data) :a 1 2)
        cd-v (cond (:a data) 1 :else 2)
        tr-v (try (fn [] 1) (fn [err] (cond (= (:code err) "X") 2 :else 3)))
        par-v (let [b1 (future 1) b2 (future 2)] {:b1 @b1 :b2 @b2})]
    {:x x :ag ag}))"#;

    // UpdateBindingExpr using helper reference + destructuring
    let s = apply_ui_edit(
        src,
        UiEdit::UpdateBindingExpr {
            node_id: "x".into(),
            pattern: Some("y".into()),
            expr_source: Some("(add-one 41)".into()),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s);
    assert!(s.contains("y (add-one 41)"));

    // UpdateAgentStep including agent_id change (auto-requires new agent) & clearing timeoutMs via JSON null
    let agent_patch: UiEdit = serde_json::from_value(json!({
        "op": "updateAgentStep",
        "nodeId": "ag",
        "name": "Call CRM",
        "agentId": "crm.client",
        "capabilityId": "fetch",
        "connection": "\"crm-conn\"",
        "inputs": {"id": "(:id data)"},
        "maxRetries": 2,
        "retryDelayMs": 500,
        "timeoutMs": null,
        "durable": true,
        "breakpoint": true
    }))
    .unwrap();
    let s = apply_ui_edit(&s, agent_patch).unwrap();
    let wf_ag = assert_round_trip_idempotent(&s);
    assert!(wf_ag.requires.iter().any(|r| r.namespace == "crm.client"));
    assert!(s.contains(":name \"Call CRM\""));
    assert!(!s.contains(":timeout-ms 1000"));

    // UpdateEmbedStep with new child_workflow_id
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateEmbedStep {
            node_id: "emb-1".into(),
            id: None,
            name: Some(Some("Subflow".into())),
            child_workflow_id: Some("child-b".into()),
            child_version: Some("3".into()),
            inputs: Some(BTreeMap::from([("x".into(), "1".into())])),
            max_retries: Some(Some(1)),
            retry_delay_ms: Some(Some(200)),
            timeout_ms: Some(Some("5000".into())),
            durable: Some(Some(true)),
            breakpoint: Some(false),
        },
    )
    .unwrap();
    let wf_emb = assert_round_trip_idempotent(&s);
    assert!(
        wf_emb
            .requires
            .iter()
            .any(|r| r.namespace == "workflow.child-b")
    );
    assert!(s.contains(":version 3"));

    // UpdateStepConfig across Delay, Log, SetState, WaitForSignal, WaitForInstances, Split, While
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateStepConfig {
            node_id: "dl-1".into(),
            id: None,
            name: None,
            breakpoint: Some(true),
            durable: None,
            timeout_ms: None,
            max_retries: None,
            retry_delay_ms: None,
            duration_ms: Some("250".into()),
            log_level: None,
            message: None,
            context: None,
            error_category: None,
            error_code: None,
            error_severity: None,
            state_values: None,
            instance_ids: None,
            wait_mode: None,
            deadline_ms: None,
            wait_message: None,
            wait_assignee: None,
            response_schema: None,
            action_key: None,
            action_correlation: None,
            action_context: None,
            on_wait_signal_var: None,
            include_meta: None,
            parallelism: None,
            dont_stop_on_failed: None,
            max_iterations: None,
        },
    )
    .unwrap();
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateStepConfig {
            node_id: "lg-1".into(),
            id: None,
            name: None,
            breakpoint: None,
            durable: None,
            timeout_ms: None,
            max_retries: None,
            retry_delay_ms: None,
            duration_ms: None,
            log_level: Some(LispLogLevel::Warning),
            message: Some("\"updated\"".into()),
            context: Some(BTreeMap::from([("k".into(), "y".into())])),
            error_category: None,
            error_code: None,
            error_severity: None,
            state_values: None,
            instance_ids: None,
            wait_mode: None,
            deadline_ms: None,
            wait_message: None,
            wait_assignee: None,
            response_schema: None,
            action_key: None,
            action_correlation: None,
            action_context: None,
            on_wait_signal_var: None,
            include_meta: None,
            parallelism: None,
            dont_stop_on_failed: None,
            max_iterations: None,
        },
    )
    .unwrap();
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateStepConfig {
            node_id: "ws-1".into(),
            id: None,
            name: None,
            breakpoint: None,
            durable: None,
            timeout_ms: Some(Some("60000".into())),
            max_retries: None,
            retry_delay_ms: None,
            duration_ms: None,
            log_level: None,
            message: None,
            context: None,
            error_category: None,
            error_code: None,
            error_severity: None,
            state_values: None,
            instance_ids: None,
            wait_mode: None,
            deadline_ms: None,
            wait_message: None,
            wait_assignee: None,
            response_schema: None,
            action_key: Some(Some("approve".into())),
            action_correlation: Some(BTreeMap::from([("id".into(), "y".into())])),
            action_context: None,
            on_wait_signal_var: Some(Some("sig".into())),
            include_meta: None,
            parallelism: None,
            dont_stop_on_failed: None,
            max_iterations: None,
        },
    )
    .unwrap();
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateStepConfig {
            node_id: "wi-1".into(),
            id: None,
            name: None,
            breakpoint: None,
            durable: None,
            timeout_ms: None,
            max_retries: None,
            retry_delay_ms: None,
            duration_ms: None,
            log_level: None,
            message: None,
            context: None,
            error_category: None,
            error_code: None,
            error_severity: None,
            state_values: None,
            instance_ids: Some("[(:id data)]".into()),
            wait_mode: Some(WaitForInstancesMode::Any),
            deadline_ms: Some(Some("5000".into())),
            wait_message: None,
            wait_assignee: None,
            response_schema: None,
            action_key: None,
            action_correlation: None,
            action_context: None,
            on_wait_signal_var: None,
            include_meta: None,
            parallelism: None,
            dont_stop_on_failed: None,
            max_iterations: None,
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s);

    // UpdateControlExpr on If, Case, Cond, Try, Parallel, Split, While
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateControlExpr {
            node_id: "cond-v".into(),
            cond_expr: Some("(:other data)".into()),
            condition_spec: None,
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            arm_condition_specs: None,
            error_var: None,
            catch_conds: None,
            branch_names: None,
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            dont_stop_on_failed: None,
            prev_var: None,
            condition_expr: None,
            max_iterations: None,
            id: None,
            name: None,
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            remove_arm_index: None,
            remove_else: Some(true),
        },
    )
    .unwrap();
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateControlExpr {
            node_id: "case-v".into(),
            cond_expr: None,
            condition_spec: None,
            scrutinee_expr: Some("(:kind data)".into()),
            case_match_values: Some(vec![json!(":vip")]),
            arm_tests: None,
            arm_condition_specs: None,
            error_var: None,
            catch_conds: None,
            branch_names: None,
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            dont_stop_on_failed: None,
            prev_var: None,
            condition_expr: None,
            max_iterations: None,
            id: None,
            name: None,
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            remove_arm_index: None,
            remove_else: None,
        },
    )
    .unwrap();
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateControlExpr {
            node_id: "cd-v".into(),
            cond_expr: None,
            condition_spec: None,
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: Some(vec!["(:b data)".into()]),
            arm_condition_specs: None,
            error_var: None,
            catch_conds: None,
            branch_names: None,
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            dont_stop_on_failed: None,
            prev_var: None,
            condition_expr: None,
            max_iterations: None,
            id: None,
            name: None,
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            remove_arm_index: None,
            remove_else: None,
        },
    )
    .unwrap();
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateControlExpr {
            node_id: "tr-v".into(),
            cond_expr: None,
            condition_spec: None,
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            arm_condition_specs: None,
            error_var: Some("ex".into()),
            catch_conds: Some(vec!["(= (:code ex) \"Y\")".into()]),
            branch_names: None,
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            dont_stop_on_failed: None,
            prev_var: None,
            condition_expr: None,
            max_iterations: None,
            id: None,
            name: None,
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            remove_arm_index: None,
            remove_else: None,
        },
    )
    .unwrap();
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateControlExpr {
            node_id: "par-v".into(),
            cond_expr: None,
            condition_spec: None,
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            arm_condition_specs: None,
            error_var: None,
            catch_conds: None,
            branch_names: Some(vec!["left".into(), "right".into()]),
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            dont_stop_on_failed: None,
            prev_var: None,
            condition_expr: None,
            max_iterations: None,
            id: None,
            name: None,
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            remove_arm_index: None,
            remove_else: None,
        },
    )
    .unwrap();
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateControlExpr {
            node_id: "sp".into(),
            cond_expr: None,
            condition_spec: None,
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            arm_condition_specs: None,
            error_var: None,
            catch_conds: None,
            branch_names: None,
            item_var: Some("row".into()),
            index_var: Some(Some("idx".into())),
            collection_expr: None,
            parallelism: Some(Some("4".into())),
            dont_stop_on_failed: None,
            prev_var: None,
            condition_expr: None,
            max_iterations: None,
            id: None,
            name: None,
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            remove_arm_index: None,
            remove_else: None,
        },
    )
    .unwrap();
    // A while's condition and variables are not a loop's: the edit is refused.
    let refused = apply_ui_edit(
        &s,
        UiEdit::UpdateControlExpr {
            node_id: "wh-1".into(),
            cond_expr: None,
            condition_spec: None,
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            arm_condition_specs: None,
            error_var: None,
            catch_conds: None,
            branch_names: None,
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            dont_stop_on_failed: None,
            prev_var: Some("acc".into()),
            condition_expr: Some("(< (count acc) 5)".into()),
            max_iterations: Some(Some(10)),
            id: None,
            name: None,
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            remove_arm_index: None,
            remove_else: None,
        },
    )
    .unwrap_err();
    assert!(refused.message.contains("loop"), "{refused}");
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateReturnExpr {
            expr_source: Some("{:y y :ag ag}".into()),
            return_spec: None,
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s);
    assert!(s.contains("{:y y :ag ag}"));
    assert!(s.contains(":parallelism 4"));
    assert!(s.contains("left (future"), "{s}");
    // Each step is written back as the call it is, with what the edits asked for.
    let said = flat(&s);
    for part in [
        "ag ^{:name \"Call CRM\" :connection \"crm-conn\" \
         :max-retries 2 :retry-delay-ms 500 :durable true :breakpoint true} (client/fetch {:id (:id data)})",
        "emb ^{:id \"emb-1\" :name \"Subflow\" :version 3 :max-retries 1 \
         :retry-delay-ms 200 :timeout-ms 5000 :durable true} (child-b/run {:x 1})",
        "dl ^{:id \"dl-1\" :breakpoint true} (wf/delay 250)",
        "lg ^{:id \"lg-1\" :context {:k y}} (wf/log :warning \"updated\")",
        "ws ^{:id \"ws-1\" :on-wait (fn [sig] nil)} (wf/wait-for-signal {:timeout-ms 60000 :action {:key \"approve\" :correlation {:id y}}})",
        "wi ^{:id \"wi-1\" :mode :any :deadline-ms 5000} (wf/wait-for-instances [(:id data)])",
        "sp ^{:parallelism 4} (map-indexed (fn [idx row]",
    ] {
        assert!(said.contains(part), "missing `{part}` in:\n{s}");
    }

    // UpdateStepConfig on Error step
    let err_src = r#"(ns demo.err (:require [runtara.core :as wf]))
(defn run [data]
  (if (:ok data)
    {:ok true}
    (let [e1 (fail {:category :permanent :code "OLD" :message "m"})]
      e1)))"#;
    // `fail` is a function of the language's: the binding it is the value of names it.
    let err_upd = apply_ui_edit(
        err_src,
        UiEdit::UpdateStepConfig {
            node_id: "e1".into(),
            id: None,
            name: None,
            breakpoint: None,
            durable: None,
            timeout_ms: None,
            max_retries: None,
            retry_delay_ms: None,
            duration_ms: None,
            log_level: None,
            message: Some("\"new-msg\"".into()),
            context: None,
            error_category: Some(ErrorCategory::Transient),
            error_code: Some("NEW".into()),
            error_severity: Some(Some(ErrorSeverity::Critical)),
            state_values: None,
            instance_ids: None,
            wait_mode: None,
            deadline_ms: None,
            wait_message: None,
            wait_assignee: None,
            response_schema: None,
            action_key: None,
            action_correlation: None,
            action_context: None,
            on_wait_signal_var: None,
            include_meta: None,
            parallelism: None,
            dont_stop_on_failed: None,
            max_iterations: None,
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&err_upd);
    assert!(err_upd.contains(":category :transient"));
    assert!(err_upd.contains(":code \"NEW\""));
    assert!(err_upd.contains(":severity :critical"));
    assert!(err_upd.contains(":message \"new-msg\""));

    // A `fail` that is no binding's value has no node of its own to address.
    let bare = r#"(ns demo.err)
(defn run [data]
  (if (:ok data) {:ok true} (fail {:code "OLD" :message "m" :id "e1"})))"#;
    for node in ["e1", "step"] {
        assert_eq!(
            edit(
                bare,
                json!({"op": "updateStepConfig", "nodeId": node, "errorCode": "NEW"})
            )
            .unwrap_err()
            .code,
            "L041"
        );
    }
}

#[test]
fn ui_edits_wrap_unwrap_and_arm_branch_mutations_preserve_step_ids() {
    let base = r#"(ns demo.wrap
  (:require [runtara.core :as wf]
            [http :as http]))

(def config {:name "Wrap" :durable true})

(defn run [data]
  (let [resp (http/http-request {:url (:url data)})]
    resp))"#;

    // WrapInTry materializes `:id "resp"` and never emits empty `(cond)`
    let in_try = apply_ui_edit(
        base,
        UiEdit::WrapInTry {
            node_id: "resp".into(),
            error_var: Some("err".into()),
            catch_cond_source: None,
            catch_handler_source: None,
            else_source: None,
        },
    )
    .unwrap();
    let wf_try = assert_round_trip_idempotent(&in_try);
    assert!(in_try.contains(":id \"resp\""), "{in_try}");
    assert!(!in_try.contains("(cond)"), "{in_try}");
    assert!(check(&wf_try).is_empty());

    // AddTryCatchArm + UnwrapContainer: inner step keeps its explicit `:id "resp"`,
    // so the wrapping Try takes `"resp-2"`.
    let try_graph = project_flow_graph(&wf_try, None);
    let wrapped_http = try_graph
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Agent)
        .expect("wrapped agent step");
    assert_eq!(wrapped_http.id, "resp");
    assert_eq!(wrapped_http.runtime_step_id.as_deref(), Some("resp"));
    let try_node_id = try_graph
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Try)
        .expect("try container")
        .id
        .clone();
    assert_eq!(try_node_id, "resp-2");

    let with_catch = apply_ui_edit(
        &in_try,
        UiEdit::AddTryCatchArm {
            node_id: try_node_id.clone(),
            cond_source: Some(r#"(= (:category err) "transient")"#.into()),
            handler_source: Some("{:retry true}".into()),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&with_catch);

    let unwrapped_try = apply_ui_edit(
        &with_catch,
        UiEdit::UnwrapContainer {
            node_id: try_node_id,
            keep_slot: Some("body".into()),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&unwrapped_try);

    // WrapInSplit -> UnwrapContainer
    let in_split = apply_ui_edit(
        base,
        UiEdit::WrapInSplit {
            node_id: "resp".into(),
            collection_source: "(:items data)".into(),
            item_var: Some("it".into()),
            index_var: Some("idx".into()),
        },
    )
    .unwrap();
    let wf_split = assert_round_trip_idempotent(&in_split);
    assert!(check(&wf_split).is_empty());

    // WrapInWhile -> UnwrapContainer
    let in_while = apply_ui_edit(
        base,
        UiEdit::WrapInWhile {
            node_id: "resp".into(),
            condition_source: "(< idx 3)".into(),
            prev_var: Some("prev".into()),
            index_var: Some("idx".into()),
            max_iterations: Some(5),
        },
    )
    .unwrap();
    let wf_while = assert_round_trip_idempotent(&in_while);
    assert!(check(&wf_while).is_empty());

    // WrapInParallel + AddParallelBranch + RemoveParallelBranch + UnwrapContainer
    let in_par = apply_ui_edit(
        base,
        UiEdit::WrapInParallel {
            node_id: "resp".into(),
            branch_name: Some("primary".into()),
            second_branch_name: Some("audit".into()),
            second_branch_source: Some("^{:id \"audit-log\"} (wf/log :info \"audit\")".into()),
        },
    )
    .unwrap();
    let wf_par = assert_round_trip_idempotent(&in_par);
    assert!(check(&wf_par).is_empty());
    let par_graph = project_flow_graph(&wf_par, None);
    let par_node_id = par_graph
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Parallel)
        .expect("parallel container")
        .id
        .clone();
    assert_eq!(par_node_id, "resp-2");
    let added_br = apply_ui_edit(
        &in_par,
        UiEdit::AddParallelBranch {
            node_id: par_node_id.clone(),
            branch_name: "extra".into(),
            expr_source: Some("42".into()),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&added_br);
    let removed_br = apply_ui_edit(
        &added_br,
        UiEdit::RemoveParallelBranch {
            node_id: par_node_id.clone(),
            branch_name: "extra".into(),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&removed_br);
    let unwrapped_par = apply_ui_edit(
        &removed_br,
        UiEdit::UnwrapContainer {
            node_id: par_node_id,
            keep_slot: Some("branch:primary".into()),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&unwrapped_par);

    // AddCondArm & AddCaseArm
    let cond_case_src = r#"(ns demo.arms (:require [runtara.core :as wf]))
(defn run [data]
  (let [a (cond (:x data) 1 :else 0)
        b (case (:k data) :one 1 2)]
    [a b]))"#;
    let s_cond = apply_ui_edit(
        cond_case_src,
        UiEdit::AddCondArm {
            node_id: "a".into(),
            test_source: Some("(:y data)".into()),
            body_source: Some("2".into()),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s_cond);
    let s_case = apply_ui_edit(
        &s_cond,
        UiEdit::AddCaseArm {
            node_id: "b".into(),
            match_value: Some(json!(":two")),
            body_source: Some("22".into()),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s_case);
    assert!(s_case.contains(":two") && s_case.contains("22"), "{s_case}");
}

#[test]
fn ui_edits_workflow_config_schemas_variables_and_helpers() {
    let base = r#"(ns demo.cfg
  (:require [runtara.core :as wf]))

(defn- helper-a [x]
  (+ x 1))

(defn run [data]
  (let [v (helper-a (:n data))]
    v))"#;

    let s1 = apply_ui_edit(
        base,
        UiEdit::UpdateWorkflowConfig {
            namespace: Some("demo.renamed".into()),
            name: Some("Renamed Flow".into()),
            description: Some(Some("Desc".into())),
            durable: Some(Some(true)),
            carry_state_forward: Some(Some(true)),
            keep_latest_per_label: Some(Some(true)),
            label_concurrency: Some(Some(crate::LabelConcurrency::Queue)),
            label_required: Some(Some(true)),
            on_upgrade: Some(Some(crate::OnUpgrade::Skip)),
            execution_timeout_ms: Some(Some(120_000)),
            max_lifetime: Some(Some("14d".into())),
            rate_limit_budget_ms: Some(5_000),
            data_param: Some("{:keys [n] :or {n 1}}".into()),
            ctx_param: Some(Some("{:keys [variables run]}".into())),
        },
    )
    .unwrap();
    let wf1 = assert_round_trip_idempotent(&s1);
    assert_eq!(wf1.namespace.as_deref(), Some("demo.renamed"));
    assert_eq!(wf1.name, "Renamed Flow");
    // Runtara's settings are the header keys the language leaves unread.
    let settings1 = read_settings(&wf1).unwrap();
    assert_eq!(settings1.durable, Some(true));
    assert_eq!(settings1.carry_state_forward, Some(true));
    assert_eq!(settings1.keep_latest_per_label, Some(true));
    assert_eq!(settings1.label_concurrency, Some(LabelConcurrency::Queue));
    assert_eq!(settings1.label_required, Some(true));
    assert_eq!(settings1.on_upgrade, Some(crate::OnUpgrade::Skip));
    assert_eq!(settings1.execution_timeout_ms, Some(120_000));
    assert_eq!(settings1.max_lifetime.as_deref(), Some("14d"));
    assert_eq!(settings1.rate_limit_budget_ms, 5_000);

    // UpsertSchemaField & DeleteSchemaField
    let s2 = apply_ui_edit(
        &s1,
        UiEdit::UpsertSchemaField {
            target: SchemaTarget::Inputs,
            field_name: "orderId".into(),
            previous_name: None,
            field: SchemaFieldInput {
                field_type: DataType::String,
                description: Some("Order ID".into()),
                required: true,
                nullable: None,
                default: None,
                example: None,
                items: None,
                enum_values: None,
                integration: None,
                properties: None,
                label: Some("Order ID".into()),
                placeholder: None,
                order: Some(1),
                format: None,
                min: None,
                max: None,
                pattern: None,
                visible_when: Some("(= (:mode form) \"manual\")".into()),
                required_when: None,
            },
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s2);
    assert!(s2.contains(":visible-when (fn [form]"));

    let s3 = apply_ui_edit(
        &s2,
        UiEdit::DeleteSchemaField {
            target: SchemaTarget::Inputs,
            field_name: "orderId".into(),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s3);
    assert!(!s3.contains("orderId"));

    // UpsertVariable & DeleteVariable
    let s4 = apply_ui_edit(
        &s3,
        UiEdit::UpsertVariable {
            name: "taxRate".into(),
            previous_name: None,
            variable: VariableInput {
                var_type: DataType::Number,
                value: json!(0.23),
                description: Some("VAT".into()),
            },
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s4);
    let s5 = apply_ui_edit(
        &s4,
        UiEdit::DeleteVariable {
            name: "taxRate".into(),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s5);
    assert!(!s5.contains("taxRate"));

    // UpsertHelper (rename updates call sites) & DeleteHelper
    let s6 = apply_ui_edit(
        &s5,
        UiEdit::UpsertHelper {
            name: "helper-b".into(),
            previous_name: Some("helper-a".into()),
            params: vec!["x".into()],
            body_source: "(+ x 10)".into(),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s6);
    assert!(s6.contains("(defn- helper-b [x]"));
    assert!(s6.contains("(helper-b (:n data))"));

    // Impure helper rejected with L030
    let impure = apply_ui_edit(
        &s6,
        UiEdit::UpsertHelper {
            name: "bad-helper".into(),
            previous_name: None,
            params: vec!["x".into()],
            body_source: "(wf/delay 10)".into(),
        },
    );
    assert_eq!(impure.unwrap_err().code, "L030");

    // Deleting a helper still referenced by `v` emits source that fails re-parse with L015;
    // once `v` no longer calls it, DeleteHelper round-trips cleanly.
    let dangling = apply_ui_edit(
        &s6,
        UiEdit::DeleteHelper {
            name: "helper-b".into(),
        },
    )
    .unwrap();
    assert_eq!(parse_workflow(&dangling).unwrap_err().code, "L015");

    let s6_unlinked = apply_ui_edit(
        &s6,
        UiEdit::UpdateBindingExpr {
            node_id: "v".into(),
            pattern: None,
            expr_source: Some("n".into()),
        },
    )
    .unwrap();
    let s7 = apply_ui_edit(
        &s6_unlinked,
        UiEdit::DeleteHelper {
            name: "helper-b".into(),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s7);
    assert!(!s7.contains("defn- helper-b"));
}

#[test]
fn ui_edits_upsert_helper_renames_calls_across_step_options_and_defaults() {
    let src = r#"(ns demo.helper-rename
  (:require [runtara.core :as wf]
            [hubspot :as hubspot]
            [workflow.child-flow :as child]))

(defn- mk-str [x]
  (str "v:" x))

(defn- mk-num [n]
  (+ n 1000))

(def config
  {:name "Helper Rename"
   :durable true
   :inputs {:mode {:type :string :required true}
            :extra {:type :string
                    :visible-when (fn [f] (= (mk-str (:mode f)) "v:manual"))}}
   :outputs {:out {:type :string
                   :required-when (fn [f] (= (mk-str (:mode f)) "v:strict"))}}
   :state {:stage {:type :string}}})

(defn run [{:keys [mode] :or {mode (mk-str "init")}}]
  (let [{:keys [tag] :or {tag (mk-str mode)}} {:tag nil}
        ag ^{:connection (mk-str "hs-conn") :timeout-ms (mk-num 1500)} (hubspot/get-order
             {:id (mk-str "ord")})
        em ^{:timeout-ms (mk-num 2500)} (child/run
             {:x (mk-str "em")})
        sp ^{:id "sp" :timeout-ms (mk-num 3500)} (mapv (fn [item] ^{:id "sp-log"} (wf/log :info (mk-str item))) [1])
        wh ^{:id "wh" :timeout-ms (mk-num 4500)} (loop [prev nil idx 0] (if (and (< idx 2) (< idx 1)) (recur ^{:id "wh-log"} (wf/log :info (mk-str idx)) (inc idx)) prev))
        ws (wf/wait-for-signal
             {:id "ws"
              :timeout-ms (mk-num 5500)
              :response-schema {:sig {:type :string}}
              :action {:key "wait"
                       :correlation {:id (mk-str "wcorr")}
                       :context {:note (mk-str "wctx")}}})
        wi ^{:id "wi" :deadline-ms (mk-num 6500)} (wf/wait-for-instances
             [(mk-str "inst-1")])]
    [ag em sp wh ws wi]))"#;

    let edited_str = apply_ui_edit(
        src,
        UiEdit::UpsertHelper {
            name: "build-str".into(),
            previous_name: Some("mk-str".into()),
            params: vec!["x".into()],
            body_source: r#"(str "v:" x)"#.into(),
        },
    )
    .unwrap();
    let wf_after_str = assert_round_trip_idempotent(&edited_str);
    assert!(
        !edited_str.contains("(mk-str") && !edited_str.contains("defn- mk-str"),
        "stale mk-str reference remained:\n{edited_str}"
    );
    assert!(edited_str.contains("(build-str mode)"));
    assert!(edited_str.contains("(build-str \"hs-conn\")"));
    assert!(edited_str.contains("(build-str \"wcorr\")"));
    assert!(edited_str.contains("(build-str \"init\")"));
    assert_eq!(wf_after_str.helpers[0].name.node, "build-str");

    let edited_num = apply_ui_edit(
        &edited_str,
        UiEdit::UpsertHelper {
            name: "calc-num".into(),
            previous_name: Some("mk-num".into()),
            params: vec!["n".into()],
            body_source: "(+ n 1000)".into(),
        },
    )
    .unwrap();
    let wf_after_num = assert_round_trip_idempotent(&edited_num);
    assert!(
        !edited_num.contains("(mk-num") && !edited_num.contains("defn- mk-num"),
        "stale mk-num reference remained:\n{edited_num}"
    );
    assert!(edited_num.contains("(calc-num 1500)"));
    assert!(edited_num.contains("(calc-num 2500)"));
    assert!(edited_num.contains("(calc-num 3500)"));
    assert!(edited_num.contains("(calc-num 4500)"));
    assert!(edited_num.contains("(calc-num 5500)"));
    assert!(edited_num.contains("(calc-num 6500)"));
    assert_eq!(wf_after_num.helpers[1].name.node, "calc-num");
}

#[test]
fn node_layout_default_position_and_case_keyword_and_blank_name_validation() {
    // NodeLayout without `position` parses cleanly with default Position { x: 0.0, y: 0.0 }
    let sidecar_json = r#"{"schemaVersion":1,"nodes":{"loop-items":{"collapsed":true}}}"#;
    let sidecar: LayoutSidecar = serde_json::from_str(sidecar_json).unwrap();
    let nl = sidecar.nodes.get("loop-items").unwrap();
    assert_eq!(nl.position.x, 0.0);
    assert_eq!(nl.position.y, 0.0);
    assert_eq!(nl.collapsed, Some(true));

    // AddCaseArm and UpdateControlExpr reject invalid keyword literals with L020
    let case_src = r#"(ns demo.case-kw (:require [runtara.core :as wf]))
(defn run [data]
  (case (:k data)
    :one 1
    2))"#;
    for bad_kw in [":", ":bad key", "::ns", ":a.b", ":a/b", ":123"] {
        let err_add = apply_ui_edit(
            case_src,
            UiEdit::AddCaseArm {
                node_id: "case-1".into(),
                match_value: Some(json!(bad_kw)),
                body_source: Some("99".into()),
            },
        )
        .unwrap_err();
        assert_eq!(err_add.code, "L020", "bad_kw={bad_kw}: {err_add:?}");

        let err_upd = apply_ui_edit(
            case_src,
            UiEdit::UpdateControlExpr {
                node_id: "case-1".into(),
                cond_expr: None,
                condition_spec: None,
                scrutinee_expr: None,
                arm_tests: None,
                arm_condition_specs: None,
                case_match_values: Some(vec![json!(bad_kw)]),
                error_var: None,
                catch_conds: None,
                branch_names: None,
                item_var: None,
                index_var: None,
                collection_expr: None,
                parallelism: None,
                dont_stop_on_failed: None,
                prev_var: None,
                condition_expr: None,
                max_iterations: None,
                id: None,
                name: None,
                max_retries: None,
                retry_delay_ms: None,
                timeout_ms: None,
                durable: None,
                breakpoint: None,
                remove_arm_index: None,
                remove_else: None,
            },
        )
        .unwrap_err();
        assert_eq!(err_upd.code, "L020", "bad_kw={bad_kw}: {err_upd:?}");
    }

    // UpdateWorkflowConfig rejects blank workflow name with L040
    let err_name = apply_ui_edit(
        case_src,
        UiEdit::UpdateWorkflowConfig {
            namespace: None,
            name: Some("   ".into()),
            description: None,
            durable: None,
            carry_state_forward: None,
            keep_latest_per_label: None,
            label_concurrency: None,
            label_required: None,
            on_upgrade: None,
            execution_timeout_ms: None,
            max_lifetime: None,
            rate_limit_budget_ms: None,
            data_param: None,
            ctx_param: None,
        },
    )
    .unwrap_err();
    assert_eq!(err_name.code, "L040");
}

#[test]
fn flow_projection_detail_formatters_preserve_custom_require_aliases() {
    let src = r#"(ns demo.custom-alias
  (:require [runtara.core :as core]
            [runtara.string :as s]))

(defn run [data]
  (let [tag (s/trim (:x data))
        _ ^{:id "log-1"} (core/log :info (s/upper-case tag))]
    (if (s/blank? tag)
      "empty"
      (s/lower-case tag))))"#;

    let wf = parse_workflow(src).unwrap();
    let view = project_flow_graph(&wf, None);

    let tag_node = view.nodes.iter().find(|n| n.id == "tag").unwrap();
    let FlowNodeDetail::Binding { expr_source, .. } = &tag_node.detail else {
        panic!("expected Binding detail");
    };
    assert!(expr_source.contains("s/trim"), "{expr_source}");

    let log_node = view.nodes.iter().find(|n| n.id == "log-1").unwrap();
    let FlowNodeDetail::Log { message, .. } = &log_node.detail else {
        panic!("expected Log detail");
    };
    assert!(message.contains("s/upper-case"), "{message}");

    let if_node = view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::If)
        .unwrap();
    let FlowNodeDetail::If { cond_expr, .. } = &if_node.detail else {
        panic!("expected If detail");
    };
    assert!(cond_expr.contains("s/blank?"), "{cond_expr}");

    let finish_node = view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Finish)
        .unwrap();
    let FlowNodeDetail::Finish { return_expr, .. } = &finish_node.detail else {
        panic!("expected Finish detail");
    };
    assert!(return_expr.contains("s/lower-case"), "{return_expr}");

    // Projected expr_source round-trips cleanly back through UpdateBindingExpr
    let re_edited = apply_ui_edit(
        src,
        UiEdit::UpdateBindingExpr {
            node_id: "tag".into(),
            pattern: None,
            expr_source: Some(expr_source.clone()),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&re_edited);
}

#[test]
fn ui_edits_wrap_split_and_while_on_unbound_root_materialize_step_id() {
    let bare_root = r#"(ns demo.unbound-wrap
  (:require [runtara.core :as wf]))

(def config {:name "Unbound Wrap" :durable true})

(defn run [data]
  ^{:id "log-only"} (wf/log :info "only"))"#;

    let in_split = apply_ui_edit(
        bare_root,
        UiEdit::WrapInSplit {
            node_id: "log-only".into(),
            collection_source: "[1 2]".into(),
            item_var: None,
            index_var: None,
        },
    )
    .unwrap();
    let wf_split = assert_round_trip_idempotent(&in_split);
    assert!(in_split.contains(":id \"split-1\""), "{in_split}");
    let diags_split = check(&wf_split);
    assert!(
        diags_split.is_empty(),
        "unexpected split diags: {diags_split:?}"
    );

    let in_while = apply_ui_edit(
        bare_root,
        UiEdit::WrapInWhile {
            node_id: "log-only".into(),
            condition_source: "(< idx 3)".into(),
            prev_var: Some("prev".into()),
            index_var: Some("idx".into()),
            max_iterations: None,
        },
    )
    .unwrap();
    let wf_while = assert_round_trip_idempotent(&in_while);
    assert!(in_while.contains(":id \"while-1\""), "{in_while}");
    let diags_while = check(&wf_while);
    assert!(
        diags_while.is_empty(),
        "unexpected while diags: {diags_while:?}"
    );

    // Nested branch arm with a colliding `:id "split-1"` else branch must materialize `:id "split-2"`
    let nested_arm = r#"(ns demo.nested-wrap
  (:require [runtara.core :as wf]))

(def config {:name "Nested Wrap" :durable true})

(defn run [data]
  (let [x (if (:ok data)
            ^{:id "log-a"} (wf/log :info "a")
            ^{:id "split-1"} (wf/delay 10))]
    x))"#;

    let arm_split = apply_ui_edit(
        nested_arm,
        UiEdit::WrapInSplit {
            node_id: "log-a".into(),
            collection_source: "[1 2]".into(),
            item_var: None,
            index_var: None,
        },
    )
    .unwrap();
    let wf_arm_split = assert_round_trip_idempotent(&arm_split);
    assert!(arm_split.contains(":id \"split-2\""), "{arm_split}");
    let diags_arm_split = check(&wf_arm_split);
    assert!(
        diags_arm_split.is_empty(),
        "unexpected arm split diags: {diags_arm_split:?}"
    );

    let arm_while = apply_ui_edit(
        nested_arm,
        UiEdit::WrapInWhile {
            node_id: "log-a".into(),
            condition_source: "(< idx 3)".into(),
            prev_var: Some("prev".into()),
            index_var: Some("idx".into()),
            max_iterations: None,
        },
    )
    .unwrap();
    let wf_arm_while = assert_round_trip_idempotent(&arm_while);
    assert!(arm_while.contains(":id \"while-1\""), "{arm_while}");
    let diags_arm_while = check(&wf_arm_while);
    assert!(
        diags_arm_while.is_empty(),
        "unexpected arm while diags: {diags_arm_while:?}"
    );
}

#[test]
fn ui_edits_unwrap_unbound_parallel_materializes_step_id() {
    // 1. Root unbound wf/parallel
    let root_par = r#"(ns test.par
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [a (future (wf/delay 50)) b (future (wf/delay 60))] {:a @a :b @b}))"#;

    let unwrapped_root = apply_ui_edit(
        root_par,
        UiEdit::UnwrapContainer {
            node_id: "parallel-1".into(),
            keep_slot: None,
        },
    )
    .unwrap();
    let wf_root = assert_round_trip_idempotent(&unwrapped_root);
    assert!(
        unwrapped_root.contains(":id \"delay-1\""),
        "{unwrapped_root}"
    );
    let diags_root = check(&wf_root);
    assert!(
        diags_root.is_empty(),
        "unexpected root unwrap diags: {diags_root:?}"
    );

    // 2. if-arm unbound wf/parallel
    let if_par = r#"(ns test.parif
  (:require [runtara.core :as wf]))

(defn run [data]
  (if (:ok data)
    (let [a (future (wf/delay 50)) b (future (wf/delay 60))] {:a @a :b @b})
    ^{:id "no"} (wf/log :info "no")))"#;

    let view_if = project_flow_graph(&parse_workflow(if_par).unwrap(), None);
    let par_in_if_id = view_if
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Parallel)
        .unwrap()
        .id
        .clone();

    let unwrapped_if = apply_ui_edit(
        if_par,
        UiEdit::UnwrapContainer {
            node_id: par_in_if_id,
            keep_slot: None,
        },
    )
    .unwrap();
    let wf_if = assert_round_trip_idempotent(&unwrapped_if);
    assert!(unwrapped_if.contains(":id \"delay-1\""), "{unwrapped_if}");
    let diags_if = check(&wf_if);
    assert!(
        diags_if.is_empty(),
        "unexpected if-arm unwrap diags: {diags_if:?}"
    );

    // 3. Multi-step `do` branch inside root wf/parallel
    let multi_step_par = r#"(ns test.parmulti
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [a (future (do ^{:id "begin"} (wf/log :info "start") (wf/delay 50))) b (future (wf/delay 60))] {:a @a :b @b}))"#;

    let unwrapped_multi = apply_ui_edit(
        multi_step_par,
        UiEdit::UnwrapContainer {
            node_id: "parallel-1".into(),
            keep_slot: Some("branch:a".into()),
        },
    )
    .unwrap();
    let wf_multi = assert_round_trip_idempotent(&unwrapped_multi);
    assert!(
        unwrapped_multi.contains(":id \"delay-1\""),
        "{unwrapped_multi}"
    );
    let diags_multi = check(&wf_multi);
    assert!(
        diags_multi.is_empty(),
        "unexpected multi-step unwrap diags: {diags_multi:?}"
    );

    // 4. let-bound wf/parallel keeps binding name cleanly without redundant :id
    let bound_par = r#"(ns test.parbound
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [res (let [a (future (wf/delay 50)) b (future (wf/delay 60))] {:a @a :b @b})]
    res))"#;

    let unwrapped_bound = apply_ui_edit(
        bound_par,
        UiEdit::UnwrapContainer {
            node_id: "res".into(),
            keep_slot: Some("branch:a".into()),
        },
    )
    .unwrap();
    let wf_bound = assert_round_trip_idempotent(&unwrapped_bound);
    assert!(
        !unwrapped_bound.contains(":id \"delay-1\""),
        "{unwrapped_bound}"
    );
    let diags_bound = check(&wf_bound);
    assert!(
        diags_bound.is_empty(),
        "unexpected bound unwrap diags: {diags_bound:?}"
    );
}

#[test]
fn ui_edits_upsert_helper_multi_expression_body_round_trips() {
    let src = r#"(ns test.helper-multi
  (:require [runtara.core :as wf]))

(defn- multi-fn
  [x]
  (+ x 1)
  (+ x 2))

(defn run [data]
  (let [v (multi-fn (:x data))]
    ^{:id "log-v"} (wf/log :info (str v))))"#;

    let edited = apply_ui_edit(
        src,
        UiEdit::UpsertHelper {
            name: "multi-fn".into(),
            previous_name: Some("multi-fn".into()),
            params: vec!["x".into()],
            body_source: "(+ x 1)\n  (+ x 2)".into(),
        },
    )
    .unwrap();
    let wf = assert_round_trip_idempotent(&edited);
    let diags = check(&wf);
    assert!(diags.is_empty(), "unexpected helper diags: {diags:?}");
    assert!(edited.contains("(+ x 1)"), "{edited}");
    assert!(edited.contains("(+ x 2)"), "{edited}");

    // Empty body must be rejected cleanly with L005
    let empty_err = apply_ui_edit(
        src,
        UiEdit::UpsertHelper {
            name: "multi-fn".into(),
            previous_name: Some("multi-fn".into()),
            params: vec!["x".into()],
            body_source: "   ; comment only\n".into(),
        },
    )
    .unwrap_err();
    assert_eq!(empty_err.code, "L005");

    // Effectful multi-expression helper body must be rejected with L030
    let effect_err = apply_ui_edit(
        src,
        UiEdit::UpsertHelper {
            name: "multi-fn".into(),
            previous_name: Some("multi-fn".into()),
            params: vec!["x".into()],
            body_source: "(+ x 1)\n(wf/delay 10)".into(),
        },
    )
    .unwrap_err();
    assert_eq!(effect_err.code, "L030");
}

#[test]
fn ui_edits_wrap_and_insert_inherited_containers_materialize_step_ids() {
    let assert_valid = |src: &str, ctx: &str| {
        let wf = assert_round_trip_idempotent(src);
        let diags = check(&wf);
        assert!(
            diags.is_empty(),
            "{ctx} produced diagnostics: {diags:?}\n{src}"
        );
    };

    // 1. WrapInTry / WrapInSplit / WrapInWhile on If inside `let`
    let let_if = r#"(ns t.letif (:require [runtara.core :as wf]))
(def config {:name "LetIf" :durable true})
(defn run [data]
  (let [x (if (:ok data)
            (wf/delay 50)
            42)]
    x))"#;

    let try_let_if = apply_ui_edit(
        let_if,
        UiEdit::WrapInTry {
            node_id: "x".into(),
            error_var: None,
            catch_cond_source: None,
            catch_handler_source: None,
            else_source: None,
        },
    )
    .unwrap();
    assert_valid(&try_let_if, "WrapInTry on let-bound If");

    let try_let_if_else = apply_ui_edit(
        let_if,
        UiEdit::WrapInTry {
            node_id: "x".into(),
            error_var: None,
            catch_cond_source: None,
            catch_handler_source: None,
            else_source: Some("(wf/delay 99)".into()),
        },
    )
    .unwrap();
    assert_valid(
        &try_let_if_else,
        "WrapInTry on let-bound If with checkpointed else",
    );

    let split_let_if = apply_ui_edit(
        let_if,
        UiEdit::WrapInSplit {
            node_id: "x".into(),
            collection_source: "[1 2]".into(),
            item_var: None,
            index_var: None,
        },
    )
    .unwrap();
    assert_valid(&split_let_if, "WrapInSplit on let-bound If");

    let while_let_if = apply_ui_edit(
        let_if,
        UiEdit::WrapInWhile {
            node_id: "x".into(),
            condition_source: "(< idx 3)".into(),
            prev_var: Some("prev".into()),
            index_var: Some("idx".into()),
            max_iterations: None,
        },
    )
    .unwrap();
    assert_valid(&while_let_if, "WrapInWhile on let-bound If");

    // 2. WrapInTry on Cond and Case inside `let`
    let let_cond = r#"(ns t.letcond (:require [runtara.core :as wf]))
(def config {:name "LetCond" :durable true})
(defn run [data]
  (let [x (cond
            (:ok data) (wf/delay 50)
            :else (wf/delay 60))]
    x))"#;
    let try_let_cond = apply_ui_edit(
        let_cond,
        UiEdit::WrapInTry {
            node_id: "x".into(),
            error_var: None,
            catch_cond_source: None,
            catch_handler_source: None,
            else_source: None,
        },
    )
    .unwrap();
    assert_valid(&try_let_cond, "WrapInTry on let-bound Cond");

    let let_case = r#"(ns t.letcase (:require [runtara.core :as wf]))
(def config {:name "LetCase" :durable true})
(defn run [data]
  (let [x (case (:kind data)
            "a" (wf/delay 50)
            42)]
    x))"#;
    let try_let_case = apply_ui_edit(
        let_case,
        UiEdit::WrapInTry {
            node_id: "x".into(),
            error_var: None,
            catch_cond_source: None,
            catch_handler_source: None,
            else_source: None,
        },
    )
    .unwrap();
    assert_valid(&try_let_case, "WrapInTry on let-bound Case");

    // 3. WrapInTry / WrapInSplit / WrapInWhile on If inside `wf/parallel`. The
    //    branch `a` is a step of its own; the canvas names the If inside it `if-2`.
    let par_if = r#"(ns t.parif (:require [runtara.core :as wf]))
(def config {:name "ParIf" :durable true})
(defn run [data]
  (let [a (future (if (:ok data) (wf/delay 50) 42)) b (future (wf/delay 60))] {:a @a :b @b}))"#;

    let par_try = apply_ui_edit(
        par_if,
        UiEdit::WrapInTry {
            node_id: "if-2".into(),
            error_var: None,
            catch_cond_source: None,
            catch_handler_source: None,
            else_source: None,
        },
    )
    .unwrap();
    assert_valid(&par_try, "WrapInTry on If inside a parallel block");

    let par_split = apply_ui_edit(
        par_if,
        UiEdit::WrapInSplit {
            node_id: "if-2".into(),
            collection_source: "[1 2]".into(),
            item_var: None,
            index_var: None,
        },
    )
    .unwrap();
    assert_valid(&par_split, "WrapInSplit on If inside a parallel block");

    let par_while = apply_ui_edit(
        par_if,
        UiEdit::WrapInWhile {
            node_id: "if-2".into(),
            condition_source: "(< idx 3)".into(),
            prev_var: Some("prev".into()),
            index_var: Some("idx".into()),
            max_iterations: None,
        },
    )
    .unwrap();
    assert_valid(&par_while, "WrapInWhile on If inside a parallel block");

    // 4. InsertAt AfterNode(merge:1) inside nested `let` body
    let nested_let = r#"(ns t.letnested (:require [runtara.core :as wf]))
(def config {:name "LetNested" :durable true})
(defn run [data]
  (let [x (let [y 1]
            (if (:ok data)
              (wf/delay 50)
              42))]
    x))"#;
    let after_merge = apply_ui_edit(
        nested_let,
        UiEdit::InsertAt {
            anchor: InsertAnchor::AfterNode {
                after_node_id: "merge:1".into(),
            },
            binding_name: Some("z".into()),
            expr_source: "(wf/delay 99)".into(),
            ensure_requires: vec![],
        },
    )
    .unwrap();
    assert_valid(
        &after_merge,
        "InsertAt AfterNode(merge:1) inside nested let body",
    );

    // 5. UpdateReturnExpr on inherited-name If tail inside `let`
    let ret_tail = r#"(ns t.rettail (:require [runtara.core :as wf]))
(def config {:name "RetTail" :durable true})
(defn run [data]
  (let [x (let [y 1]
            (if (:ok data)
              (wf/delay 50)
              42))]
    x))"#;
    let upd_ret = apply_ui_edit(
        ret_tail,
        UiEdit::UpdateReturnExpr {
            expr_source: Some("\"done\"".into()),
            return_spec: None,
        },
    )
    .unwrap();
    assert_valid(&upd_ret, "UpdateReturnExpr");

    let tail_if = r#"(ns t.tailif (:require [runtara.core :as wf]))
(def config {:name "TailIf" :durable true})
(defn run [data]
  (let [y 1]
    (if (:ok data)
      (wf/delay 50)
      42)))"#;
    let upd_tail_if = apply_ui_edit(
        tail_if,
        UiEdit::UpdateReturnExpr {
            expr_source: Some("\"done\"".into()),
            return_spec: None,
        },
    )
    .unwrap();
    assert_valid(&upd_tail_if, "UpdateReturnExpr on effectful If tail");
}

#[test]
fn ui_edits_wrap_in_parallel_avoids_branch_id_collisions() {
    let assert_valid = |src: &str, ctx: &str| {
        let wf = assert_round_trip_idempotent(src);
        let diags = check(&wf);
        assert!(
            diags.is_empty(),
            "{ctx} produced diagnostics: {diags:?}\n{src}"
        );
    };

    // 1. Leaf step when `secondary` already exists
    let par_col1 = r#"(ns t.parcol1 (:require [runtara.core :as wf]))
(def config {:name "ParCol1" :durable true})
(defn run [data]
  (let [secondary (wf/delay 10)
        x (wf/delay 50)]
    x))"#;
    let res1 = apply_ui_edit(
        par_col1,
        UiEdit::WrapInParallel {
            node_id: "x".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some("(wf/delay 50)".into()),
        },
    )
    .unwrap();
    assert_valid(&res1, "WrapInParallel leaf when secondary exists");
    assert!(res1.contains(":id \"secondary-2\""), "{res1}");

    // 2. If container when `main` already exists (both bound and unbound)
    let par_col2 = r#"(ns t.parcol2 (:require [runtara.core :as wf]))
(def config {:name "ParCol2" :durable true})
(defn run [data]
  (let [main (wf/delay 10)
        x (if (:ok data) (wf/delay 50) 42)]
    x))"#;
    let res2 = apply_ui_edit(
        par_col2,
        UiEdit::WrapInParallel {
            node_id: "x".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some("(wf/delay 50)".into()),
        },
    )
    .unwrap();
    assert_valid(&res2, "WrapInParallel bound If when main exists");

    let par_col3 = r#"(ns t.parcol3 (:require [runtara.core :as wf]))
(def config {:name "ParCol3" :durable true})
(defn run [data]
  (let [main (wf/delay 10)]
    (if (:ok data) (wf/delay 50) 42)))"#;
    let res3 = apply_ui_edit(
        par_col3,
        UiEdit::WrapInParallel {
            node_id: "if-1".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some("(wf/delay 50)".into()),
        },
    )
    .unwrap();
    assert_valid(&res3, "WrapInParallel unbound If when main exists");

    // 3. Wrapping step named `secondary` with branchName="main", secondBranchName="secondary"
    let wrap_sec = r#"(ns t.wrapsec (:require [runtara.core :as wf]))
(def config {:name "WrapSec" :durable true})
(defn run [data]
  (let [secondary (wf/delay 50)]
    secondary))"#;
    let res4 = apply_ui_edit(
        wrap_sec,
        UiEdit::WrapInParallel {
            node_id: "secondary".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some("(wf/delay 50)".into()),
        },
    )
    .unwrap();
    assert_valid(&res4, "WrapInParallel on secondary step itself");
}

#[test]
fn ui_edits_wrap_in_if_and_try_materialize_else_and_catch_ids() {
    let assert_valid = |src: &str, ctx: &str| {
        let wf = assert_round_trip_idempotent(src);
        let diags = check(&wf);
        assert!(
            diags.is_empty(),
            "{ctx} produced diagnostics: {diags:?}\n{src}"
        );
    };

    // Finding 1a: WrapInIf on let-bound step with checkpointed elseSource
    let let_delay = r#"(ns t.wrapif (:require [runtara.core :as wf]))
(def config {:name "WrapIf" :durable true})
(defn run [data]
  (let [x (wf/delay 50)]
    x))"#;
    let if_let = apply_ui_edit(
        let_delay,
        UiEdit::WrapInIf {
            node_id: "x".into(),
            cond_source: "(:ok data)".into(),
            else_source: Some("(wf/delay 60)".into()),
        },
    )
    .unwrap();
    assert_valid(&if_let, "WrapInIf let-bound with checkpointed else");

    // Finding 1b: WrapInIf inside Try.body (binding_name == None) with checkpointed elseSource
    let try_body_step = r#"(ns t.wrapiftry (:require [runtara.core :as wf]))
(def config {:name "WrapIfTry" :durable true})
(defn run [data]
  (try
    (fn [] ^{:id "d1"} (wf/delay 50))
    (fn [err] nil)))"#;
    let if_try = apply_ui_edit(
        try_body_step,
        UiEdit::WrapInIf {
            node_id: "d1".into(),
            cond_source: "(:ok data)".into(),
            else_source: Some("(wf/delay 60)".into()),
        },
    )
    .unwrap();
    assert_valid(&if_try, "WrapInIf in Try.body with checkpointed else");

    // Finding 2a: WrapInTry with BOTH catchHandlerSource and elseSource checkpointed
    let try_both = apply_ui_edit(
        let_delay,
        UiEdit::WrapInTry {
            node_id: "x".into(),
            error_var: None,
            catch_cond_source: Some("true".into()),
            catch_handler_source: Some("(wf/delay 77)".into()),
            else_source: Some("(wf/delay 99)".into()),
        },
    )
    .unwrap();
    assert_valid(
        &try_both,
        "WrapInTry with both catchHandler and else checkpointed",
    );

    // Finding 2b: WrapInTry inside Try.body (binding_name == None) with checkpointed elseSource
    let try_unbound = apply_ui_edit(
        try_body_step,
        UiEdit::WrapInTry {
            node_id: "d1".into(),
            error_var: None,
            catch_cond_source: None,
            catch_handler_source: None,
            else_source: Some("(wf/delay 60)".into()),
        },
    )
    .unwrap();
    assert_valid(&try_unbound, "WrapInTry in Try.body with checkpointed else");

    // Finding 2c: WrapInTry when binding_name collides with an earlier explicit :id
    let colliding_let = r#"(ns t.wraptrycol (:require [runtara.core :as wf]))
(def config {:name "WrapTryCol" :durable true})
(defn run [data]
  (let [y ^{:id "x"} (wf/delay 10)
        x ^{:id "x-2"} (wf/delay 20)]
    x))"#;
    let try_col = apply_ui_edit(
        colliding_let,
        UiEdit::WrapInTry {
            node_id: "x-2".into(),
            error_var: None,
            catch_cond_source: None,
            catch_handler_source: None,
            else_source: Some("(wf/delay 99)".into()),
        },
    )
    .unwrap();
    assert_valid(
        &try_col,
        "WrapInTry when binding_name collides with earlier :id",
    );

    // Audit check: WrapInSplit & WrapInWhile when binding_name collides with earlier :id
    let split_col = apply_ui_edit(
        colliding_let,
        UiEdit::WrapInSplit {
            node_id: "x-2".into(),
            collection_source: "[1 2]".into(),
            item_var: None,
            index_var: None,
        },
    )
    .unwrap();
    assert_valid(
        &split_col,
        "WrapInSplit when binding_name collides with earlier :id",
    );

    let while_col = apply_ui_edit(
        colliding_let,
        UiEdit::WrapInWhile {
            node_id: "x-2".into(),
            condition_source: "(< idx 3)".into(),
            prev_var: None,
            index_var: Some("idx".into()),
            max_iterations: None,
        },
    )
    .unwrap();
    assert_valid(
        &while_col,
        "WrapInWhile when binding_name collides with earlier :id",
    );
}

#[test]
fn ui_edits_add_arms_and_parallel_branches_avoid_l032_and_e152() {
    // A branch an edit adds is no error: that nothing reads it yet is a warning (W098).
    let assert_valid = |src: &str, ctx: &str| {
        let wf = assert_round_trip_idempotent(src);
        let errors: Vec<_> = check(&wf)
            .into_iter()
            .filter(|d| d.severity == runtara_lisp::DiagnosticSeverity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "{ctx} produced errors: {errors:?}\n{src}"
        );
    };

    // 1. AddCondArm on let-bound Cond with existing checkpointed arm + inside Try.body
    let let_cond = r#"(ns t.addcond (:require [runtara.core :as wf]))
(def config {:name "AddCond" :durable true})
(defn run [data]
  (let [x (cond
            (:a data) (wf/delay 10)
            :else 0)]
    x))"#;
    let cond_added = apply_ui_edit(
        let_cond,
        UiEdit::AddCondArm {
            node_id: "x".into(),
            test_source: Some("(:b data)".into()),
            body_source: Some("(wf/delay 20)".into()),
        },
    )
    .unwrap();
    assert_valid(
        &cond_added,
        "AddCondArm on let-bound Cond with existing checkpointed arm",
    );

    let try_cond = r#"(ns t.trycond (:require [runtara.core :as wf]))
(def config {:name "TryCond" :durable true})
(defn run [data]
  (try
    (fn [] (cond (:a data) ^{:id "d1"} (wf/delay 10) :else 0))
    (fn [err] nil)))"#;
    let try_cond_added = apply_ui_edit(
        try_cond,
        UiEdit::AddCondArm {
            node_id: "cond-2".into(),
            test_source: Some("(:b data)".into()),
            body_source: Some("(wf/delay 20)".into()),
        },
    )
    .unwrap();
    assert_valid(&try_cond_added, "AddCondArm in Try.body (None binding)");

    // 2. AddCaseArm on let-bound Case with existing checkpointed arm + inside Try.body
    let let_case = r#"(ns t.addcase (:require [runtara.core :as wf]))
(def config {:name "AddCase" :durable true})
(defn run [data]
  (let [x (case (:k data)
            "a" (wf/delay 10)
            0)]
    x))"#;
    let case_added = apply_ui_edit(
        let_case,
        UiEdit::AddCaseArm {
            node_id: "x".into(),
            match_value: Some(json!("b")),
            body_source: Some("(wf/delay 20)".into()),
        },
    )
    .unwrap();
    assert_valid(
        &case_added,
        "AddCaseArm on let-bound Case with existing checkpointed arm",
    );

    let try_case = r#"(ns t.trycase (:require [runtara.core :as wf]))
(def config {:name "TryCase" :durable true})
(defn run [data]
  (try
    (fn [] (case (:k data) "a" ^{:id "d1"} (wf/delay 10) 0))
    (fn [err] nil)))"#;
    let try_case_added = apply_ui_edit(
        try_case,
        UiEdit::AddCaseArm {
            node_id: "case-2".into(),
            match_value: Some(json!("b")),
            body_source: Some("(wf/delay 20)".into()),
        },
    )
    .unwrap();
    assert_valid(&try_case_added, "AddCaseArm in Try.body (None binding)");

    // 3. AddTryCatchArm on let-bound Try with existing checkpointed else + inside Try.body
    let let_try = r#"(ns t.addtry (:require [runtara.core :as wf]))
(def config {:name "AddTry" :durable true})
(defn run [data]
  (let [x (try
            (fn [] ^{:id "d1"} (wf/delay 10))
            (fn [err] (wf/delay 5)))]
    x))"#;
    let try_arm_added = apply_ui_edit(
        let_try,
        UiEdit::AddTryCatchArm {
            node_id: "x".into(),
            cond_source: Some("true".into()),
            handler_source: Some("(wf/delay 20)".into()),
        },
    )
    .unwrap();
    assert_valid(&try_arm_added, "AddTryCatchArm on let-bound Try");

    let nested_try = r#"(ns t.nestedtry (:require [runtara.core :as wf]))
(def config {:name "NestedTry" :durable true})
(defn run [data]
  (try
    (fn []
      (try
        (fn [] ^{:id "d1"} (wf/delay 10))
        (fn [err] ^{:id "d2"} (wf/delay 5))))
    (fn [err] nil)))"#;
    let nested_try_added = apply_ui_edit(
        nested_try,
        UiEdit::AddTryCatchArm {
            node_id: "try-2".into(),
            cond_source: Some("true".into()),
            handler_source: Some("(wf/delay 20)".into()),
        },
    )
    .unwrap();
    assert_valid(
        &nested_try_added,
        "AddTryCatchArm in Try.body (None binding)",
    );

    // 4. AddParallelBranch & UpdateControlExpr Parallel branch rename collision avoidance
    let par_src = r#"(ns t.addpar (:require [runtara.core :as wf]))
(def config {:name "AddPar" :durable true})
(defn run [data]
  (let [c (wf/delay 5)
        b (wf/delay 6)
        a (future (wf/delay 10))
        d (future (wf/delay 20))]
    [c b @a @d]))"#;
    let par_added = apply_ui_edit(
        par_src,
        UiEdit::AddParallelBranch {
            node_id: "parallel-1".into(),
            branch_name: "c".into(),
            expr_source: Some("(wf/delay 30)".into()),
        },
    )
    .unwrap_err();
    // `c` is bound already: a future named `c` would shadow it.
    assert_eq!(par_added.code, "L012", "{par_added}");
    let par_added = apply_ui_edit(
        par_src,
        UiEdit::AddParallelBranch {
            node_id: "parallel-1".into(),
            branch_name: "e".into(),
            expr_source: Some("(wf/delay 30)".into()),
        },
    )
    .unwrap();
    assert_valid(&par_added, "AddParallelBranch with colliding branchName");

    let par_renamed = apply_ui_edit(
        par_src,
        UiEdit::UpdateControlExpr {
            node_id: "parallel-1".into(),
            cond_expr: None,
            condition_spec: None,
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            arm_condition_specs: None,
            error_var: None,
            catch_conds: None,
            branch_names: Some(vec!["b".into(), "d".into()]),
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            dont_stop_on_failed: None,
            prev_var: None,
            condition_expr: None,
            max_iterations: None,
            id: None,
            name: None,
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            remove_arm_index: None,
            remove_else: None,
        },
    )
    .unwrap_err();
    // A future's name is what `@` reads it by: it is renamed in the source.
    assert!(
        par_renamed.message.contains("rename it in the source"),
        "{par_renamed}"
    );
}

#[test]
fn ui_edits_insert_at_and_update_binding_materialize_wildcard_destructured_and_colliding_ids() {
    let assert_valid = |src: &str, ctx: &str| {
        let wf = assert_round_trip_idempotent(src);
        let diags = check(&wf);
        assert!(
            diags.is_empty(),
            "{ctx} produced diagnostics: {diags:?}\n{src}"
        );
    };

    let base = r#"(ns t.insupd (:require [runtara.core :as wf]))
(def config {:name "InsUpd" :durable true})
(defn run [data]
  (let [a (wf/delay 10)
        b (wf/delay 20)
        t (try
            (fn [] ^{:id "d1"} (wf/delay 30))
            (fn [err] nil))
        pa (future (wf/delay 40))
        pb (future 1)]
    [a t @pa @pb]))"#;

    // 1. InsertAt WorkflowStart with bindingName = None & destructured pattern
    let ins_start_wild = apply_ui_edit(
        base,
        UiEdit::InsertAt {
            anchor: InsertAnchor::WorkflowStart,
            binding_name: None,
            expr_source: "(wf/delay 50)".into(),
            ensure_requires: vec![],
        },
    )
    .unwrap();
    assert_valid(&ins_start_wild, "InsertAt WorkflowStart wildcard");

    let ins_start_destr = apply_ui_edit(
        base,
        UiEdit::InsertAt {
            anchor: InsertAnchor::WorkflowStart,
            binding_name: Some("{:keys [k]}".into()),
            expr_source: "(wf/delay 50)".into(),
            ensure_requires: vec![],
        },
    )
    .unwrap();
    assert_valid(&ins_start_destr, "InsertAt WorkflowStart destructured");

    // 2. InsertAt AfterNode with colliding bindingName
    let ins_after_col = apply_ui_edit(
        base,
        UiEdit::InsertAt {
            anchor: InsertAnchor::AfterNode {
                after_node_id: "b".into(),
            },
            binding_name: Some("a".into()),
            expr_source: "(wf/delay 50)".into(),
            ensure_requires: vec![],
        },
    )
    .unwrap();
    assert_valid(&ins_after_col, "InsertAt AfterNode colliding bindingName");

    // 3. InsertAt IntoSlot (try:body and parallel:branch:pa) with bindingName = None
    let ins_slot_try = apply_ui_edit(
        base,
        UiEdit::InsertAt {
            anchor: InsertAnchor::IntoSlot {
                container_node_id: "t".into(),
                slot: "body".into(),
            },
            binding_name: None,
            expr_source: "(wf/delay 50)".into(),
            ensure_requires: vec![],
        },
    )
    .unwrap();
    assert_valid(&ins_slot_try, "InsertAt IntoSlot try/body wildcard");

    let ins_slot_par = apply_ui_edit(
        base,
        UiEdit::InsertAt {
            anchor: InsertAnchor::IntoSlot {
                container_node_id: "parallel-1".into(),
                slot: "branch:pa".into(),
            },
            binding_name: None,
            expr_source: "(wf/delay 50)".into(),
            ensure_requires: vec![],
        },
    )
    .unwrap();
    assert_valid(&ins_slot_par, "InsertAt IntoSlot parallel branch wildcard");

    // 4. UpdateBindingExpr switching pattern to "_", "{:keys [k]}", or colliding name "a"
    let upd_wild = apply_ui_edit(
        base,
        UiEdit::UpdateBindingExpr {
            node_id: "b".into(),
            pattern: Some("_".into()),
            expr_source: None,
        },
    )
    .unwrap();
    assert_valid(&upd_wild, "UpdateBindingExpr pattern to _");

    let upd_destr = apply_ui_edit(
        base,
        UiEdit::UpdateBindingExpr {
            node_id: "b".into(),
            pattern: Some("{:keys [k]}".into()),
            expr_source: None,
        },
    )
    .unwrap();
    assert_valid(&upd_destr, "UpdateBindingExpr pattern to {:keys [k]}");

    let upd_col = apply_ui_edit(
        base,
        UiEdit::UpdateBindingExpr {
            node_id: "b".into(),
            pattern: Some("a".into()),
            expr_source: None,
        },
    )
    .unwrap();
    assert_valid(&upd_col, "UpdateBindingExpr pattern to colliding name");

    // 5. UpdateBindingExpr changing exprSource on existing destructured binding to (wf/delay 50)
    let destr_base = r#"(ns t.destr (:require [runtara.core :as wf]))
(def config {:name "Destr" :durable true})
(defn run [data]
  (let [{:keys [k]} data]
    k))"#;
    let upd_destr_expr = apply_ui_edit(
        destr_base,
        UiEdit::UpdateBindingExpr {
            node_id: "bind-1".into(),
            pattern: None,
            expr_source: Some("(wf/delay 50)".into()),
        },
    )
    .unwrap();
    assert_valid(
        &upd_destr_expr,
        "UpdateBindingExpr exprSource on destructured binding",
    );

    // 6. Audit checks: MoveBinding Do tail, UpdateStepConfig breakpoint promotion, UpdateReturnExpr checkpointed
    let do_src = r#"(ns t.domove (:require [runtara.core :as wf]))
(def config {:name "DoMove" :durable true})
(defn run [data]
  (let [x (do
            ^{:id "d1"} (wf/delay 10)
            (wf/delay 20))]
    x))"#;
    let do_moved = apply_ui_edit(
        do_src,
        UiEdit::MoveBinding {
            node_id: "x".into(),
            direction: MoveDirection::Up,
        },
    )
    .unwrap();
    assert_valid(&do_moved, "MoveBinding Do tail upward");

    let log_src = r#"(ns t.logbp (:require [runtara.core :as wf]))
(def config {:name "LogBp" :durable true})
(defn run [data]
  (let [_ (wf/log :info "hi")]
    42))"#;
    let log_bp = apply_ui_edit(
        log_src,
        UiEdit::UpdateStepConfig {
            node_id: "log".into(),
            id: None,
            name: None,
            breakpoint: Some(true),
            durable: None,
            timeout_ms: None,
            max_retries: None,
            retry_delay_ms: None,
            duration_ms: None,
            log_level: None,
            message: None,
            context: None,
            error_category: None,
            error_code: None,
            error_severity: None,
            state_values: None,
            instance_ids: None,
            wait_mode: None,
            deadline_ms: None,
            wait_message: None,
            wait_assignee: None,
            response_schema: None,
            action_key: None,
            action_correlation: None,
            action_context: None,
            on_wait_signal_var: None,
            include_meta: None,
            parallelism: None,
            dont_stop_on_failed: None,
            max_iterations: None,
        },
    )
    .unwrap();
    assert_valid(
        &log_bp,
        "UpdateStepConfig breakpoint=true on wildcard wf/log",
    );

    let upd_ret_ckpt = apply_ui_edit(
        log_src,
        UiEdit::UpdateReturnExpr {
            expr_source: Some("(wf/delay 75)".into()),
            return_spec: None,
        },
    )
    .unwrap();
    assert_valid(
        &upd_ret_ckpt,
        "UpdateReturnExpr with un-ID'd checkpointed tail",
    );
}

#[test]
fn ui_edits_wrap_in_parallel_materializes_complex_second_branch_sources() {
    let assert_valid = |src: &str, ctx: &str| {
        let wf = assert_round_trip_idempotent(src);
        let diags = check(&wf);
        assert!(
            diags.is_empty(),
            "{ctx} produced diagnostics: {diags:?}\n{src}"
        );
    };

    let let_src = r#"(ns t.parcomplex1 (:require [runtara.core :as wf]))
(def config {:name "ParComplex1" :durable true})
(defn run [data]
  (let [x (wf/delay 50)]
    x))"#;

    let bare_src = r#"(ns t.parcomplex2 (:require [runtara.core :as wf]))
(def config {:name "ParComplex2" :durable true})
(defn run [data]
  ^{:id "d1"} (wf/delay 50))"#;

    let try_src = r#"(ns t.parcomplex3 (:require [runtara.core :as wf]))
(def config {:name "ParComplex3" :durable true})
(defn run [data]
  (try
    (fn [] ^{:id "d1"} (wf/delay 50))
    (fn [err] nil)))"#;

    // 1. If with two checkpointed branches in secondBranchSource
    let if_let = apply_ui_edit(
        let_src,
        UiEdit::WrapInParallel {
            node_id: "x".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some("(if (:ok data) (wf/delay 10) (wf/delay 20))".into()),
        },
    )
    .unwrap();
    assert_valid(
        &if_let,
        "WrapInParallel let-bound with If secondBranchSource",
    );

    let if_bare = apply_ui_edit(
        bare_src,
        UiEdit::WrapInParallel {
            node_id: "d1".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some("(if (:ok data) (wf/delay 10) (wf/delay 20))".into()),
        },
    )
    .unwrap();
    assert_valid(&if_bare, "WrapInParallel bare with If secondBranchSource");

    // 2. Do with non-last checkpointed step in secondBranchSource
    let do_let = apply_ui_edit(
        let_src,
        UiEdit::WrapInParallel {
            node_id: "x".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some("(do (wf/delay 10) (wf/delay 20))".into()),
        },
    )
    .unwrap();
    assert_valid(
        &do_let,
        "WrapInParallel let-bound with Do secondBranchSource",
    );

    let do_try = apply_ui_edit(
        try_src,
        UiEdit::WrapInParallel {
            node_id: "d1".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some("(do (wf/delay 10) (wf/delay 20))".into()),
        },
    )
    .unwrap();
    assert_valid(
        &do_try,
        "WrapInParallel Try.body with Do secondBranchSource",
    );

    // 3. Try with un-ID'd body step in secondBranchSource
    let try_b2 = apply_ui_edit(
        let_src,
        UiEdit::WrapInParallel {
            node_id: "x".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some("(try (fn [] (wf/delay 10)) (fn [err] nil))".into()),
        },
    )
    .unwrap();
    assert_valid(&try_b2, "WrapInParallel with Try secondBranchSource");

    // 4. WaitForSignal :on-wait in secondBranchSource
    let wfs_b2 = apply_ui_edit(
        let_src,
        UiEdit::WrapInParallel {
            node_id: "x".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some(
                "^{:on-wait (fn [sig] (wf/delay 10))} (wf/wait-for-signal {})".into(),
            ),
        },
    )
    .unwrap();
    assert_valid(
        &wfs_b2,
        "WrapInParallel with WaitForSignal :on-wait secondBranchSource",
    );

    // 5. Explicit :id in secondBranchSource colliding with original binding_name
    let col_b2 = apply_ui_edit(
        let_src,
        UiEdit::WrapInParallel {
            node_id: "x".into(),
            branch_name: Some("main".into()),
            second_branch_name: Some("secondary".into()),
            second_branch_source: Some("^{:id \"x\"} (wf/delay 10)".into()),
        },
    )
    .unwrap();
    assert_valid(
        &col_b2,
        "WrapInParallel when secondBranchSource explicit :id collides with original binding",
    );
}

#[test]
fn ui_edits_clearing_step_id_or_toggling_breakpoint_with_null_id_preserves_valid_checkpoints() {
    let assert_valid = |src: &str, ctx: &str| {
        let wf = assert_round_trip_idempotent(src);
        let diags = check(&wf);
        assert!(
            diags.is_empty(),
            "{ctx} produced diagnostics: {diags:?}\n{src}"
        );
    };

    // 1. UpdateStepConfig: id: null + breakpoint: true on Log & Error in Try.body, let [_ ...], IfThen
    let log_try_src = r#"(ns t.logtry (:require [runtara.core :as wf]))
(def config {:name "LogTry" :durable true})
(defn run [data]
  (try
    (fn [] (wf/log :info "hi"))
    (fn [err] nil)))"#;
    let log_try_bp: UiEdit = serde_json::from_value(json!({
        "op": "updateStepConfig",
        "nodeId": "log",
        "id": null,
        "breakpoint": true
    }))
    .unwrap();
    let res_log_try = apply_ui_edit(log_try_src, log_try_bp).unwrap();
    assert_valid(
        &res_log_try,
        "UpdateStepConfig id:null + breakpoint:true on Log in Try.body",
    );

    let err_try_src = r#"(ns t.errtry (:require [runtara.core :as wf]))
(def config {:name "ErrTry" :durable true})
(defn run [data]
  (try
    (fn []
      (let [stop (fail {:category :permanent :code "E1" :message "boom"})]
        stop))
    (fn [err] nil)))"#;
    let err_try_bp: UiEdit = serde_json::from_value(json!({
        "op": "updateStepConfig",
        "nodeId": "stop",
        "id": null,
        "breakpoint": true
    }))
    .unwrap();
    let res_err_try = apply_ui_edit(err_try_src, err_try_bp).unwrap();
    assert_valid(
        &res_err_try,
        "UpdateStepConfig id:null + breakpoint:true on Error in Try.body",
    );

    let log_wild_src = r#"(ns t.logwild (:require [runtara.core :as wf]))
(def config {:name "LogWild" :durable true})
(defn run [data]
  (let [_ (wf/log :info "hi")]
    42))"#;
    let log_wild_bp: UiEdit = serde_json::from_value(json!({
        "op": "updateStepConfig",
        "nodeId": "log",
        "id": null,
        "breakpoint": true
    }))
    .unwrap();
    let res_log_wild = apply_ui_edit(log_wild_src, log_wild_bp).unwrap();
    assert_valid(
        &res_log_wild,
        "UpdateStepConfig id:null + breakpoint:true on Log in let [_ ...]",
    );

    let log_if_src = r#"(ns t.logif (:require [runtara.core :as wf]))
(def config {:name "LogIf" :durable true})
(defn run [data]
  (let [x (if (:ok data) (wf/log :info "hi") (wf/delay 50))]
    x))"#;
    let log_if_bp: UiEdit = serde_json::from_value(json!({
        "op": "updateStepConfig",
        "nodeId": "log",
        "id": null,
        "breakpoint": true
    }))
    .unwrap();
    let res_log_if = apply_ui_edit(log_if_src, log_if_bp).unwrap();
    assert_valid(
        &res_log_if,
        "UpdateStepConfig id:null + breakpoint:true on Log in colliding IfThen",
    );

    // 2. UpdateStepConfig: id: null on Delay in Try.body, Do non-last, IfThen, and WaitForSignal :on-wait
    let delay_try_src = r#"(ns t.deltry (:require [runtara.core :as wf]))
(def config {:name "DelTry" :durable true})
(defn run [data]
  (try
    (fn [] ^{:id "d1"} (wf/delay 10))
    (fn [err] nil)))"#;
    let clear_d1: UiEdit = serde_json::from_value(json!({
        "op": "updateStepConfig",
        "nodeId": "d1",
        "id": null
    }))
    .unwrap();
    assert_valid(
        &apply_ui_edit(delay_try_src, clear_d1.clone()).unwrap(),
        "UpdateStepConfig id:null on Delay in Try.body",
    );

    let delay_do_src = r#"(ns t.deldo (:require [runtara.core :as wf]))
(def config {:name "DelDo" :durable true})
(defn run [data]
  (let [x (do ^{:id "d1"} (wf/delay 10) (wf/delay 20))]
    x))"#;
    assert_valid(
        &apply_ui_edit(delay_do_src, clear_d1.clone()).unwrap(),
        "UpdateStepConfig id:null on Delay in Do non-last",
    );

    let delay_if_src = r#"(ns t.delif (:require [runtara.core :as wf]))
(def config {:name "DelIf" :durable true})
(defn run [data]
  (let [x (if (:ok data) ^{:id "d1"} (wf/delay 10) (wf/delay 20))]
    x))"#;
    assert_valid(
        &apply_ui_edit(delay_if_src, clear_d1.clone()).unwrap(),
        "UpdateStepConfig id:null on Delay in colliding IfThen",
    );

    // Non-colliding let-bound Delay with explicit :id clears cleanly without redundant :id
    let delay_clean_src = r#"(ns t.delclean (:require [runtara.core :as wf]))
(def config {:name "DelClean" :durable true})
(defn run [data]
  (let [x ^{:id "d1"} (wf/delay 10)]
    x))"#;
    let res_clean = apply_ui_edit(delay_clean_src, clear_d1).unwrap();
    assert_valid(
        &res_clean,
        "UpdateStepConfig id:null on non-colliding let-bound Delay",
    );
    assert!(
        !res_clean.contains(":id"),
        "unexpected redundant :id in:\n{res_clean}"
    );

    // WaitForSignal with :on-wait child holding "wait-signal-1" must avoid colliding on clear
    let wfs_on_wait_src = r#"(ns t.wfsonwait (:require [runtara.core :as wf]))
(def config {:name "WfsOnWait" :durable true})
(defn run [data]
  (try
    (fn []
      ^{:id "w1"
                           :on-wait (fn [sig] ^{:id "wait-signal-1"} (wf/delay 10))} (wf/wait-for-signal {}))
    (fn [err] nil)))"#;
    let clear_w1: UiEdit = serde_json::from_value(json!({
        "op": "updateStepConfig",
        "nodeId": "w1",
        "id": null
    }))
    .unwrap();
    assert_valid(
        &apply_ui_edit(wfs_on_wait_src, clear_w1).unwrap(),
        "UpdateStepConfig id:null on WaitForSignal avoids colliding with :on-wait child",
    );

    // Explicit duplicate :id is preserved so validator catches intentional conflict
    let dup_src = r#"(ns t.dup (:require [runtara.core :as wf]))
(def config {:name "Dup" :durable true})
(defn run [data]
  (let [a (wf/delay 10)
        b (wf/delay 20)]
    [a b]))"#;
    let set_dup: UiEdit = serde_json::from_value(json!({
        "op": "updateStepConfig",
        "nodeId": "b",
        "id": "a"
    }))
    .unwrap();
    let res_dup = apply_ui_edit(dup_src, set_dup).unwrap();
    let wf_dup = parse_workflow(&res_dup).unwrap();
    let dup_diags = check(&wf_dup);
    assert!(
        dup_diags.iter().any(|d| d.code == "E152"),
        "expected explicit duplicate id to preserve E152: {dup_diags:?}"
    );

    // 3. UpdateAgentStep: id: null in Try.body and colliding IfThen
    let agent_try_src = r#"(ns t.agtry (:require [runtara.core :as wf] [http :as http]))
(def config {:name "AgTry" :durable true})
(defn run [data]
  (try
    (fn [] ^{:id "h1"} (http/http-request {:url "https://example.com"}))
    (fn [err] nil)))"#;
    let clear_h1_agent: UiEdit = serde_json::from_value(json!({
        "op": "updateAgentStep",
        "nodeId": "h1",
        "id": null
    }))
    .unwrap();
    assert_valid(
        &apply_ui_edit(agent_try_src, clear_h1_agent.clone()).unwrap(),
        "UpdateAgentStep id:null in Try.body",
    );

    let agent_if_src = r#"(ns t.agif (:require [runtara.core :as wf] [http :as http]))
(def config {:name "AgIf" :durable true})
(defn run [data]
  (let [x (if (:ok data)
            ^{:id "h1"} (http/http-request {:url "https://example.com"})
            (wf/delay 20))]
    x))"#;
    assert_valid(
        &apply_ui_edit(agent_if_src, clear_h1_agent).unwrap(),
        "UpdateAgentStep id:null in colliding IfThen",
    );

    // 4. UpdateEmbedStep: id: null in Try.body
    let emb_try_src = r#"(ns t.embtry (:require [runtara.core :as wf] [workflow.child-a :as child-a]))
(def config {:name "EmbTry" :durable true})
(defn run [data]
  (try
    (fn [] ^{:id "em1"} (child-a/run {:v 1}))
    (fn [err] nil)))"#;
    let clear_em1: UiEdit = serde_json::from_value(json!({
        "op": "updateEmbedStep",
        "nodeId": "em1",
        "id": null
    }))
    .unwrap();
    assert_valid(
        &apply_ui_edit(emb_try_src, clear_em1).unwrap(),
        "UpdateEmbedStep id:null in Try.body",
    );

    // 5. UpdateControlExpr: Split and While id: null in Try.body and colliding IfThen
    let split_try_src = r#"(ns t.sptry (:require [runtara.core :as wf]))
(def config {:name "SpTry" :durable true})
(defn run [data]
  (try
    (fn [] ^{:id "sp1"} (mapv (fn [item] (wf/log :info (str item))) [1 2]))
    (fn [err] nil)))"#;
    let clear_sp1: UiEdit = serde_json::from_value(json!({
        "op": "updateControlExpr",
        "nodeId": "sp1",
        "id": null
    }))
    .unwrap();
    assert_valid(
        &apply_ui_edit(split_try_src, clear_sp1.clone()).unwrap(),
        "UpdateControlExpr Split id:null in Try.body",
    );

    let split_if_src = r#"(ns t.spif (:require [runtara.core :as wf]))
(def config {:name "SpIf" :durable true})
(defn run [data]
  (let [x (if (:ok data)
            ^{:id "sp1"} (mapv (fn [item] (wf/log :info (str item))) [1 2])
            (wf/delay 20))]
    x))"#;
    assert_valid(
        &apply_ui_edit(split_if_src, clear_sp1).unwrap(),
        "UpdateControlExpr Split id:null in colliding IfThen",
    );

    let while_try_src = r#"(ns t.whtry (:require [runtara.core :as wf]))
(def config {:name "WhTry" :durable true})
(defn run [data]
  (try
    (fn [] ^{:id "wh1"} (loop [p nil i 0] (if (and (< i 10) (< i 1)) (recur (wf/log :info "tick") (inc i)) p)))
    (fn [err] nil)))"#;
    let clear_wh1: UiEdit = serde_json::from_value(json!({
        "op": "updateControlExpr",
        "nodeId": "wh1",
        "id": null
    }))
    .unwrap();
    assert_valid(
        &apply_ui_edit(while_try_src, clear_wh1.clone()).unwrap(),
        "UpdateControlExpr While id:null in Try.body",
    );

    let while_if_src = r#"(ns t.whif (:require [runtara.core :as wf]))
(def config {:name "WhIf" :durable true})
(defn run [data]
  (let [x (if (:ok data)
            ^{:id "wh1"} (loop [p nil i 0] (if (and (< i 10) (< i 1)) (recur (wf/log :info "tick") (inc i)) p))
            (wf/delay 20))]
    x))"#;
    assert_valid(
        &apply_ui_edit(while_if_src, clear_wh1).unwrap(),
        "UpdateControlExpr While id:null in colliding IfThen",
    );
}

#[test]
fn sugar_inserted_by_a_ui_edit_prints_as_written() {
    let src = r#"(ns workflow.edit
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [items (:items data)]
    {:items items}))"#;
    let out = apply_ui_edit(
        src,
        UiEdit::InsertAt {
            anchor: InsertAnchor::WorkflowStart,
            binding_name: Some("names".into()),
            expr_source: "(->> (:items data) (map :name) (remove nil?))".into(),
            ensure_requires: vec![],
        },
    )
    .expect("edit applies");
    assert!(
        out.contains("names (->> (:items data) (map :name) (remove nil?))"),
        "{out}"
    );
    assert_round_trip_idempotent(&out);
}

fn edit(src: &str, edit: serde_json::Value) -> Result<String, Diagnostic> {
    let edit: UiEdit =
        serde_json::from_value(edit.clone()).unwrap_or_else(|e| panic!("bad edit {edit}: {e}"));
    apply_ui_edit(src, edit)
}

fn edited(src: &str, change: serde_json::Value) -> String {
    let out = edit(src, change.clone()).unwrap_or_else(|d| panic!("{change}: {d}\n{src}"));
    let wf = assert_round_trip_idempotent(&out);
    let found = check(&wf);
    assert!(found.is_empty(), "{change}: {found:?}\n{out}");
    out
}

/// Source text with every run of whitespace as one space: what a form says, however the
/// formatter laid it out.
fn flat(src: &str) -> String {
    src.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn runtara_s_settings_are_written_in_the_header() {
    let base = r#"(ns demo.settings
  (:require [runtara.core :as wf]))

(def config
  {:name "Settings"
   :max-lifetime "30d"})

(defn run [data]
  ^{:id "pause"} (wf/delay 5))"#;

    let set = edited(
        base,
        json!({"op": "updateWorkflowConfig", "durable": false, "carryStateForward": true,
               "keepLatestPerLabel": true, "labelConcurrency": "queue", "labelRequired": true,
               "onUpgrade": "skip", "maxLifetime": "7d",
               "executionTimeoutMs": 30000, "rateLimitBudgetMs": 5000}),
    );
    assert!(
        flat(&set).contains(
            "{:name \"Settings\" :max-lifetime \"7d\" :durable false :carry-state-forward true \
             :keep-latest-per-label true :label-concurrency :queue :label-required true \
             :on-upgrade :skip :execution-timeout-ms 30000 :rate-limit-budget-ms 5000}"
        ),
        "{set}"
    );
    let read = read_settings(&parse_workflow(&set).unwrap()).unwrap();
    assert_eq!(read.durable, Some(false));
    assert_eq!(read.max_lifetime.as_deref(), Some("7d"));
    assert_eq!(read.label_concurrency, Some(LabelConcurrency::Queue));
    assert_eq!(read.on_upgrade, Some(crate::OnUpgrade::Skip));

    // A setting given as null is removed; the budget a workflow has anyway is not written.
    let cleared = edited(
        &set,
        json!({"op": "updateWorkflowConfig", "durable": null, "labelConcurrency": null,
               "onUpgrade": null, "maxLifetime": null,
               "executionTimeoutMs": null, "rateLimitBudgetMs": 60000,
               "carryStateForward": false}),
    );
    assert!(
        flat(&cleared).contains(
            "{:name \"Settings\" :carry-state-forward false \
             :keep-latest-per-label true :label-required true}"
        ),
        "{cleared}"
    );
    assert_eq!(
        read_settings(&parse_workflow(&cleared).unwrap())
            .unwrap()
            .on_upgrade,
        None
    );
    assert_eq!(
        read_settings(&parse_workflow(&cleared).unwrap())
            .unwrap()
            .max_lifetime,
        None
    );

    for bad_lifetime in ["soon", "", "   ", "0d"] {
        let refused_lt = edit(
            base,
            json!({"op": "updateWorkflowConfig", "maxLifetime": bad_lifetime}),
        )
        .unwrap_err();
        assert_eq!(refused_lt.code, "L023", "bad_lifetime={bad_lifetime}");
    }

    let refused = edit(
        base,
        json!({"op": "updateWorkflowConfig", "executionTimeoutMs": 0}),
    )
    .unwrap_err();
    assert_eq!(refused.code, "L023");

    // The state's shape is `:state` in the header: a field is added, changed, renamed and
    // removed there, and the key goes with its last field.
    let field = json!({"type": "string", "description": "Where the order is", "required": true,
                       "enum": ["new", "done"]});
    let with_state = edited(
        base,
        json!({"op": "upsertSchemaField", "target": "state", "fieldName": "stage",
               "field": field}),
    );
    assert!(
        flat(&with_state).contains(
            ":state {:stage {:type :string :description \"Where the order is\" :required true \
             :enum [\"new\" \"done\"]}}"
        ),
        "{with_state}"
    );
    let state = read_settings(&parse_workflow(&with_state).unwrap())
        .unwrap()
        .state;
    assert!(state["stage"].required);
    assert_eq!(state["stage"].enum_values.as_ref().map(Vec::len), Some(2));

    let two = edited(
        &with_state,
        json!({"op": "upsertSchemaField", "target": "state", "fieldName": "count",
               "field": {"type": "integer", "default": 0}}),
    );
    let renamed = edited(
        &two,
        json!({"op": "upsertSchemaField", "target": "state", "fieldName": "phase",
               "previousName": "stage", "field": {"type": "string"}}),
    );
    assert!(
        flat(&renamed)
            .contains(":state {:phase {:type :string} :count {:type :integer :default 0}}"),
        "{renamed}"
    );
    let one = edited(
        &renamed,
        json!({"op": "deleteSchemaField", "target": "state", "fieldName": "phase"}),
    );
    assert!(
        flat(&one).contains(":state {:count {:type :integer :default 0}}"),
        "{one}"
    );
    let none = edited(
        &one,
        json!({"op": "deleteSchemaField", "target": "state", "fieldName": "count"}),
    );
    assert!(!none.contains(":state"), "{none}");
    assert_eq!(
        edit(
            &none,
            json!({"op": "deleteSchemaField", "target": "state", "fieldName": "count"})
        )
        .unwrap_err()
        .code,
        "L041"
    );

    // A state field is shown or required by nothing: only a workflow's inputs are.
    let refused = edit(
        base,
        json!({"op": "upsertSchemaField", "target": "state", "fieldName": "stage",
               "field": {"type": "string", "visibleWhen": "(= (:mode form) \"x\")"}}),
    )
    .unwrap_err();
    assert_eq!(refused.code, "L023");
    assert!(refused.message.contains("a workflow's state"), "{refused}");

    // A header whose settings do not read is not edited: what is wrong with it is said.
    let unreadable = base.replace(":max-lifetime \"30d\"", ":max-lifetime \"soon\"");
    assert_eq!(
        edit(
            &unreadable,
            json!({"op": "upsertSchemaField", "target": "state", "fieldName": "stage",
                   "field": {"type": "string"}})
        )
        .unwrap_err()
        .code,
        "L023"
    );
}

#[test]
fn options_the_language_no_longer_has_are_refused() {
    let src = r#"(ns demo.forms
  (:require [runtara.core :as wf]
            [http :as http]))

(defn run [data]
  (let [rows ^{:id "rows"} (mapv (fn [item] (http/http-request {:url item})) (:items data))
        pages ^{:id "pages"} (loop [p nil i 0] (if (< i 3) (recur ^{:id "tick"} (wf/delay 10) (inc i)) p))]
    {:rows rows :pages pages}))"#;

    let refusals = [
        json!({"op": "updateStepConfig", "nodeId": "rows", "maxRetries": 2}),
        json!({"op": "updateStepConfig", "nodeId": "rows", "retryDelayMs": 100}),
        json!({"op": "updateStepConfig", "nodeId": "rows", "durable": false}),
        json!({"op": "updateStepConfig", "nodeId": "rows", "breakpoint": true}),
        json!({"op": "setBreakpoint", "stepId": "rows", "breakpoint": true}),
        json!({"op": "updateControlExpr", "nodeId": "rows", "maxRetries": 2}),
        json!({"op": "updateControlExpr", "nodeId": "rows", "retryDelayMs": 100}),
        json!({"op": "updateControlExpr", "nodeId": "rows", "durable": true}),
        json!({"op": "updateControlExpr", "nodeId": "rows", "breakpoint": true}),
        json!({"op": "updateStepConfig", "nodeId": "pages", "durable": false}),
        json!({"op": "updateStepConfig", "nodeId": "pages", "breakpoint": true}),
        json!({"op": "updateControlExpr", "nodeId": "pages", "durable": false}),
        json!({"op": "updateControlExpr", "nodeId": "pages", "breakpoint": true}),
    ];
    for change in refusals {
        let refused = edit(src, change.clone()).expect_err(&change.to_string());
        assert_eq!(refused.code, "L040", "{change}: {refused}");
        assert!(
            refused.message.contains("is not available"),
            "{change}: {refused}"
        );
    }
    // What was a split's or a while's and is neither's now is refused in its own words.
    for change in [
        json!({"op": "updateStepConfig", "nodeId": "rows", "dontStopOnFailed": true}),
        json!({"op": "updateControlExpr", "nodeId": "rows", "dontStopOnFailed": true}),
        json!({"op": "updateStepConfig", "nodeId": "pages", "maxIterations": 5}),
        json!({"op": "updateControlExpr", "nodeId": "pages", "maxIterations": 5}),
        json!({"op": "updateControlExpr", "nodeId": "pages", "prevVar": "acc"}),
    ] {
        let refused = edit(src, change.clone()).expect_err(&change.to_string());
        assert_eq!(refused.code, "L040", "{change}: {refused}");
    }
    // There is no batch size to ask for: an old console's is not written.
    for change in [
        json!({"op": "updateStepConfig", "nodeId": "rows", "batchSize": 10}),
        json!({"op": "updateControlExpr", "nodeId": "rows", "batchSize": 10}),
    ] {
        assert_eq!(edit(src, change.clone()).unwrap(), src, "{change}");
    }

    // Clearing one, or turning a breakpoint off, asks for nothing the form lacks.
    for change in [
        json!({"op": "updateStepConfig", "nodeId": "rows", "maxRetries": null,
               "retryDelayMs": null, "durable": null, "breakpoint": false,
               "dontStopOnFailed": false, "maxIterations": null}),
        json!({"op": "updateControlExpr", "nodeId": "rows",
               "maxRetries": null, "retryDelayMs": null, "durable": null, "breakpoint": false}),
        json!({"op": "updateControlExpr", "nodeId": "pages", "durable": null,
               "breakpoint": false, "maxIterations": null}),
    ] {
        assert_eq!(edit(src, change.clone()).unwrap(), src, "{change}");
    }

    // What the forms do take is set as their metadata.
    let limited = edited(
        src,
        json!({"op": "updateControlExpr", "nodeId": "rows", "parallelism": "4",
               "timeoutMs": "60000", "name": "Rows"}),
    );
    assert!(
        flat(&limited).contains("^{:id \"rows\" :name \"Rows\" :parallelism 4 :timeout-ms 60000}"),
        "{limited}"
    );
    let limited = edited(
        src,
        json!({"op": "updateStepConfig", "nodeId": "pages", "timeoutMs": "5000"}),
    );
    assert!(
        flat(&limited).contains("^{:id \"pages\" :timeout-ms 5000} (loop"),
        "{limited}"
    );
}

#[test]
fn a_form_written_with_one_map_keeps_what_the_edit_left_where_it_stood() {
    // An id among the keys of the one map is not the node's id: the binding names the node.
    let src = r#"(ns demo.one-map
  (:require [runtara.core :as wf]
            [http :as http]))

(defn run [data]
  (let [ok (wf/wait-for-signal {:id "approval" :timeout-ms 1000})]
    {:ok ok}))"#;
    assert_eq!(
        edit(
            src,
            json!({"op": "updateStepConfig", "nodeId": "approval", "name": "P"})
        )
        .unwrap_err()
        .code,
        "L041"
    );

    let renamed = edited(
        src,
        json!({"op": "updateStepConfig", "nodeId": "ok", "id": "sign-off",
               "actionKey": "review", "onWaitSignalVar": "request"}),
    );
    assert!(
        flat(&renamed).contains(
            "ok ^{:on-wait (fn [request] nil)} (wf/wait-for-signal {:id \"sign-off\" :timeout-ms 1000 :action {:key \"review\"}})"
        ),
        "{renamed}"
    );
    // A step given to the wait's handler is a node, found through the function.
    let handled = edited(
        &renamed,
        json!({"op": "insertAt",
               "anchor": {"kind": "intoSlot", "containerNodeId": "ok", "slot": "on-wait"},
               "bindingName": "sent",
               "exprSource": "^{:id \"notify\"} (http/notify {:id (:id data)})"}),
    );
    assert!(
        flat(&handled).contains(
            ":on-wait (fn [request] (let [sent ^{:id \"notify\"} (http/notify {:id (:id data)})] nil))"
        ),
        "{handled}"
    );
    let retried = edited(
        &handled,
        json!({"op": "updateAgentStep", "nodeId": "notify", "maxRetries": 3}),
    );
    assert!(
        flat(&retried).contains("{:id \"notify\" :max-retries 3}"),
        "{retried}"
    );
    // Unwrapping the wait leaves what its handler did (which here reads nothing of the
    // signal, so it stands on its own).
    let unwrapped = edited(&retried, json!({"op": "unwrapContainer", "nodeId": "ok"}));
    assert!(!unwrapped.contains("wait-for-signal"), "{unwrapped}");
    assert!(unwrapped.contains("http/notify"), "{unwrapped}");

    // An id cleared is taken out of the map; the binding's name is the step's id then.
    let cleared = edited(
        src,
        json!({"op": "updateStepConfig", "nodeId": "ok", "id": null}),
    );
    assert!(
        cleared.contains("ok (wf/wait-for-signal {:timeout-ms 1000})"),
        "{cleared}"
    );

    // A wait with no handler is given one by the first step put into it.
    let created = edited(
        src,
        json!({"op": "insertAt",
               "anchor": {"kind": "intoSlot", "containerNodeId": "ok", "slot": "on-wait"},
               "bindingName": "_", "exprSource": "(wf/log :info \"waiting\")"}),
    );
    assert!(
        flat(&created).contains(
            "^{:on-wait (fn [signal] (wf/log :info \"waiting\"))} (wf/wait-for-signal {:id \"approval\" :timeout-ms 1000})"
        ),
        "{created}"
    );
}

/// A check reports every step it cannot read, each with the refusal's own code
/// and hint: an option it does not know comes with the options it takes.
#[test]
fn a_check_reports_each_refused_step_with_its_hint() {
    let src = r#"(ns demo.refused
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [a (wf/wait-for-signal {:prompt "Go?" :timeout-ms 1000})
        b (wf/log :loud "x")]
    {:a a :b b}))"#;
    let wf = parse_workflow(src).unwrap();
    let found = check(&wf);
    let unknown = found
        .iter()
        .find(|d| d.message.contains("`:prompt`"))
        .unwrap_or_else(|| panic!("{found:?}"));
    assert_eq!(unknown.code, "L021");
    let hint = unknown.hint.as_deref().unwrap_or_default();
    assert!(
        hint.contains("`:message`") && hint.contains("`:action`"),
        "{hint}"
    );
    let level = found
        .iter()
        .find(|d| d.message.contains("a log level"))
        .unwrap_or_else(|| panic!("{found:?}"));
    assert_eq!(level.code, "L023");
}

#[test]
fn a_step_runtara_cannot_read_is_not_edited() {
    let src = r#"(ns demo.unread
  (:require [runtara.core :as wf]
            [http :as http]))

(defn run [data]
  (let [page ^{:retries 3} (http/http-request {:url (:url data)})
        t (wf/now)
        st (wf/get-state)]
    {:page page :t t :st st}))"#;
    for change in [
        json!({"op": "setStepName", "stepId": "page", "name": "Page"}),
        json!({"op": "updateAgentStep", "nodeId": "page", "maxRetries": 3}),
    ] {
        let refused = edit(src, change.clone()).expect_err(&change.to_string());
        assert_eq!(refused.code, "L021", "{change}: {refused}");
        assert!(refused.message.contains("`:retries`"), "{refused}");
    }

    // A step that takes no argument is written with its options before it, and reads back.
    let fixed = src.replace("^{:retries 3} ", "");
    let named = edited(
        &fixed,
        json!({"op": "setStepName", "stepId": "t", "name": "Started"}),
    );
    assert!(
        flat(&named).contains("t ^{:name \"Started\"} (wf/now)"),
        "{named}"
    );
    let stopped = edited(
        &named,
        json!({"op": "setBreakpoint", "stepId": "st", "breakpoint": true}),
    );
    assert!(
        flat(&stopped).contains("st ^{:breakpoint true} (wf/get-state)"),
        "{stopped}"
    );
    let plain = edited(
        &stopped,
        json!({"op": "setBreakpoint", "stepId": "st", "breakpoint": false}),
    );
    assert!(plain.contains("st (wf/get-state)"), "{plain}");
}

/// Edits as splices: only the edited form's text changes, and every note stays with its
/// construct.
mod notes {
    use runtara_lisp::ast::LispWorkflow;
    use runtara_lisp_analysis::format_workflow;
    use runtara_lisp_analysis::splice::SpliceOutcome;
    use serde_json::json;

    use super::super::flow_projection::{FlowNodeKind, project_flow_graph};
    use super::super::parse_workflow;
    use super::super::ui_edits::{UiEdit, apply_ui_edit_with_outcome, edit_tree};

    /// One of every step kind and container, each with a note.
    const RICH: &str = r#";; Inspector workflow.
(ns demo.inspector
  (:require [runtara.core :as wf]
            [http :as http]
            [workflow.child-a :as child-a]))

;; Config.
(def config
  {:name "Inspector"
   :durable true
   :state {:stage {:type :string}}
   :variables {:v0 {:type :string :value "a"}}})

;; Adds one.
(defn- add-one [n]
  (+ n 1))

;; Entry point.
(defn run [data]
  (let [;; x note
        x 10
        ;; ag note
        ag ^{:timeout-ms 1000} (http/http-request {:url (:url data)})
        ;; emb note
        emb ^{:id "emb-1"} (child-a/run {:v 1})
        ;; dl note
        dl ^{:id "dl-1"} (wf/delay 100)
        ;; lg note
        lg ^{:id "lg-1"} (wf/log :info "hi")
        ;; st note
        st ^{:id "st-1"} (wf/set-state {:stage "a"})
        ;; ws note
        ws ^{:id "ws-1"} (wf/wait-for-signal {})
        ;; wi note
        wi ^{:id "wi-1"} (wf/wait-for-instances [(:id data)])
        ;; sp note
        sp (mapv (fn [item]
                   ;; sp body note
                   ^{:id "sp-http"} (http/http-request {:url item}))
                 (:items data))
        ;; wh note
        wh ^{:id "wh-1"} (loop [p nil i 0] (if (and (< i 10) (< i 2)) (recur ^{:id "wh-dl"} (wf/delay 10) (inc i)) p))
        ;; if-v note
        if-v (if (:flag data)
               ;; then note
               ^{:id "if-then"} (wf/delay 1)
               ;; else note
               ^{:id "if-else"} (wf/delay 2))
        ;; case-v note
        case-v (case (:k data)
                 ;; arm a note
                 :a ^{:id "case-a"} (wf/delay 3)
                 ^{:id "case-e"} (wf/delay 4))
        ;; cd-v note
        cd-v (cond (:a data) ^{:id "cd-a"} (wf/delay 5) :else ^{:id "cd-e"} (wf/delay 6))
        ;; tr-v note
        tr-v (try (fn [] ^{:id "tr-body"} (wf/delay 7)) (fn [err] (cond (= (:code err) "X") 2 :else 3)))
        ;; par-v note
        par-v (let [b1 (future ^{:id "p1"} (wf/delay 8)) b2 (future 2)] {:b1 @b1 :b2 @b2})]
    ;; Result note.
    {:x x :ag ag}))"#;

    /// Every non-blank line of every note, sorted.
    fn note_lines(wf: &LispWorkflow) -> Vec<String> {
        let mut out: Vec<String> = wf
            .note
            .iter()
            .chain(wf.notes.values())
            .flat_map(|n| n.split('\n').map(str::to_string).collect::<Vec<_>>())
            .filter(|l| !l.is_empty())
            .collect();
        out.sort();
        out
    }

    fn parse(src: &str) -> LispWorkflow {
        parse_workflow(src).unwrap_or_else(|d| panic!("parse failed: {d}\n{src}"))
    }

    fn changed_region(old: &str, new: &str) -> (usize, usize) {
        let prefix = old
            .bytes()
            .zip(new.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = old
            .bytes()
            .rev()
            .zip(new.bytes().rev())
            .take_while(|(a, b)| a == b)
            .count()
            .min(old.len() - prefix)
            .min(new.len() - prefix);
        (prefix, old.len() - suffix)
    }

    struct Case {
        edit: serde_json::Value,
        /// The text of the source the edit may change (it must occur in the source once).
        within: String,
        /// Note lines the edit removes with their constructs.
        removed: &'static [&'static str],
        /// Note lines the edit adds.
        added: &'static [&'static str],
    }

    fn check(src: &str, case: &Case) {
        let edit: UiEdit = serde_json::from_value(case.edit.clone())
            .unwrap_or_else(|e| panic!("bad edit {}: {e}", case.edit));
        let label = case.edit.to_string();
        let (out, outcome) = apply_ui_edit_with_outcome(src, edit.clone())
            .unwrap_or_else(|d| panic!("{label}: {d}"));
        assert_eq!(
            outcome,
            SpliceOutcome::Spliced,
            "{label} did not splice:\n{out}"
        );

        // The result reads as the edited tree.
        let tree = edit_tree(src, edit).unwrap();
        let reparsed = parse(&out);
        assert_eq!(
            format_workflow(&reparsed),
            format_workflow(&tree.new),
            "{label}: result is not the edited tree:\n{out}"
        );

        // Every note survives except those removed with their constructs.
        let mut expected = note_lines(&parse(src));
        for gone in case.removed {
            let i = expected
                .iter()
                .position(|l| l == gone)
                .unwrap_or_else(|| panic!("{label}: {gone} is not a note"));
            expected.remove(i);
        }
        expected.extend(case.added.iter().map(|s| s.to_string()));
        expected.sort();
        assert_eq!(note_lines(&reparsed), expected, "{label}:\n{out}");

        // Text outside the edited form is unchanged.
        assert_eq!(
            src.matches(&case.within).count(),
            1,
            "{label}: `within` not unique"
        );
        let at = src.find(&case.within).unwrap();
        let (start, end) = changed_region(src, &out);
        assert!(
            at <= start && end <= at + case.within.len(),
            "{label}: changed {:?}, outside {:?}\n{out}",
            &src[start..end],
            case.within
        );
    }

    /// The lines of the binding named `name` in RICH, from the note above it.
    fn binding(name: &str) -> String {
        let start = RICH.find(&format!(";; {name} note\n")).unwrap();
        let rest = &RICH[start..];
        let end = rest[1..]
            .find("\n        ;; ")
            .map(|i| i + 1)
            .unwrap_or_else(|| rest.find("]\n").unwrap());
        rest[..end].to_string()
    }

    /// RICH from the first `a` through the next `b`.
    fn from(a: &str, b: &str) -> String {
        let start = RICH.find(a).unwrap();
        let end = RICH[start..].find(b).unwrap() + start + b.len();
        RICH[start..end].to_string()
    }

    fn case(
        edit: serde_json::Value,
        within: String,
        removed: &'static [&'static str],
        added: &'static [&'static str],
    ) -> Case {
        Case {
            edit,
            within,
            removed,
            added,
        }
    }

    #[test]
    fn every_ui_edit_splices_and_keeps_notes() {
        let config = from("(def config", "\"a\"}}})");
        let cases = vec![
            case(
                json!({"op": "insertAt", "anchor": {"kind": "afterNode", "afterNodeId": "x"},
                   "bindingName": "y", "exprSource": "(+ x 1)", "ensureRequires": []}),
                from("x 10", ";; ag note"),
                &[],
                &[],
            ),
            case(
                json!({"op": "deleteNode", "nodeId": "dl-1"}),
                from("(:url data)})", ";; lg note"),
                &["dl note"],
                &[],
            ),
            case(
                json!({"op": "moveBinding", "nodeId": "dl-1", "direction": "up"}),
                from(";; emb note", ";; lg note"),
                &[],
                &[],
            ),
            case(
                json!({"op": "updateStepConfig", "nodeId": "dl-1", "durationMs": "200"}),
                binding("dl"),
                &[],
                &[],
            ),
            case(
                json!({"op": "updateAgentStep", "nodeId": "ag", "timeoutMs": "2000"}),
                binding("ag"),
                &[],
                &[],
            ),
            case(
                json!({"op": "updateEmbedStep", "nodeId": "emb-1", "inputs": {"v": "2"}}),
                binding("emb"),
                &[],
                &[],
            ),
            case(
                json!({"op": "updateControlExpr", "nodeId": "if-v", "condExpr": "(:other data)"}),
                binding("if-v"),
                &[],
                &[],
            ),
            case(
                json!({"op": "updateBindingExpr", "nodeId": "x", "exprSource": "11"}),
                binding("x"),
                &[],
                &[],
            ),
            case(
                json!({"op": "updateReturnExpr", "exprSource": "{:x x}"}),
                "{:x x :ag ag}".to_string(),
                &[],
                &[],
            ),
            case(
                json!({"op": "wrapInIf", "nodeId": "ag", "condSource": "(:flag data)"}),
                binding("ag"),
                &[],
                &[],
            ),
            case(
                json!({"op": "wrapInTry", "nodeId": "ag"}),
                binding("ag"),
                &[],
                &[],
            ),
            case(
                json!({"op": "wrapInSplit", "nodeId": "ag", "collectionSource": "(:items data)"}),
                binding("ag"),
                &[],
                &[],
            ),
            case(
                json!({"op": "wrapInWhile", "nodeId": "ag", "conditionSource": "(< i 3)"}),
                binding("ag"),
                &[],
                &[],
            ),
            case(
                json!({"op": "wrapInParallel", "nodeId": "ag"}),
                binding("ag"),
                &[],
                &[],
            ),
            case(
                json!({"op": "unwrapContainer", "nodeId": "if-v"}),
                binding("if-v"),
                &["else note"],
                &[],
            ),
            case(
                json!({"op": "addParallelBranch", "nodeId": "par-v", "branchName": "b3",
                   "exprSource": "3"}),
                binding("par-v"),
                &[],
                &[],
            ),
            case(
                json!({"op": "removeParallelBranch", "nodeId": "par-v", "branchName": "b2"}),
                binding("par-v"),
                &[],
                &[],
            ),
            case(
                json!({"op": "addCondArm", "nodeId": "cd-v", "testSource": "(:b data)",
                   "bodySource": "^{:id \"cd-b\"} (wf/delay 9)"}),
                binding("cd-v"),
                &[],
                &[],
            ),
            case(
                json!({"op": "addCaseArm", "nodeId": "case-v", "matchValue": "b",
                   "bodySource": "^{:id \"case-b\"} (wf/delay 9)"}),
                binding("case-v"),
                &[],
                &[],
            ),
            case(
                json!({"op": "addTryCatchArm", "nodeId": "tr-v", "condSource": "true",
                   "handlerSource": "4"}),
                binding("tr-v"),
                &[],
                &[],
            ),
            case(
                json!({"op": "updateWorkflowConfig", "description": "Desc"}),
                config.clone(),
                &[],
                &[],
            ),
            case(
                json!({"op": "upsertSchemaField", "target": "inputs", "fieldName": "url",
                   "field": {"type": "string"}}),
                config.clone(),
                &[],
                &[],
            ),
            case(
                json!({"op": "deleteSchemaField", "target": "state", "fieldName": "stage"}),
                config.clone(),
                &[],
                &[],
            ),
            case(
                json!({"op": "upsertVariable", "name": "v1",
                   "variable": {"type": "string", "value": "b"}}),
                config.clone(),
                &[],
                &[],
            ),
            case(
                json!({"op": "deleteVariable", "name": "v0"}),
                config.clone(),
                &[],
                &[],
            ),
            case(
                json!({"op": "upsertHelper", "name": "add-two", "params": ["n"],
                   "bodySource": "(+ n 2)"}),
                from("(+ n 1))", ";; Entry point."),
                &[],
                &[],
            ),
            case(
                json!({"op": "deleteHelper", "name": "add-one"}),
                from("\"a\"}}})", ";; Entry point."),
                &["Adds one."],
                &[],
            ),
            case(
                json!({"op": "setStepName", "stepId": "ag", "name": "Call"}),
                binding("ag"),
                &[],
                &[],
            ),
            case(
                json!({"op": "setBreakpoint", "stepId": "ag", "breakpoint": true}),
                binding("ag"),
                &[],
                &[],
            ),
            case(
                json!({"op": "setTimeoutMs", "stepId": "ag", "timeoutMs": 5000}),
                binding("ag"),
                &[],
                &[],
            ),
            case(
                json!({"op": "insertAfter", "afterStepId": "x", "bindingName": "z",
                   "exprSource": "2"}),
                from("x 10", ";; ag note"),
                &[],
                &[],
            ),
            case(
                json!({"op": "deleteStep", "stepId": "lg-1"}),
                from("^{:id \"dl-1\"} (wf/delay 100)", ";; st note"),
                &["lg note"],
                &[],
            ),
            case(
                json!({"op": "setNote", "nodeId": "ag", "text": "Calls the URL.\nTwice."}),
                binding("ag"),
                &["ag note"],
                &["Calls the URL.", "Twice."],
            ),
            case(
                json!({"op": "setNote", "nodeId": "x", "text": null}),
                binding("x"),
                &["x note"],
                &[],
            ),
            case(
                json!({"op": "setNote", "nodeId": "start", "text": "Rewritten."}),
                "Inspector workflow.".to_string(),
                &["Inspector workflow."],
                &["Rewritten."],
            ),
            case(
                json!({"op": "setNote", "nodeId": "helper:add-one", "text": "Plus one."}),
                "Adds one.".to_string(),
                &["Adds one."],
                &["Plus one."],
            ),
            case(
                json!({"op": "setNote", "nodeId": "wh-dl", "text": "Waits."}),
                binding("wh"),
                &[],
                &["Waits."],
            ),
        ];
        for c in &cases {
            check(RICH, c);
        }
    }

    #[test]
    fn unwrap_moves_the_container_note_onto_what_takes_its_place() {
        let src = r#"(ns demo.unwrap
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [n (:n data)]
    ;; The branch.
    (if (:flag data)
      ;; The delay.
      ^{:id "d1"} (wf/delay n)
      ^{:id "d2"} (wf/delay 2))))"#;
        let wf = parse(src);
        let if_node = project_flow_graph(&wf, None)
            .nodes
            .into_iter()
            .find(|n| n.kind == FlowNodeKind::If)
            .unwrap();
        let (out, _) = apply_ui_edit_with_outcome(
            src,
            UiEdit::UnwrapContainer {
                node_id: if_node.id,
                keep_slot: None,
            },
        )
        .unwrap();
        let wf = parse(&out);
        assert_eq!(
            wf.note_at(out.find(r#"^{:id "d1"}"#).unwrap()),
            Some("The branch.\n\nThe delay."),
            "{out}"
        );
    }

    #[test]
    fn a_splice_leaves_layout_and_comments_outside_the_edit_alone() {
        // Hand layout the formatter would change, everywhere but the edited step.
        let src = r#"(ns demo.layout (:require [runtara.core :as wf]))

(defn run [data]
  (let [a   1     ; spaced out
        b ^{:id "b"} (wf/delay   5)
        c 3]
    {:a a,  :c c}))"#;
        let edit: UiEdit = serde_json::from_value(
            json!({"op": "updateStepConfig", "nodeId": "b", "durationMs": "6"}),
        )
        .unwrap();
        let (out, outcome) = apply_ui_edit_with_outcome(src, edit).unwrap();
        assert_eq!(outcome, SpliceOutcome::Spliced);
        assert_eq!(
            out,
            // The edited step is written as the formatter writes a call: its options on a line
            // of their own.
            src.replace("^{:id \"b\"} (wf/delay   5)", "^{:id \"b\"} (wf/delay 6)"),
        );
    }

    #[test]
    fn wrap_in_split_writes_mapv_or_map_indexed() {
        let wrap = |extra: serde_json::Value| {
            let mut edit = serde_json::json!({
                "op": "wrapInSplit", "nodeId": "ag", "collectionSource": "(:items data)"
            });
            edit.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let edit: UiEdit = serde_json::from_value(edit).unwrap();
            apply_ui_edit_with_outcome(RICH, edit).unwrap().0
        };
        let out = wrap(serde_json::json!({}));
        assert!(out.contains("ag (mapv (fn [item]"), "{out}");
        assert!(!out.contains("wf/split"), "{out}");
        let out = wrap(serde_json::json!({"indexVar": "i"}));
        assert!(out.contains("ag (map-indexed (fn [i item]"), "{out}");
    }
}

/// A `fail` that is no binding's value has an id of its own, `fail:N`, so
/// the canvas can say which one an edit is for.
#[test]
fn a_fail_that_stands_alone_is_a_node_an_edit_can_name() {
    let source = r#"(ns t.bare-fail (:require [runtara.core :as wf]))
(def config {:name "Bare fail"})
(defn run [data]
  (if (:bad data)
    (fail {:category :permanent :code "BAD" :message "no"})
    (wf/log :info "fine")))"#;
    let wf = parse_workflow(source).unwrap();
    let graph = project_flow_graph(&wf, None);
    assert!(
        graph.nodes.iter().any(|node| node.id == "fail-1"),
        "{:?}",
        graph.nodes.iter().map(|n| &n.id).collect::<Vec<_>>()
    );
    let edit: UiEdit = serde_json::from_value(json!({
        "op": "updateStepConfig",
        "nodeId": "fail-1",
        "errorCode": "WORSE"
    }))
    .unwrap();
    let edited = apply_ui_edit(source, edit).unwrap();
    assert!(edited.contains(r#":code "WORSE""#), "{edited}");
    assert!(!edited.contains(r#":code "BAD""#), "{edited}");
    parse_workflow(&edited).unwrap();
}

#[test]
fn ui_edits_target_step_inside_assoc_wrapper_and_insert_via_split_join_anchor() {
    let source = r#"(ns t.nested-assoc
  (:require [runtara.core :as wf]
            [conversation :as conv]))

(defn run [data]
  (let [notices (mapv (fn [f]
                        (try
                          (fn [] (assoc ^{:id "erp-alert"} (conv/reply {:text (:msg f)})
                                        :notified true))
                          (fn [err] {:notified false})))
                      (:failures data))]
    {:notices notices}))"#;

    // Bug 1: UpdateAgentStep can target `erp-alert` inside `(assoc (conv/reply ...) :notified true)`.
    let edit: UiEdit = serde_json::from_value(json!({
        "op": "updateAgentStep",
        "nodeId": "erp-alert",
        "maxRetries": 2
    }))
    .unwrap();
    let edited = apply_ui_edit(source, edit).unwrap();
    assert!(edited.contains(":max-retries 2"), "{edited}");
    assert!(edited.contains(":notified true"), "{edited}");

    // Bug 3: the Split closing Join edge carries an `afterNode` insert anchor that inserts a step.
    let wf = parse_workflow(&edited).unwrap();
    let graph = project_flow_graph(&wf, None);
    let join_edge = graph
        .edges
        .iter()
        .find(|e| e.to == "notices" && e.kind == FlowEdgeKind::Join)
        .expect("closing join edge on split");
    let anchor = join_edge
        .insert_anchor
        .clone()
        .expect("join edge insert anchor");
    let inserted = apply_ui_edit(
        &edited,
        UiEdit::InsertAt {
            anchor,
            binding_name: Some("after_alert".into()),
            expr_source: r#"(wf/log :info "sent")"#.into(),
            ensure_requires: Vec::new(),
        },
    )
    .unwrap();
    assert!(inserted.contains("after_alert"), "{inserted}");
    parse_workflow(&inserted).unwrap();
}

/// A step that keeps no record still has its ID: wrapping a bound log line in a loop gives
/// the loop one of its own, and the line keeps `log-a`.
#[test]
fn wrapping_a_bound_log_line_in_a_loop_gives_the_loop_an_id_of_its_own() {
    let src = r#"(ns spec.wrap-let
  (:require [runtara.core :as wf]))

(def config {:name "Wrap Let" :durable true})

(defn run [data]
  (let [log-a ^{:id "log-a"} (wf/log :info "hello")]
    log-a))"#;
    let out = edited(
        src,
        json!({"op": "wrapInWhile", "nodeId": "log-a", "conditionSource": "(< idx 3)",
               "prevVar": "prev", "indexVar": "idx"}),
    );
    assert!(
        flat(&out).contains(r#"^{:id "log-a"} (wf/log :info "hello")"#),
        "{out}"
    );
    assert!(flat(&out).contains(r#"^{:id "log-a-2"} (loop"#), "{out}");
}

#[test]
fn visual_condition_spec_and_return_spec_round_trip_through_ui_edits() {
    let src = r#"(ns spec.visual
  (:require [runtara.core :as wf]))

(def config {:name "Visual Builders" :durable true})

(defn run [data]
  (if (= (:status data) "ok")
    ^{:id "log-ok"} (wf/log :info "ok")
    ^{:id "log-bad"} (wf/log :warning "bad")))"#;

    let out = edited(
        src,
        json!({
            "op": "updateControlExpr",
            "nodeId": "if-1",
            "conditionSpec": {
                "kind": "all",
                "rules": [
                    { "kind": "compare", "fieldPath": ["data", "amount"], "op": "gt", "value": 100 },
                    { "kind": "compare", "fieldPath": ["data", "email"], "op": "contains", "value": "@acme.com" }
                ]
            }
        }),
    );
    assert!(out.contains("[runtara.string :as str]"), "{out}");
    assert!(
        out.contains(r#"(and (> (:amount data) 100) (str/includes? (:email data) "@acme.com"))"#),
        "{out}"
    );

    let out2 = edited(
        &out,
        json!({
            "op": "updateReturnExpr",
            "returnSpec": {
                "kind": "fields",
                "fields": [
                    { "key": "approved", "expr": "true" },
                    { "key": "amount", "expr": "(:amount data)" }
                ]
            }
        }),
    );
    assert!(
        out2.contains("{:approved true :amount (:amount data)}"),
        "{out2}"
    );
    let wf = parse_workflow(&out2).unwrap();
    let view = project_flow_graph(&wf, None);
    let finish = view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Finish)
        .unwrap();
    let FlowNodeDetail::Finish { return_spec, .. } = &finish.detail else {
        panic!("expected Finish");
    };
    assert!(return_spec.is_some());
}
