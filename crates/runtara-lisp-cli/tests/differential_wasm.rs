// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Differential conformance and integration tests for `runtara-lisp-cli`:
//! verifies hierarchical `<ns>/<id>.wasm` + `.meta.json` discovery, REPL hot `:reload`,
//! byte-for-byte semantic parity between the REPL and compiled
//! `workflow.wasm` binaries running inside `runtara-component-host`, and workflows giving
//! their recorded results.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runtara_component_host::runtime_host::CallWithNoRun;
use runtara_component_host::{
    EngineConfig, InvokeExit, WorkflowExecutor, WorkflowLimits, WorkflowRunSpec, build_engine,
    spawn_epoch_ticker,
};
use runtara_lisp_cli::{ReplSession, WasmReplExecutor};
use runtara_workflows::direct_wasm::DirectStdlibMode;
use runtara_workflows::lisp_compile::{LispCompileOptions, compile_lisp_workflow};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Find the directory containing `runtara_workflow_stdlib.wasm` (preferring a freshly
/// rebuilt `target/wasm32-wasip2/release` over `.data/releases/*`).
fn find_runtime_components_dir() -> Option<PathBuf> {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?.parent()?;
    let target_dir = workspace_root.join("target/wasm32-wasip2/release");
    if target_dir.join("runtara_workflow_stdlib.wasm").exists() {
        return Some(target_dir);
    }
    let releases_dir = workspace_root.join(".data/releases");
    if let Ok(entries) = std::fs::read_dir(&releases_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.join("runtara_workflow_stdlib.wasm").exists() {
                return Some(p);
            }
        }
    }
    None
}

/// Find a local directory containing prebuilt `runtara_agent_*.wasm` components
/// (either `target/wasm32-wasip2/release` or `.data/releases/*`).
fn find_prebuilt_agents_dir() -> Option<PathBuf> {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?.parent()?;
    let target_dir = workspace_root.join("target/wasm32-wasip2/release");
    if target_dir.join("runtara_agent_testkit.wasm").exists()
        && target_dir.join("runtara_agent_crypto.wasm").exists()
    {
        return Some(target_dir);
    }
    let releases_dir = workspace_root.join(".data/releases");
    if let Ok(entries) = std::fs::read_dir(&releases_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.join("runtara_agent_testkit.wasm").exists()
                && p.join("runtara_agent_crypto.wasm").exists()
            {
                return Some(p);
            }
        }
    }
    None
}

/// Stage a prebuilt `runtara_agent_<id>.wasm` + `.meta.json` into a clean prefix-free
/// hierarchical path like `<dst_root>/common/testkit.wasm` + `common/testkit.meta.json`.
fn stage_prefixed_agent_as(src_dir: &Path, agent_id: &str, dst_dir: &Path) {
    std::fs::create_dir_all(dst_dir).expect("create namespace dir");
    let snake = agent_id.replace('-', "_");
    let src_wasm = src_dir.join(format!("runtara_agent_{snake}.wasm"));
    let src_meta = src_dir.join(format!("runtara_agent_{snake}.meta.json"));
    let dst_wasm = dst_dir.join(format!("{agent_id}.wasm"));
    let dst_meta = dst_dir.join(format!("{agent_id}.meta.json"));
    std::fs::copy(&src_wasm, &dst_wasm)
        .unwrap_or_else(|e| panic!("copy {} -> {}: {e}", src_wasm.display(), dst_wasm.display()));
    std::fs::copy(&src_meta, &dst_meta)
        .unwrap_or_else(|e| panic!("copy {} -> {}: {e}", src_meta.display(), dst_meta.display()));
}

#[test]
fn repl_session_handles_pure_exprs_defs_helpers_state_trace_and_workflows() {
    let Some(runtime_dir) = find_runtime_components_dir() else {
        eprintln!("SKIPPED: prebuilt runtara_workflow_stdlib.wasm not found");
        return;
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut repl =
        ReplSession::new(rt.handle().clone(), Vec::new(), Some(runtime_dir), None).unwrap();

    repl.eval_input(
        r#":data {"items": [{"id": "a", "active": true}, {"id": "b", "active": false}]}"#,
    )
    .unwrap();
    let out = repl
        .eval_input(r#"(filter (fn [x] (= (:active x) true)) (:items data))"#)
        .unwrap()
        .unwrap();
    let val: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(val, json!([{"id": "a", "active": true}]));

    // Session `(def ...)` local binding and `(defn- ...)` pure helper
    let def_out = repl.eval_input("(def threshold 10)").unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&def_out).unwrap(), json!(10));
    repl.eval_input("(defn- bonus [x] (+ x 5))").unwrap();
    let combined = repl.eval_input("(bonus threshold)").unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&combined).unwrap(), json!(15));

    let locals = repl.eval_input(":locals").unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&locals).unwrap(),
        json!({"threshold": 10})
    );
    let helpers = repl.eval_input(":helpers").unwrap().unwrap();
    assert!(helpers.contains("bonus"), "{helpers}");

    // Persistent session state via wf/set-state + wf/get-state inside Linked WASM
    repl.eval_input(r#"(wf/set-state {:step "started" :count 1})"#)
        .unwrap();
    let st_out = repl.eval_input(":state").unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&st_out).unwrap(),
        json!({"count": 1, "step": "started"})
    );

    // Inline workflow updating state inside Linked WASM
    let wf_out = repl
        .eval_input(
            r#"(ns repl.inline
                 (:require [runtara.core :as wf]))

               (def config {:name "Inline" :state {:step {:type :string} :count {:type :integer}}})

               (defn run [_]
                 (let [prev (wf/get-state)
                       _    (wf/set-state {:step "done" :count (+ (:count prev) 1)} {:id "st"})]
                   {:prevStep (:step prev) :nextCount (+ (:count prev) 1)}))"#,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&wf_out).unwrap(),
        json!({"prevStep": "started", "nextCount": 2})
    );
    let st_after = repl.eval_input(":state").unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&st_after).unwrap(),
        json!({"count": 2, "step": "done"})
    );

    // Captured debug events from Linked WASM `track_events: true`
    let trace = repl.eval_input(":trace").unwrap().unwrap();
    assert!(
        trace.contains("debug_start") || trace.contains("debug_end"),
        "{trace}"
    );

    // Durable parking primitives are refused cleanly in the ephemeral REPL
    let park_err = repl
        .eval_input("(wf/wait-for-signal {:timeout-ms 1000})")
        .unwrap_err();
    assert!(park_err.contains("wf/wait-for-signal"), "{park_err}");
}

#[test]
fn hierarchical_agents_discovery_hot_reload_and_repl_invocation() {
    let Some(prebuilt) = find_prebuilt_agents_dir() else {
        eprintln!("SKIPPED: prebuilt WASM agent components not found");
        return;
    };
    let runtime_dir = find_runtime_components_dir().unwrap_or_else(|| prebuilt.clone());

    let tmp = TempDir::new().unwrap();
    let base_agents = tmp.path().join("agents");
    let extra_agents = tmp.path().join("extra");
    std::fs::create_dir_all(&extra_agents).unwrap();

    // Prefix-free hierarchical layout: common/testkit.wasm + premium/crypto.wasm
    stage_prefixed_agent_as(&prebuilt, "testkit", &base_agents.join("common"));
    stage_prefixed_agent_as(&prebuilt, "crypto", &base_agents.join("premium"));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut repl = ReplSession::new(
        rt.handle().clone(),
        vec![base_agents.clone(), extra_agents.clone()],
        Some(runtime_dir),
        None,
    )
    .unwrap();

    let agents_list = repl.eval_input(":agents").unwrap().unwrap();
    assert!(agents_list.contains("common.testkit"), "{agents_list}");
    assert!(agents_list.contains("premium.crypto"), "{agents_list}");

    // Require both hierarchical namespaces and invoke real WASM components!
    repl.eval_input(r#"(require '[common.testkit :as testkit] '[premium.crypto :as crypto])"#)
        .unwrap();
    let echoed = repl
        .eval_input(r#"(testkit/return-input-string {:value "Hello World"})"#)
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&echoed).unwrap(),
        json!("Hello World")
    );

    let hashed = repl
        .eval_input(r#"(crypto/hash {:data "Hello World" :algorithm "sha256"})"#)
        .unwrap()
        .unwrap();
    let hashed_val: Value = serde_json::from_str(&hashed).unwrap();
    assert_eq!(
        hashed_val["hash"],
        json!("a591a6d40bf420404a011733cfb7b190d62c65bf0bcda32b57b277d9ad9f146e")
    );

    // Drop a brand-new flat ad-hoc agent (<id>.wasm + <id>.meta.json) into extra_agents and hot `:reload`!
    if prebuilt.join("runtara_agent_text.wasm").exists() {
        stage_prefixed_agent_as(&prebuilt, "text", &extra_agents);
        let reloaded = repl.eval_input(":reload").unwrap().unwrap();
        assert!(reloaded.contains("3 agent(s)"), "{reloaded}");
        let agents_after = repl.eval_input(":agents").unwrap().unwrap();
        assert!(agents_after.contains("text"), "{agents_after}");
    }
}

#[test]
fn differential_conformance_repl_matches_compiled_wasm() {
    let Some(runtime_dir) = find_runtime_components_dir() else {
        eprintln!("SKIPPED: prebuilt runtara_workflow_stdlib.wasm not found");
        return;
    };
    let Some(prebuilt_agents) = find_prebuilt_agents_dir() else {
        eprintln!("SKIPPED: prebuilt WASM agent components not found");
        return;
    };

    let tmp = TempDir::new().unwrap();
    let base_agents = tmp.path().join("agents");
    let extra_agents = tmp.path().join("extra");

    // Stage prefix-free hierarchical agents: common/testkit in base_agents, premium/crypto in extra_agents!
    stage_prefixed_agent_as(&prebuilt_agents, "testkit", &base_agents.join("common"));
    stage_prefixed_agent_as(&prebuilt_agents, "crypto", &extra_agents.join("premium"));

    let agents_dirs = vec![base_agents, extra_agents];

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();

    // Shared compiled-workflow executor
    let engine = build_engine(&EngineConfig::default()).unwrap();
    spawn_epoch_ticker(Arc::clone(&engine));
    let executor = WorkflowExecutor::new(engine).unwrap();

    // Helper: compile source -> workflow.wasm -> execute in WorkflowExecutor -> compare with REPL!
    let run_differential = |name: &str,
                            clj_src: &str,
                            children: HashMap<String, String>,
                            inputs: Vec<Value>| {
        // 1. Compile once via `compile_lisp_workflow`
        let build_dir = tmp.path().join(format!("build_{name}"));
        let compiled = compile_lisp_workflow(
            clj_src,
            &children,
            LispCompileOptions {
                output_dir: build_dir,
                runtime_components_dir: runtime_dir.clone(),
                agents_dirs: agents_dirs.clone(),
                workflow_id: name.to_string(),
                tenant_id: "diff-test".to_string(),
                version: 1,
                track_events: false,
                stdlib: Some(DirectStdlibMode::Fused),
            },
        )
        .unwrap_or_else(|e| panic!("{name}: compile_lisp_workflow failed: {e}"));

        let prepared = rt
            .block_on(executor.prepare_path(&compiled.binary_path))
            .unwrap_or_else(|e| panic!("{name}: prepare_path failed: {e}"));

        // 2. Prepare Linked-WASM REPL executor with the exact same hierarchical agents dirs & child workflows
        let mut repl_exec = WasmReplExecutor::new(
            rt.handle().clone(),
            agents_dirs.clone(),
            Some(runtime_dir.clone()),
            None,
        )
        .expect("init WasmReplExecutor");
        for (cid, csrc) in &children {
            repl_exec.register_child_source(cid.clone(), csrc.clone());
        }

        // 3. Execute every input through BOTH Linked-WASM REPL and Fused compiled workflow.wasm!
        for input in inputs {
            let repl_res = repl_exec.eval_workflow_source(
                clj_src,
                input.clone(),
                &BTreeMap::new(),
                None,
                false,
            );

            let spec = WorkflowRunSpec {
                trusted_tenant: Some("diff-test".to_string()),
                trusted_instance: Some(format!("inst-{name}")),
                env: HashMap::new(),
                stderr: None,
                timeout: Duration::from_secs(15),
                cancel: None,
                limits: WorkflowLimits::default(),
                runtime: Some(Arc::new(CallWithNoRun::default())),
            };
            let wasm_res = rt.block_on(executor.execute_prepared_invoke(
                &prepared,
                spec,
                serde_json::to_vec(&input).unwrap(),
            ));

            match (repl_res, wasm_res.exit) {
                (Ok(rr), InvokeExit::Completed(bytes)) => {
                    let wasm_val: Value = serde_json::from_slice(&bytes)
                        .unwrap_or_else(|e| panic!("{name}: invalid JSON from wasm: {e}"));
                    assert_eq!(
                        rr.value, wasm_val,
                        "{name} (input={input}): Linked-WASM REPL output != Fused workflow.wasm output"
                    );
                }
                (Err(re), InvokeExit::Failed(we)) => {
                    assert!(
                        re.starts_with(&we.code),
                        "{name} (input={input}): REPL error != compiled WASM error (repl={re}, wasm={we:?})"
                    );
                }
                (other_i, other_w) => {
                    panic!(
                        "{name} (input={input}): outcome mismatch! REPL={other_i:?} vs WASM={other_w:?}"
                    );
                }
            }
        }
    };

    // `loop`/`recur`: the compiled loop gives the expected values.
    let loop_src = r#"(ns diff.loop
             (:require [runtara.core :as wf]))

           (def config {:name "Loop"})

           (defn run [data]
             (let [result (loop [i 0
                                 acc []]
                            (let [_ (wf/log :info (str "iteration " i))]
                              (if (< i (:n data))
                                (recur (inc i) (conj acc (* i 10)))
                                {:acc acc :i i})))]
               result))"#;
    run_differential(
        "loop_recur",
        loop_src,
        HashMap::new(),
        vec![json!({"n": 3}), json!({"n": 0})],
    );
    {
        let compiled = compile_lisp_workflow(
            loop_src,
            &HashMap::new(),
            LispCompileOptions {
                output_dir: tmp.path().join("build_loop_expected"),
                runtime_components_dir: runtime_dir.clone(),
                agents_dirs: agents_dirs.clone(),
                workflow_id: "loop_expected".to_string(),
                tenant_id: "diff-test".to_string(),
                version: 1,
                track_events: false,
                stdlib: Some(DirectStdlibMode::Fused),
            },
        )
        .expect("compile the loop");
        let prepared = rt
            .block_on(executor.prepare_path(&compiled.binary_path))
            .expect("prepare the loop");
        for (input, expected) in [
            (json!({"n": 3}), json!({"acc": [0, 10, 20], "i": 3})),
            (json!({"n": 0}), json!({"acc": [], "i": 0})),
        ] {
            let spec = WorkflowRunSpec {
                trusted_tenant: Some("diff-test".to_string()),
                trusted_instance: Some("inst-loop-expected".to_string()),
                env: HashMap::new(),
                stderr: None,
                timeout: Duration::from_secs(15),
                cancel: None,
                limits: WorkflowLimits::default(),
                runtime: Some(Arc::new(CallWithNoRun::default())),
            };
            let res = rt.block_on(executor.execute_prepared_invoke(
                &prepared,
                spec,
                serde_json::to_vec(&input).unwrap(),
            ));
            let InvokeExit::Completed(bytes) = res.exit else {
                panic!("the loop must complete: {:?}", res.exit);
            };
            let got: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(got, expected, "loop over {input}");
        }
    }

    // A failed future fails where it is read: a `try` around the read catches it, the
    // other futures keep their values, and one never read fails nothing.
    let futures_fail_src = r#"(ns diff.futures-fail
             (:require [runtara.core :as wf]
                       [common.testkit :as testkit]))

           (def config {:name "Futures fail"})

           (defn run [data]
             (let [a       (future (testkit/calculate {:expression "1/0" :variables {}}))
                   b       (future (testkit/return-input-string {:value "b"}))
                   _unread (future (testkit/calculate {:expression "2/0" :variables {}}))
                   caught  (try (fn [] @a) (fn [err] (:code err)))]
               {:caught caught :b @b}))"#;
    run_differential(
        "futures_fail",
        futures_fail_src,
        HashMap::new(),
        vec![json!({})],
    );
    {
        let compiled = compile_lisp_workflow(
            futures_fail_src,
            &HashMap::new(),
            LispCompileOptions {
                output_dir: tmp.path().join("build_futures_fail_expected"),
                runtime_components_dir: runtime_dir.clone(),
                agents_dirs: agents_dirs.clone(),
                workflow_id: "futures_fail_expected".to_string(),
                tenant_id: "diff-test".to_string(),
                version: 1,
                track_events: false,
                stdlib: Some(DirectStdlibMode::Fused),
            },
        )
        .expect("compile the failing futures");
        let prepared = rt
            .block_on(executor.prepare_path(&compiled.binary_path))
            .expect("prepare the failing futures");
        let spec = WorkflowRunSpec {
            trusted_tenant: Some("diff-test".to_string()),
            trusted_instance: Some("inst-futures-fail-expected".to_string()),
            env: HashMap::new(),
            stderr: None,
            timeout: Duration::from_secs(15),
            cancel: None,
            limits: WorkflowLimits::default(),
            runtime: Some(Arc::new(CallWithNoRun::default())),
        };
        let res = rt.block_on(executor.execute_prepared_invoke(
            &prepared,
            spec,
            serde_json::to_vec(&json!({})).unwrap(),
        ));
        let InvokeExit::Completed(bytes) = res.exit else {
            panic!("the failing futures must complete: {:?}", res.exit);
        };
        let got: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(got, json!({"caught": "CAPABILITY_ERROR", "b": "b"}));
    }

    // `future` and `@`: the futures run as one parallel block, each read by its name.
    let futures_src = r#"(ns diff.futures
             (:require [runtara.core :as wf]
                       [common.testkit :as testkit]))

           (def config {:name "Futures"})

           (defn run [data]
             (let [a (future (testkit/return-input-string {:value (:x data)}))
                   b (future (testkit/return-input-string {:value "b"}))]
               {:a @a :b @b}))"#;
    run_differential(
        "futures",
        futures_src,
        HashMap::new(),
        vec![json!({"x": "first"})],
    );
    {
        let compiled = compile_lisp_workflow(
            futures_src,
            &HashMap::new(),
            LispCompileOptions {
                output_dir: tmp.path().join("build_futures_expected"),
                runtime_components_dir: runtime_dir.clone(),
                agents_dirs: agents_dirs.clone(),
                workflow_id: "futures_expected".to_string(),
                tenant_id: "diff-test".to_string(),
                version: 1,
                track_events: false,
                stdlib: Some(DirectStdlibMode::Fused),
            },
        )
        .expect("compile the futures");
        let prepared = rt
            .block_on(executor.prepare_path(&compiled.binary_path))
            .expect("prepare the futures");
        let spec = WorkflowRunSpec {
            trusted_tenant: Some("diff-test".to_string()),
            trusted_instance: Some("inst-futures-expected".to_string()),
            env: HashMap::new(),
            stderr: None,
            timeout: Duration::from_secs(15),
            cancel: None,
            limits: WorkflowLimits::default(),
            runtime: Some(Arc::new(CallWithNoRun::default())),
        };
        let res = rt.block_on(executor.execute_prepared_invoke(
            &prepared,
            spec,
            serde_json::to_vec(&json!({"x": "first"})).unwrap(),
        ));
        let InvokeExit::Completed(bytes) = res.exit else {
            panic!("the futures must complete: {:?}", res.exit);
        };
        let got: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(got, json!({"a": "first", "b": "b"}));
    }

    // Case 1: Hierarchical (:require ...) calling real common/testkit.wasm + ad-hoc premium/crypto.wasm
    run_differential(
        "hierarchical_agents",
        r#"(ns diff.hash-echo
             (:require [runtara.core :as wf]
                       [common.testkit :as testkit]
                       [premium.crypto :as crypto]))

           (def config
             {:name "Hash Echo"
              :inputs {:msg {:type :string :required true}}})

           (defn run [data]
             (let [echoed (testkit/return-input-string {:value (:msg data)})
                   digest (crypto/hash {:data echoed :algorithm "sha256"})]
               {:echoed echoed
                :hash   (:hash digest)
                :algo   (:algorithm digest)}))"#,
        HashMap::new(),
        vec![
            json!({"msg": "Hello World"}),
            json!({"msg": "Runtara Lisp"}),
        ],
    );

    // Case 2: Branching cond + multi-arity `<=` + `contains? #{...}` + bare-default `case` + `if` + `fail`
    run_differential(
        "branching_pricing",
        r#"(ns diff.tier-pricing
             (:require [runtara.core :as wf]))

           (def config
             {:name "Tier Pricing"
              :inputs {:status {:type :string :required true}
                       :amount {:type :number :required true}}})

           (defn run [data]
             (let [tier (cond
                          (>= (:amount data) 1000) "enterprise"
                          (<= 100 (:amount data) 999) "pro"
                          :else "starter")]
               (case (:status data)
                 "paid" (if (= tier "enterprise")
                          {:tier tier :discount 0.2}
                          {:tier tier :discount 0.05})
                 "pending" {:tier tier :discount 0.0}
                 (fail {:category :permanent
                           :code "INVALID_STATUS"
                           :message "Bad status"
                           :id "bad-status"}))))"#,
        HashMap::new(),
        vec![
            json!({"status": "paid", "amount": 1500}),
            json!({"status": "paid", "amount": 250}),
            json!({"status": "pending", "amount": 20}),
            json!({"status": "cancelled", "amount": 20}),
        ],
    );

    // Case 3: fan-out with `future` and `@`
    run_differential(
        "parallel_fanout",
        r#"(ns diff.parallel-hash
             (:require [runtara.core :as wf]
                       [common.testkit :as testkit]
                       [premium.crypto :as crypto]))

           (def config
             {:name "Parallel Hash"
              :inputs {:text {:type :string :required true}}})

           (defn run [data]
             (let [echoed (future (testkit/return-input-string {:value (:text data)})) digest (future (crypto/hash {:data (:text data) :algorithm "sha256"}))]
               {:echoed @echoed :sha256 (:hash @digest)}))"#,
        HashMap::new(),
        vec![json!({"text": "fanout-check"})],
    );

    // Case 4: Embedded child workflow via `(:require [workflow.hash-child :as hash-child])` -> `(hash-child/run ...)`
    let mut children = HashMap::new();
    children.insert(
        "hash-child".to_string(),
        r#"(ns workflow.hash-child
             (:require [premium.crypto :as crypto]))

           (def config
             {:name "Hash Child"
              :inputs {:value {:type :string :required true}}})

           (defn run [data]
             (let [d (crypto/hash {:data (:value data) :algorithm "sha256"})]
               {:digest (:hash d)}))"#
            .to_string(),
    );
    run_differential(
        "embed_workflow_require",
        r#"(ns diff.parent-with-child
             (:require [common.testkit :as testkit]
                       [workflow.hash-child :as hash-child]))

           (def config
             {:name "Parent With Child"
              :inputs {:input {:type :string :required true}}})

           (defn run [data]
             (let [norm  (testkit/return-input-string {:value (:input data)})
                   child (hash-child/run {:value norm})]
               {:input norm :childDigest (:digest child)}))"#,
        children,
        vec![json!({"input": "child-test"})],
    );

    // Case 5: `mapv` + `(vec (map-indexed ...))` shorthands invoking premium/crypto.wasm per item
    run_differential(
        "split_hash_items",
        r#"(ns diff.split-hash
             (:require [premium.crypto :as crypto]))

           (def config
             {:name "Split Hash"
              :inputs {:items {:type :array :required true}}})

           (defn run [data]
             (let [hashes  (mapv (fn [item]
                                   (let [d (crypto/hash {:data item :algorithm "sha256"})]
                                     {:item item :hash (:hash d)}))
                                 (:items data))
                   indexed (vec (map-indexed (fn [idx item]
                                               {:idx idx :item item})
                                             (:items data)))]
               {:hashes hashes :indexed indexed}))"#,
        HashMap::new(),
        vec![json!({"items": ["alpha", "beta"]})],
    );

    // Case 6: Direct input destructuring `[{:keys [...]}]` + `defn-` helper + `->` + `if-let` + `first` + `second` + `#(...)`
    run_differential(
        "lisp_native_features",
        r#"(ns diff.lisp-native
             (:require [runtara.core :as wf]))

           (def config
             {:name "Lisp Native Features"
              :variables {:env {:type :string :value "prod"}}
              :inputs {:country {:type :string :required true}
                       :customer {:type :object}
                       :orders {:type :array :required true}}})

           (defn- na-country? [c]
             (contains? #{"US" "CA"} c))

           (defn- eligible? [o]
             (and (:active o) (<= 1 (:qty o) 100)))

           (defn run [{:keys [country customer orders]} {:keys [variables]}]
             (let [cust-name (-> customer :profile :name)
                   region    (cond
                               (na-country? country) "NA"
                               :else "INTL")
                   active    (filter :active orders)
                   eligible  (filter eligible? orders)
                   paid      (filter #(= (:status %) "paid") orders)
                   first-id  (-> active first :id)
                   second-id (-> active second :id)]
               (if-let [name cust-name]
                 {:region region
                  :customer name
                  :env (:env variables)
                  :firstId first-id
                  :secondId second-id
                  :eligible eligible
                  :paid paid}
                 {:region "ANON"
                  :customer "guest"
                  :env (:env variables)
                  :firstId first-id
                  :secondId second-id
                  :eligible eligible
                  :paid paid})))"#,
        HashMap::new(),
        vec![
            json!({
                "country": "US",
                "customer": {"profile": {"name": "Ada"}},
                "orders": [
                    {"id": "o1", "active": true,  "status": "paid", "qty": 5},
                    {"id": "o2", "active": false, "status": "open", "qty": 10},
                    {"id": "o3", "active": true,  "status": "open", "qty": 50}
                ]
            }),
            json!({
                "country": "DE",
                "orders": [
                    {"id": "o9", "active": true, "status": "paid", "qty": 200}
                ]
            }),
        ],
    );

    // Case 7: Direct WASM pure-ops — map/vector transforms, arithmetic, update, inline `if` in maps,
    // arithmetic inside `filter` predicates, scalar `mapv inc`, and `{:keys [...]}` on computed maps!
    run_differential(
        "direct_wasm_pure_ops",
        r#"(ns diff.pure-ops
             (:require [runtara.core :as wf]))

           (def config
             {:name "Direct WASM Pure Ops"
              :inputs {:order {:type :object :required true}
                       :items {:type :array :required true}
                       :nums {:type :array :required true}
                       :extra {:type :object :required true}}})

           (defn- line-total [item]
             (* (:price item) (:qty item)))

           (defn run [{:keys [order items nums extra]}]
             (let [subtotal (* (:price order) (:qty order))
                   half     (/ subtotal 2.0)
                   exactDiv (/ 12 3)
                   q        (quot -10 3)
                   m        (mod -10 3)
                   r        (rem -10 3)
                   bounded  (min (max subtotal 50) 500)
                   enriched (-> order
                                (dissoc :internal)
                                (assoc :subtotal subtotal :half half)
                                (update :count inc)
                                (update :score + 10)
                                (update :tags conj "verified")
                                (update :bonus #(* % 2))
                                (merge extra))
                   {:keys [subtotal count]} enriched
                   big      (filter #(> (line-total %) 50) items)
                   big-ids  (mapv :id big)
                   bumped   (mapv inc nums)
                   merged-v (concat bumped [99 100])
                   summary  (select-keys enriched [:id :subtotal :count :tier])]
               {:enriched enriched
                :summary summary
                :destructured {:subtotal subtotal :count count}
                :bigIds big-ids
                :bigCount (count big)
                :bumped bumped
                :mergedVec merged-v
                :keys (keys {:a 1 :b 2 :c 3})
                :vals (vals {:a 1 :b 2 :c 3})
                :math {:exactDiv exactDiv
                       :sum (+ 1 2 3 4)
                       :diff (- 20 5 3)
                       :neg (- 7)
                       :dec (dec 10)
                       :quot q
                       :mod m
                       :rem r
                       :bounded bounded}
                :discount (if (>= subtotal 100) 0.2 0.05)
                :label (str "total=" subtotal)}))"#,
        HashMap::new(),
        vec![
            json!({
                "order": {"id": "o-100", "price": 25, "qty": 5, "count": 2, "score": 15, "bonus": 3, "tags": ["new"], "internal": "secret"},
                "extra": {"tier": "vip"},
                "items": [
                    {"id": "a", "price": 10, "qty": 2},
                    {"id": "b", "price": 30, "qty": 3},
                    {"id": "c", "price": 60, "qty": 1}
                ],
                "nums": [1, 2, 3]
            }),
            json!({
                "order": {"id": "o-200", "price": 10, "qty": 2, "count": 0, "score": 0, "bonus": 5, "tags": [], "internal": "drop"},
                "extra": {"tier": "starter"},
                "items": [
                    {"id": "x", "price": 5, "qty": 2}
                ],
                "nums": [10]
            }),
        ],
    );

    // Case 8: Pure-core completion — `assoc-in`, `update-in`, `reduce`, `sort-by`, `distinct`,
    // `take`/`drop`/`last`/`rest`/`nth`/`reverse`/`flatten`/`mapcat`/`some`/`every?`,
    // `runtara.string` (`trim`/`lower-case`/`upper-case`/`join`/`split`/`replace`/`blank?`),
    // math predicates (`abs`/`zero?`/`pos?`/`neg?`/`even?`/`odd?`/`int`/`double`),
    // `some->`/`some->>`/`cond->`, vector destructuring + `:or` defaults, and pure `mapv` inline!
    run_differential(
        "pure_core_completion",
        r#"(ns diff.pure-core
             (:require [runtara.string :as str]))

           (def config {:name "Pure Core Completion"})

           (defn- clean-tags [raw]
             (->> (str/split raw #",")
                  (mapv str/trim)
                  (filter #(not (str/blank? %)))
                  (mapv str/lower-case)
                  distinct))

           (defn run [{:keys [order items rawTags limit] :or {limit 2}}]
             (let [updated  (-> order
                                (assoc-in [:shipping :cost] 12)
                                (update-in [:shipping :carrier] str/upper-case)
                                (cond-> (:expedited order) (assoc-in [:shipping :priority] "high")))
                   sorted   (sort-by :price items)
                   [cheapest & others] sorted
                   tags     (clean-tags rawTags)
                   total    (reduce (fn [acc it] (+ acc (* (:price it) (:qty it)))) 0 items)
                   sum-qty  (reduce + (mapv :qty items))
                   skus     (mapcat (fn [it] [(:sku it) (str/lower-case (:sku it))]) sorted)
                   has-vip  (some #{"vip" "enterprise"} tags)
                   all-pos  (every? #(pos? (:qty %)) items)
                   maybe-zip (some-> order :shipping :zip str/trim)
                   flags    {:abs (abs -15)
                             :zero (zero? 0)
                             :neg (neg? -3)
                             :even (even? 8)
                             :odd (odd? 7)
                             :intVal (int 3.9)
                             :dblVal (double 4)}]
               {:updated updated
                :cheapest (:sku cheapest)
                :othersCount (count others)
                :lastSku (:sku (last sorted))
                :restCount (count (rest sorted))
                :secondSku (:sku (nth sorted 1 {:sku "none"}))
                :topTags (take limit tags)
                :droppedTags (drop 1 tags)
                :joinedTags (str/join " | " tags)
                :replaced (str/replace "a-b-a" "a" "z")
                :revPrices (reverse (mapv :price sorted))
                :flat (flatten [[1 [2 3]] 4])
                :skus skus
                :hasVip has-vip
                :allPos all-pos
                :maybeZip maybe-zip
                :total total
                :sumQty sum-qty
                :inlineIds (mapv :sku items)
                :indexed (vec (map-indexed (fn [i it] {:i i :sku (:sku it)}) sorted))
                :flags flags}))"#,
        HashMap::new(),
        vec![
            json!({
                "order": {"shipping": {"cost": 5, "carrier": "ups", "zip": " 10001 "}, "expedited": true},
                "rawTags": " VIP , new, , vip, Rush ,",
                "items": [
                    {"sku": "B-2", "price": 30, "qty": 2},
                    {"sku": "A-1", "price": 10, "qty": 3},
                    {"sku": "C-3", "price": 20, "qty": 1}
                ]
            }),
            json!({
                "order": {"shipping": {"cost": 0, "carrier": "dhl"}, "expedited": false},
                "rawTags": "standard",
                "limit": 1,
                "items": [
                    {"sku": "Z-9", "price": 50, "qty": 1}
                ]
            }),
        ],
    );
}

#[test]
fn workflows_give_their_recorded_results_in_the_repl_and_compiled() {
    let tmp = TempDir::new().unwrap();

    // Workflow 1: Pricing with cond, multi-arity `<=`, `contains? #{...}`, `case`, `if`
    let pricing_src = r#"(ns demo.pricing
  (:require [runtara.core :as wf]))

(def config {:name "Pricing"})

(defn run [data]
  (let [tier (cond
               (>= (:amount data) 1000) "enterprise"
               (<= 100 (:amount data) 999) "pro"
               :else "starter")]
    (case (:status data)
      "paid" (if (contains? #{"US" "CA"} (:country data))
               (if (= tier "enterprise")
                 {:tier tier :region "NA" :discount 0.2}
                 {:tier tier :region "NA" :discount 0.05})
               {:tier tier :region "INTL" :discount 0.0})
      "pending" {:tier tier :region "HOLD" :discount 0.0}
      (fail {:category :permanent :code "BAD_STATUS" :message "Unknown status" :id "bad"}))))"#;

    // Workflow 2: Full orchestration using `defn-`, keyword fns, `->`/`->>`, `if-let`, `when-let`,
    // `first`/`second`, `#(...)`, `mapv`, `vec+map-indexed`, `future`, `loop`, `try`,
    // `fail`, `wf/set-state`, `wf/get-state`, `wf/log`, `filter`, `group-by`, `runtara.string`
    let orch_src = r#"(ns demo.orchestration
  (:require [runtara.core :as wf]
            [runtara.string :as str]))

(def config
  {:name "Orchestration"
   :state {:stage {:type :string}}})

(defn- ord-item? [x]
  (and (:active x) (str/starts-with? (:id x) "ord-")))

(defn run [data]
  (let [_       (wf/log :info (str "start " (:tag data)) {:id "log-start"})
        _       (wf/set-state {:stage "running"} {:id "st-set"})
        st      (wf/get-state)
        active  (filter ord-item? (:items data))
        ids     (->> (:items data)
                     (filter :active)
                     (filter #(str/starts-with? (:id %) "ord-"))
                     (mapv :id))
        grouped (group-by :tier (:items data))
        mapped  (vec (map-indexed (fn [idx item] {:id (:id item) :idx idx}) active))
        firstId (-> active first :id)
        secondId (-> active second :id)
        note    (if-let [label (-> data :meta :label)]
                  (str "lbl:" label)
                  "none")
        bonus   (when-let [tag (:tag data)]
                  (str "ok:" tag))
        counted (loop [prev nil i 0] (let [_ (wf/log :info "tick")] (if (and (< i 5) (< i 3) (not= (:done prev) true)) (recur {:iter i :hadPrev (some? prev)} (inc i)) prev)))
        left (future (try
                             (fn [] (fail {:category :transient :code "RETRY_ME" :message "flaky"}))
                             (fn [err]
                               (cond
                                 (= (:category err) "transient") {:recovered (:code err)}
                                 :else (fail {:category :permanent :code "FATAL" :message (:message err)}))))) right (future {:count (count mapped) :stage (:stage st)})]
    {:ids ids
     :grouped grouped
     :mapped mapped
     :firstId firstId
     :secondId secondId
     :note note
     :bonus bonus
     :counted counted
     :left @left
     :right @right}))"#;

    // Workflow 3 + Child: Multi-file `(:require [workflow.tag-child :as tag-child])` -> `(tag-child/run ...)`
    // With `(defn run [data] ...)`, `(tag-child/run {:label ...})` executes across files with no
    // `{:data ...}` wrapper glue.
    let child_src = r#"(ns workflow.tag-child)

(def config {:name "Tag Child"})

(defn run [data]
  {:tagged (str "tag:" (:label data))})"#;

    let parent_src = r#"(ns demo.parent-child
  (:require [workflow.tag-child :as tag-child]))

(def config {:name "Parent Child"})

(defn run [data]
  (let [res (tag-child/run {:label (:label data)})]
    {:result res}))"#;

    // Workflow 4: Direct WASM pure-ops (map/vector transforms + arithmetic + update + inline `if`)
    let pure_ops_src = r#"(ns demo.pure-ops)

(def config {:name "Pure Ops"})

(defn- line-total [item]
  (* (:price item) (:qty item)))

(defn run [{:keys [order items nums extra]}]
  (let [subtotal (* (:price order) (:qty order))
        enriched (-> order
                     (dissoc :internal)
                     (assoc :subtotal subtotal :half (/ subtotal 2.0))
                     (update :count inc)
                     (update :score + 5)
                     (update :tags conj "ok")
                     (merge extra))
        big      (filter #(> (line-total %) 50) items)
        big-ids  (mapv :id big)
        bumped   (mapv inc nums)]
    {:enriched enriched
     :summary (select-keys enriched [:id :subtotal :count :tier])
     :bigIds big-ids
     :bumped bumped
     :combined (concat nums [99])
     :keys (keys {:a 1 :b 2 :c 3})
     :vals (vals {:a 1 :b 2 :c 3})
     :math {:exact (/ 12 3)
            :quot (quot -10 3)
            :mod (mod -10 3)
            :rem (rem -10 3)
            :min (min 9 2 7)
            :max (max 9 2 7)
            :dec (dec 10)
            :diff (- 20 5 3)}
     :discount (if (>= subtotal 100) 0.2 0.05)}))"#;

    // Workflow 5: Pure-core completion workflow (`assoc-in`, `update-in`, `reduce`, `sort-by`,
    // `distinct`, `take`/`drop`/`last`/`rest`/`nth`/`reverse`/`flatten`/`mapcat`/`some`/`every?`,
    // `runtara.string`, math predicates, `some->`/`some->>`/`cond->`, vector destructuring + `:or`,
    // and inline pure `mapv` inside `defn-` and return maps).
    let invoice_src = r#"(ns demo.invoice-summary
  (:require [runtara.string :as str]))

(def config {:name "Invoice Summary"})

(defn- clean-tags [raw]
  (->> (str/split raw #",")
       (mapv str/trim)
       (filter #(not (str/blank? %)))
       (mapv str/lower-case)
       distinct))

(defn run [{:keys [order items rawTags limit] :or {limit 2}}]
  (let [updated   (-> order
                      (assoc-in [:shipping :cost] 12)
                      (update-in [:shipping :carrier] str/upper-case)
                      (cond-> (:expedited order) (assoc-in [:shipping :priority] "high")))
        sorted    (sort-by :price items)
        [cheapest & others] sorted
        tags      (clean-tags rawTags)
        total     (reduce (fn [acc it] (+ acc (* (:price it) (:qty it)))) 0 items)
        sum-qty   (reduce + (mapv :qty items))
        skus      (mapcat (fn [it] [(:sku it) (str/lower-case (:sku it))]) sorted)
        has-vip   (some #{"vip" "enterprise"} tags)
        all-pos   (every? #(pos? (:qty %)) items)
        maybe-zip (some-> order :shipping :zip str/trim)
        split-lim (str/split "a,b,c," #"," -1)
        split-2   (str/split "a,b,c" #"," 2)
        split-ws  (str/split "x  y\tz" #"\s+")]
    {:updated updated
     :cheapest (:sku cheapest)
     :othersCount (count others)
     :lastSku (:sku (last sorted))
     :restCount (count (rest sorted))
     :secondSku (:sku (nth sorted 1 {:sku "none"}))
     :topTags (take limit tags)
     :droppedTags (drop 1 tags)
     :joinedTags (str/join " | " tags)
     :replaced (str/replace "a-b-a" "a" "z")
     :splitLim split-lim
     :split2 split-2
     :splitWs split-ws
     :revPrices (reverse (mapv :price sorted))
     :flat (flatten [[1 [2 3]] 4])
     :skus skus
     :hasVip has-vip
     :allPos all-pos
     :maybeZip maybe-zip
     :total total
     :sumQty sum-qty
     :inlineIds (mapv :sku items)
     :indexed (vec (map-indexed (fn [i it] {:i i :sku (:sku it)}) sorted))
     :math {:abs (abs -15)
            :zero (zero? 0)
            :neg (neg? -3)
            :even (even? 8)
            :odd (odd? 7)
            :intVal (int 3.9)
            :dblVal (double 4)}}))"#;

    // Workflow 6: values crossing every durable boundary. Each crossing is the JSON round trip
    // (`wf/boundary` in the shim): a keyword stored in state comes back a string, a set a
    // vector in hash order, map keys keywords in code-point order.
    let boundaries_src = r#"(ns demo.boundaries
  (:require [runtara.core :as wf]))

(def config {:name "Boundaries" :state {:stage {:type :string} :tags {:type :array}}})

(defn run [data]
  (let [_        (wf/set-state {:stage :shipped :tags #{"b" "a" "c"}} {:id "save"})
        st       (wf/get-state)
        per-item (map-indexed (fn [idx item] {:kind (:kind item) :pos idx :tags (vec (sort (distinct (:tags item))))}) (:items data))
        looped   (loop [_prev nil i 0] (let [_ (wf/log :info "tick")] (if (and (< i 3) (< i 2)) (recur (let [prev _prev] {:last i :seen (conj (vec (:seen prev)) "step")}) (inc i)) _prev)))
        z        (future #{3 1 2})
        a        (future {:x/y 1})
        par      {:z @z :a @a}
        ;; Values handed from one step to the next keep what JSON would lose.
        nested   (let [_ (wf/log :info "n")] {:z #{3 1 2} :a :kw :l (map inc [1 2]) :v [:x]})
        group    (let [g (future (let [_ (wf/log :info "g")] {:z :zz :a #{1}}))
                       h (future (map identity [:h]))]
                   {:z @g :a @h})
        grown    (loop [acc {:z 1} i 0]
                   (let [_ (wf/log :info "t")]
                     (if (< i 2) (recur (assoc acc (keyword (str "k" i)) #{i}) (inc i)) acc)))
        spl      (mapv (fn [x] (let [_ (wf/log :info "s")] {:x x :s #{x} :k :kk})) #{3 1 2})
        pm       (pmap (fn [x] (let [_ (wf/log :info "p")] x)) [1 2])
        mi       (map-indexed (fn [i x] (let [_ (wf/log :info "m")] [i x])) [:a])
        ;; Futures: a step after them runs alongside, a failure surfaces only at `@`.
        fut-ok   (future (let [_ (wf/log :info "f")] #{1}))
        fut-bad  (future (fail {:category :permanent :code "FUT" :message "bad"}))
        _unread  (future (fail {:category :permanent :code "UNREAD" :message "never read"}))
        between  (let [_ (wf/log :info "between")] :kw)
        caught   (try (fn [] @fut-bad) (fn [err] (:code err)))
        ;; A failure before the end of a try's body ends the body there.
        nontail  (try (fn [] (let [_ (when (:z data) (fail {:category :permanent :code "NT" :message "x"}))] 1))
                         (fn [err] (:code err)))
        ;; Each try keeps the error it caught, whatever fails after it.
        t1       (try (fn [] (fail {:category :permanent :code "T1" :message "a"})) (fn [err] (:code err)))
        t2       (try (fn [] (fail {:category :permanent :code "T2" :message "b"})) (fn [err] (:code err)))]
    {:stageIsShipped (= (:stage st) :shipped)
     :stage (:stage st)
     :tags (:tags st)
     :kinds (mapv :kind per-item)
     :itemTags (mapv :tags per-item)
     :looped looped
     :parKeys (keys par)
     :par par
     :nestedKeys (keys nested)
     :nestedTypes [(set? (:z nested)) (string? (:a nested)) (vector? (:l nested)) (string? (first (:v nested)))]
     :groupKeys (keys group)
     :groupTypes [(string? (:z (:z group))) (set? (:a (:z group))) (vector? (:a group)) (string? (first (:a group)))]
     :grownKeys (keys grown)
     :grownSet (set? (:k0 grown))
     :splOrder (mapv :x spl)
     :splTypes (mapv (fn [r] [(set? (:s r)) (string? (:k r)) (keys r)]) spl)
     :futures [(set? @fut-ok) (string? between) caught nontail]
     :tries [t1 t2]
     :splitKinds [(vector? pm) (vector? mi) (vector? spl) (string? (second (first mi)))]
     :keysOfData (keys data)}))"#;

    let pricing_input = json!({"status": "paid", "amount": 250, "country": "US"});
    let orch_input = json!({
        "tag": "batch-1",
        "meta": {"label": "vip"},
        "items": [
            {"id": "ord-1", "active": true,  "tier": "gold"},
            {"id": "tmp-2", "active": true,  "tier": "silver"},
            {"id": "ord-3", "active": false, "tier": "gold"},
            {"id": "ord-4", "active": true,  "tier": "gold"}
        ]
    });
    let parent_input = json!({"label": "hello-child"});
    let pure_ops_input = json!({
        "order": {"id": "o-1", "price": 25, "qty": 5, "count": 2, "score": 10, "tags": ["a"], "internal": "x"},
        "extra": {"tier": "vip"},
        "items": [
            {"id": "i1", "price": 10, "qty": 2},
            {"id": "i2", "price": 30, "qty": 3}
        ],
        "nums": [1, 2, 3]
    });
    let boundaries_input = json!({
        "z": 1,
        "items": [
            {"kind": "box", "tags": ["x", "y", "x"]},
            {"kind": "bag", "tags": []}
        ],
        "a": 2
    });
    let invoice_input = json!({
        "order": {"shipping": {"cost": 5, "carrier": "ups", "zip": " 10001 "}, "expedited": true},
        "rawTags": " VIP , new, , vip, Rush ,",
        "items": [
            {"sku": "B-2", "price": 30, "qty": 2},
            {"sku": "A-1", "price": 10, "qty": 3},
            {"sku": "C-3", "price": 20, "qty": 1}
        ]
    });

    // 2. Runtara Linked-WASM REPL baseline

    // 2. Runtara Linked-WASM REPL baseline
    let Some(runtime_dir) = find_runtime_components_dir() else {
        eprintln!("SKIPPED: prebuilt runtara_workflow_stdlib.wasm not found");
        return;
    };
    let rt_baseline = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut repl_exec = WasmReplExecutor::new(
        rt_baseline.handle().clone(),
        Vec::new(),
        Some(runtime_dir.clone()),
        None,
    )
    .expect("init WasmReplExecutor");
    repl_exec.register_child_source("tag-child", child_src);
    let interp_pricing = repl_exec
        .eval_workflow_source(
            pricing_src,
            pricing_input.clone(),
            &BTreeMap::new(),
            None,
            false,
        )
        .expect("eval pricing")
        .value;
    let interp_orch = repl_exec
        .eval_workflow_source(orch_src, orch_input.clone(), &BTreeMap::new(), None, false)
        .expect("eval orch")
        .value;
    let interp_parent = repl_exec
        .eval_workflow_source(
            parent_src,
            parent_input.clone(),
            &BTreeMap::new(),
            None,
            false,
        )
        .expect("eval parent")
        .value;
    let interp_pure_ops = repl_exec
        .eval_workflow_source(
            pure_ops_src,
            pure_ops_input.clone(),
            &BTreeMap::new(),
            None,
            false,
        )
        .expect("eval pure_ops")
        .value;
    let interp_invoice = repl_exec
        .eval_workflow_source(
            invoice_src,
            invoice_input.clone(),
            &BTreeMap::new(),
            None,
            false,
        )
        .expect("eval invoice")
        .value;
    let interp_boundaries = repl_exec
        .eval_workflow_source(
            boundaries_src,
            boundaries_input.clone(),
            &BTreeMap::new(),
            None,
            false,
        )
        .expect("eval boundaries")
        .value;
    assert_eq!(
        interp_boundaries["stageIsShipped"],
        json!(true),
        "a keyword stored in state is its string: {interp_boundaries}"
    );

    // 3. Each workflow gives its recorded result.
    // `UPDATE_RECORDED_RESULTS=1` rewrites the fixture with what the REPL gives now (after a
    // deliberate change of behaviour; review the diff).
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/recorded_results.json");
    let current = json!({
        "pricing": interp_pricing,
        "orch": interp_orch,
        "parent": interp_parent,
        "pureOps": interp_pure_ops,
        "invoice": interp_invoice,
        "boundaries": interp_boundaries,
    });
    if std::env::var_os("UPDATE_RECORDED_RESULTS").is_some() {
        std::fs::write(
            &fixture,
            serde_json::to_string_pretty(&current).unwrap() + "\n",
        )
        .unwrap();
    }
    let recorded: Value =
        serde_json::from_str(&std::fs::read_to_string(&fixture).expect("read recorded results"))
            .unwrap();
    for (label, got) in [
        ("pricing", &interp_pricing),
        ("orch", &interp_orch),
        ("parent", &interp_parent),
        ("pureOps", &interp_pure_ops),
        ("invoice", &interp_invoice),
        ("boundaries", &interp_boundaries),
    ] {
        assert_eq!(
            got, &recorded[label],
            "{label}: REPL result != recorded result"
        );
    }

    // 4. Compiled `workflow.wasm` gives the REPL's result on pricing, pure-ops and
    // invoice-summary.
    if let Some(runtime_dir) = find_runtime_components_dir() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let engine = build_engine(&EngineConfig::default()).unwrap();
        spawn_epoch_ticker(Arc::clone(&engine));
        let executor = WorkflowExecutor::new(engine).unwrap();

        for (label, src, input, expected) in [
            ("pricing_4way", pricing_src, &pricing_input, &interp_pricing),
            (
                "pure_ops_4way",
                pure_ops_src,
                &pure_ops_input,
                &interp_pure_ops,
            ),
            (
                "invoice_summary_4way",
                invoice_src,
                &invoice_input,
                &interp_invoice,
            ),
        ] {
            let compiled = compile_lisp_workflow(
                src,
                &HashMap::new(),
                LispCompileOptions {
                    output_dir: tmp.path().join(format!("build_{label}")),
                    runtime_components_dir: runtime_dir.clone(),
                    agents_dirs: Vec::new(),
                    workflow_id: label.to_string(),
                    tenant_id: "diff-test".to_string(),
                    version: 1,
                    track_events: false,
                    stdlib: Some(DirectStdlibMode::Fused),
                },
            )
            .unwrap_or_else(|e| panic!("compile {label} workflow: {e}"));
            let prepared = rt
                .block_on(executor.prepare_path(&compiled.binary_path))
                .unwrap();
            let wasm_res = rt.block_on(executor.execute_prepared_invoke(
                &prepared,
                WorkflowRunSpec {
                    trusted_tenant: Some("diff-test".to_string()),
                    trusted_instance: Some(format!("inst-{label}")),
                    env: HashMap::new(),
                    stderr: None,
                    timeout: Duration::from_secs(15),
                    cancel: None,
                    limits: WorkflowLimits::default(),
                    runtime: Some(Arc::new(CallWithNoRun::default())),
                },
                serde_json::to_vec(input).unwrap(),
            ));
            let InvokeExit::Completed(bytes) = wasm_res.exit else {
                panic!("{label} WASM failed: {:?}", wasm_res.exit);
            };
            let wasm_val: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                &wasm_val, expected,
                "Compiled WASM ({label}) != Runtara REPL"
            );
            eprintln!("Compiled workflow.wasm: {label} matched the Runtara REPL");
        }
    }
}

#[test]
fn direct_lisp_lowering_emits_zero_dsl39_tables_runs_bind_expr_fused_and_linked_and_publishes_agent()
 {
    let Some(runtime_dir) = find_runtime_components_dir() else {
        eprintln!("SKIPPED: prebuilt runtara_workflow_stdlib.wasm not found");
        return;
    };
    let Some(prebuilt_agents) = find_prebuilt_agents_dir() else {
        eprintln!("SKIPPED: prebuilt WASM agent components not found");
        return;
    };

    let tmp = TempDir::new().unwrap();
    let base_agents = tmp.path().join("agents");
    stage_prefixed_agent_as(&prebuilt_agents, "testkit", &base_agents.join("common"));
    let agents_dirs = vec![base_agents];

    // Compound effectful `(let [chosen (if ... (testkit/...) (testkit/...))] ...)` exercises
    // `DirectRunPlan::BindExpr` (`bind-mapping` WIT) and `CompiledCondition::PureExpr`.
    let src = r#"(ns diff.bind-expr-and-truthiness
  (:require [runtara.core :as wf]
            [common.testkit :as testkit]))

(def config
  {:name "BindExpr And Truthiness"
   :inputs {:msg {:type :string :required true}}})

(defn run [data]
  (let [chosen (if (:flag data)
                 (testkit/return-input-string {:value (str "truthy:" (:msg data))} {:id "t-branch"})
                 (testkit/return-input-string {:value (str "falsy:" (:msg data))} {:id "f-branch"}))
        final  (testkit/return-input-string {:value (str "wrapped:" chosen)} {:id "wrap"})]
    {:chosen chosen :final final}))"#;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let engine = build_engine(&EngineConfig::default()).unwrap();
    spawn_epoch_ticker(Arc::clone(&engine));
    let executor = WorkflowExecutor::new(engine).unwrap();
    executor.set_workflow_stdlib_source(runtara_component_host::stdlib_link::from_dir(
        runtime_dir.clone(),
    ));

    let repl_exec = WasmReplExecutor::new(
        rt.handle().clone(),
        agents_dirs.clone(),
        Some(runtime_dir.clone()),
        None,
    )
    .unwrap();

    // Test both Fused and Linked stdlib modes, and track_events = true!
    for (mode_label, stdlib_mode, track_events) in [
        ("fused_plain", DirectStdlibMode::Fused, false),
        ("fused_tracked", DirectStdlibMode::Fused, true),
        ("linked_plain", DirectStdlibMode::Linked, false),
        ("linked_tracked", DirectStdlibMode::Linked, true),
    ] {
        let build_dir = tmp.path().join(format!("build_{mode_label}"));
        let compiled = compile_lisp_workflow(
            src,
            &HashMap::new(),
            LispCompileOptions {
                output_dir: build_dir.clone(),
                runtime_components_dir: runtime_dir.clone(),
                agents_dirs: agents_dirs.clone(),
                workflow_id: format!("bind_{mode_label}"),
                tenant_id: "diff-test".to_string(),
                version: 1,
                track_events,
                stdlib: Some(stdlib_mode),
            },
        )
        .unwrap_or_else(|e| panic!("{mode_label}: compile failed: {e}"));

        // The way in use writes a manifest, read here. Compiled by the Runtara
        // Lisp compiler there is none (`docs/lisp-module.md`): the compiler's
        // description stands where it does, and the run below is the same.
        if runtara_workflows::lisp_module::LispLowering::current()
            == runtara_workflows::lisp_module::LispLowering::Module
        {
            assert!(compiled.build_dir.join("description.json").exists());
            assert!(!compiled.build_dir.join("manifest.json").exists());
        } else {
            // Verify emitted manifest.json carries ZERO DSL 3.9 Switch/Filter/GroupBy/Edge tables
            // and uses PureExpr conditions + BindExpr step!
            let manifest_path = compiled.build_dir.join("manifest.json");
            let manifest_json: Value =
                serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
            let graph = &manifest_json["graph"];
            assert!(
                graph["filters"].as_array().is_none_or(Vec::is_empty),
                "expected zero DSL 3.9 filters in manifest: {manifest_json}"
            );
            assert!(
                graph["switches"].as_array().is_none_or(Vec::is_empty),
                "expected zero DSL 3.9 switches in manifest: {manifest_json}"
            );
            assert!(
                graph["groupBys"].as_array().is_none_or(Vec::is_empty),
                "expected zero DSL 3.9 groupBys in manifest: {manifest_json}"
            );
            for step in graph["steps"].as_array().unwrap() {
                assert!(
                    step["edges"].as_array().is_none_or(Vec::is_empty),
                    "expected zero DSL 3.9 edges on step: {step}"
                );
            }
            let conditions = graph["conditions"].as_array().unwrap();
            assert!(!conditions.is_empty(), "expected PureExpr condition");
            for cond in conditions {
                assert_eq!(cond["value"]["type"], "pureExpr", "{cond}");
            }
            assert!(
                graph["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s["stepType"] == "BindExpr"),
                "expected BindExpr step for compound effectful let binding: {graph}"
            );
        }

        let prepared = rt
            .block_on(executor.prepare_path(&compiled.binary_path))
            .unwrap_or_else(|e| panic!("{mode_label}: prepare_path failed: {e}"));

        // Test truthiness end-to-end: 0, "", [] are truthy; false, null are falsy!
        for input in [
            json!({"flag": true, "msg": "hi"}),
            json!({"flag": 0, "msg": "zero"}),
            json!({"flag": "", "msg": "empty"}),
            json!({"flag": [], "msg": "vec"}),
            json!({"flag": false, "msg": "no"}),
            json!({"flag": null, "msg": "nil"}),
        ] {
            let expected = repl_exec
                .eval_workflow_source(src, input.clone(), &BTreeMap::new(), None, false)
                .unwrap()
                .value;
            let wasm_res = rt.block_on(executor.execute_prepared_invoke(
                &prepared,
                WorkflowRunSpec {
                    trusted_tenant: Some("diff-test".to_string()),
                    trusted_instance: Some(format!("inst-{mode_label}")),
                    env: HashMap::new(),
                    stderr: None,
                    timeout: Duration::from_secs(15),
                    cancel: None,
                    limits: WorkflowLimits::default(),
                    runtime: Some(Arc::new(CallWithNoRun::default())),
                },
                serde_json::to_vec(&input).unwrap(),
            ));
            let InvokeExit::Completed(bytes) = wasm_res.exit else {
                panic!(
                    "{mode_label} (input={input}) WASM failed: {:?}",
                    wasm_res.exit
                );
            };
            let actual: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                actual, expected,
                "{mode_label} (input={input}): WASM != REPL"
            );
        }
    }

    // Verify WorkflowRole::PublishedAgent direct compilation of a Lisp workflow!
    let pub_dir = tmp.path().join("published_agent");
    let pub_wf = runtara_lisp::parse_workflow(
        r#"(ns demo.pure-agent
  (:require [runtara.core :as wf]))

(def config
  {:name "Pure Published Agent"
   :inputs {:x {:type :integer :required true}}})

(defn run [data]
  {:doubled (* (:x data) 2)})"#,
    )
    .unwrap();
    let pub_out = runtara_workflows::direct_wasm::compile_direct_lisp_workflow(
        runtara_workflows::direct_wasm::DirectLispCompilationInput {
            workflow_id: "pure-agent".to_string(),
            version: 1,
            source_checksum: None,
            workflow: pub_wf,
            child_workflows: Vec::new(),
            agent_id_map: HashMap::new(),
            output_dir: pub_dir,
            track_events: false,
            agent_catalog: None,
            agent_slug: Some("pure-agent".to_string()),
        },
        runtara_workflows::direct_wasm::WorkflowRole::PublishedAgent,
        true,
    )
    .expect("PublishedAgent Lisp compilation should succeed");
    assert!(pub_out.wasm_path.exists());
    assert!(pub_out.workflow_logic_wasm_path.exists());
}
