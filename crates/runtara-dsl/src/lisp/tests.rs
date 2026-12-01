// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Comprehensive test suite and 12-workflow comparison corpus for the strict
//! Runtara Lisp (`feature = "lisp-poc"`).

use std::collections::BTreeMap;

use serde_json::json;

use crate::agent_meta::{AgentCatalog, AgentInfo, CapabilityField, CapabilityInfo, FieldTypeInfo};
use crate::{ErrorCategory, ErrorSeverity, Position, WaitForInstancesMode};

use super::*;

fn sample_catalog() -> AgentCatalog {
    let field = |name: &str, ty: &str, required: bool| CapabilityField {
        name: name.into(),
        display_name: None,
        description: None,
        type_name: ty.into(),
        format: None,
        items: None,
        required,
        default_value: None,
        example: None,
        enum_values: None,
        schema: None,
    };
    let cap = |id: &str, inputs: Vec<CapabilityField>, suspends: bool| CapabilityInfo {
        id: id.into(),
        name: id.into(),
        display_name: None,
        description: None,
        input_type: "Input".into(),
        inputs,
        output: FieldTypeInfo {
            type_name: "object".into(),
            format: None,
            display_name: None,
            description: None,
            fields: None,
            items: None,
            nullable: false,
        },
        has_side_effects: true,
        is_idempotent: false,
        rate_limited: false,
        trusted: false,
        suspends,
        known_errors: vec![],
        tags: vec![],
        workflow_run: None,
    };
    let agent = |id: &str, caps: Vec<CapabilityInfo>| AgentInfo {
        id: id.into(),
        name: id.into(),
        description: "test".into(),
        has_side_effects: true,
        supports_connections: false,
        integration_ids: vec![],
        capabilities: caps,
    };

    AgentCatalog::from_agents(vec![
        agent(
            "hubspot",
            vec![cap("get-order", vec![field("id", "string", true)], false)],
        ),
        agent(
            "warehouse",
            vec![cap("reserve", vec![field("sku", "string", true)], false)],
        ),
        agent(
            "http",
            vec![cap(
                "http-request",
                vec![field("url", "string", true)],
                false,
            )],
        ),
        agent("waiter", vec![cap("park-until", vec![], true)]),
        agent(
            "control",
            vec![cap(
                "start",
                vec![
                    field("workflowId", "string", true),
                    field("runLabel", "string", false),
                ],
                false,
            )],
        ),
        agent("memory", vec![cap("load-memory", vec![], false)]),
        agent(
            "orders",
            vec![cap("get-order", vec![field("id", "string", true)], false)],
        ),
    ])
}

// ============================================================================
// 12-Workflow Benchmark Corpus (Runtara Lisp vs DSL 4.0 JSON)
// ============================================================================

pub(super) struct CorpusEntry {
    pub(super) name: &'static str,
    pub(super) lisp: &'static str,
    dsl4_json: &'static str,
}

pub(super) const CORPUS: &[CorpusEntry] = &[
    CorpusEntry {
        name: "01_linear_agent",
        lisp: r#"(ns corpus.fetch-customer
  (:require [runtara.core :as wf]
            [hubspot :as hubspot]))

(def config
  {:name "Fetch Customer"
   :execution-timeout-ms 30000
   :inputs {:customerId {:type :string :required true}
            :crm {:type :connection :integration "hubspot" :required true}}})

(defn run [data]
  (let [customer (hubspot/get-order
                   {:id (:customerId data)}
                   {:connection (:crm data) :timeout-ms 5000})]
    {:id (:customerId data)
     :name (:name customer)}))"#,
        dsl4_json: r#"{
  "name": "Fetch Customer",
  "executionTimeoutMs": 30000,
  "inputSchema": {
    "customerId": { "type": "string", "required": true },
    "crm": { "type": "connection", "integration": "hubspot", "required": true }
  },
  "entryPoint": "customer",
  "steps": {
    "customer": {
      "stepType": "Agent",
      "agentId": "hubspot",
      "capabilityId": "get-order",
      "connection": { "$type": "reference", "path": "data.crm" },
      "timeoutMs": 5000,
      "inputMapping": {
        "id": { "$type": "reference", "path": "data.customerId" }
      }
    },
    "finish": {
      "stepType": "Finish",
      "output": {
        "id": { "$type": "reference", "path": "data.customerId" },
        "name": { "$type": "reference", "path": "steps.customer.name" }
      }
    }
  },
  "executionPlan": [
    { "from": "customer", "to": "finish" }
  ]
}"#,
    },
    CorpusEntry {
        name: "02_branching_if_case_cond",
        lisp: r#"(ns corpus.tier-pricing
  (:require [runtara.core :as wf]))

(def config
  {:name "Tier Pricing"
   :inputs {:status {:type :string :required true}
            :amount {:type :number :required true}}})

(defn run [data]
  (let [tier (cond
               (>= (:amount data) 1000) "enterprise"
               (and (>= (:amount data) 100) (< (:amount data) 1000)) "pro"
               :else "starter")]
    (case (:status data)
      "paid" (if (= tier "enterprise")
               {:tier tier :discount 0.2}
               {:tier tier :discount 0.05})
      "pending" {:tier tier :discount 0.0}
      (wf/fail {:category :permanent
                :code "INVALID_STATUS"
                :message (str "Unknown status: " (:status data))
                :id "bad-status"}))))"#,
        dsl4_json: r#"{
  "name": "Tier Pricing",
  "inputSchema": {
    "status": { "type": "string", "required": true },
    "amount": { "type": "number", "required": true }
  },
  "entryPoint": "tier",
  "steps": {
    "tier": {
      "stepType": "ValueMap",
      "value": { "$type": "reference", "path": "data.amount" },
      "cases": [
        { "matchType": "RANGE", "match": { "gte": 1000 }, "output": "enterprise" },
        { "matchType": "RANGE", "match": { "gte": 100, "lt": 1000 }, "output": "pro" }
      ],
      "default": "starter"
    },
    "route": {
      "stepType": "Switch",
      "value": { "$type": "reference", "path": "data.status" },
      "cases": [
        { "matchType": "EQ", "match": "paid", "route": "paid" },
        { "matchType": "EQ", "match": "pending", "route": "pending" }
      ]
    },
    "check_ent": {
      "stepType": "Conditional",
      "condition": {
        "op": "EQ",
        "arguments": [{ "$type": "reference", "path": "steps.tier" }, "enterprise"]
      }
    },
    "fin_ent": {
      "stepType": "Finish",
      "output": { "tier": { "$type": "reference", "path": "steps.tier" }, "discount": 0.2 }
    },
    "fin_std": {
      "stepType": "Finish",
      "output": { "tier": { "$type": "reference", "path": "steps.tier" }, "discount": 0.05 }
    },
    "fin_pending": {
      "stepType": "Finish",
      "output": { "tier": { "$type": "reference", "path": "steps.tier" }, "discount": 0.0 }
    },
    "bad_status": {
      "stepType": "Error",
      "category": "permanent",
      "code": "INVALID_STATUS",
      "message": { "$type": "template", "value": "Unknown status: {{ data.status }}" }
    }
  },
  "executionPlan": [
    { "from": "tier", "to": "route" },
    { "from": "route", "to": "check_ent", "kind": "branch", "branch": "paid" },
    { "from": "route", "to": "fin_pending", "kind": "branch", "branch": "pending" },
    { "from": "route", "to": "bad_status", "kind": "branch", "branch": "default" },
    { "from": "check_ent", "to": "fin_ent", "kind": "branch", "branch": "true" },
    { "from": "check_ent", "to": "fin_std", "kind": "branch", "branch": "false" }
  ]
}"#,
    },
    CorpusEntry {
        name: "03_parallel_fanout_join",
        lisp: r#"(ns corpus.parallel-enrichment
  (:require [runtara.core :as wf]
            [hubspot :as hubspot]
            [warehouse :as warehouse]))

(def config
  {:name "Parallel Enrichment"
   :inputs {:orderId {:type :string :required true}}})

(defn run [data]
  (let [order (future (hubspot/get-order {:id (:orderId data)})) stock (future (warehouse/reserve {:sku (:orderId data)}))]
    {:order @order
     :stock @stock}))"#,
        dsl4_json: r#"{
  "name": "Parallel Enrichment",
  "inputSchema": {
    "orderId": { "type": "string", "required": true }
  },
  "entryPoint": "order",
  "steps": {
    "order": {
      "stepType": "Agent",
      "agentId": "hubspot",
      "capabilityId": "get-order",
      "inputMapping": { "id": { "$type": "reference", "path": "data.orderId" } }
    },
    "stock": {
      "stepType": "Agent",
      "agentId": "warehouse",
      "capabilityId": "reserve",
      "inputMapping": { "sku": { "$type": "reference", "path": "data.orderId" } }
    },
    "finish": {
      "stepType": "Finish",
      "output": {
        "order": { "$type": "reference", "path": "steps.order" },
        "stock": { "$type": "reference", "path": "steps.stock" }
      }
    }
  },
  "executionPlan": [
    { "from": "order", "to": "finish" },
    { "from": "stock", "to": "finish" }
  ]
}"#,
    },
    CorpusEntry {
        name: "04_split_nested_and_options",
        lisp: r#"(ns corpus.batch-reserve
  (:require [runtara.core :as wf]
            [warehouse :as warehouse]))

(def config
  {:name "Batch Reserve"
   :inputs {:orders {:type :array :required true}}})

(defn run [data]
  (let [batches ^{:parallelism 4
                   :batch-size 2} (map-indexed (fn [i order] ^{:id "reserve-lines"} (map-indexed (fn [j line] (warehouse/reserve
                          {:sku (:sku line) :orderIdx i :lineIdx j}
                          {:id "reserve-sku"})) (:lines order))) (:orders data))]
    {:results (:items batches)
     :hasFailures (:hasFailures batches)}))"#,
        dsl4_json: r#"{
  "name": "Batch Reserve",
  "inputSchema": {
    "orders": { "type": "array", "required": true }
  },
  "entryPoint": "batches",
  "steps": {
    "batches": {
      "stepType": "Split",
      "value": { "$type": "reference", "path": "data.orders" },
      "parallelism": 4,
      "batchSize": 2,
      "subgraph": {
        "entryPoint": "reserve-lines",
        "steps": {
          "reserve-lines": {
            "stepType": "Split",
            "value": { "$type": "reference", "path": "item.lines" },
            "variables": { "orderIdx": { "$type": "reference", "path": "loop.index" } },
            "subgraph": {
              "entryPoint": "reserve-sku",
              "steps": {
                "reserve-sku": {
                  "stepType": "Agent",
                  "agentId": "warehouse",
                  "capabilityId": "reserve",
                  "inputMapping": {
                    "sku": { "$type": "reference", "path": "item.sku" },
                    "orderIdx": { "$type": "reference", "path": "variables.orderIdx" },
                    "lineIdx": { "$type": "reference", "path": "loop.index" }
                  }
                },
                "finish": {
                  "stepType": "Finish",
                  "output": { "$type": "reference", "path": "steps.reserve-sku" }
                }
              },
              "executionPlan": [{ "from": "reserve-sku", "to": "finish" }]
            }
          },
          "finish": {
            "stepType": "Finish",
            "output": { "$type": "reference", "path": "steps.reserve-lines" }
          }
        },
        "executionPlan": [{ "from": "reserve-lines", "to": "finish" }]
      }
    },
    "finish": {
      "stepType": "Finish",
      "output": {
        "results": { "$type": "reference", "path": "steps.batches.items" },
        "hasFailures": { "$type": "reference", "path": "steps.batches.hasFailures" }
      }
    }
  },
  "executionPlan": [{ "from": "batches", "to": "finish" }]
}"#,
    },
    CorpusEntry {
        name: "05_while_polling_loop",
        lisp: r#"(ns corpus.poll-job
  (:require [runtara.core :as wf]
            [http :as http]))

(def config
  {:name "Poll Job"
   :inputs {:jobUrl {:type :string :required true}}})

(defn run [data]
  (let [polled ^{:timeout-ms 60000} (loop [prev nil idx 0] (if (and (< idx 5) (and (< idx 5) (not= (:status prev) "done"))) (recur (do (wf/delay 2000 {:id "backoff"}) (http/http-request {:url (:jobUrl data)} {:id "check-job"})) (inc idx)) prev))]
    {:iterations (:iterations polled)
     :final (:output polled)}))"#,
        dsl4_json: r#"{
  "name": "Poll Job",
  "inputSchema": {
    "jobUrl": { "type": "string", "required": true }
  },
  "entryPoint": "polled",
  "steps": {
    "polled": {
      "stepType": "While",
      "condition": {
        "op": "AND",
        "arguments": [
          { "op": "LT", "arguments": [{ "$type": "reference", "path": "loop.index" }, 5] },
          { "op": "NE", "arguments": [{ "$type": "reference", "path": "loop.previous.status" }, "done"] }
        ]
      },
      "maxIterations": 5,
      "timeoutMs": 60000,
      "subgraph": {
        "entryPoint": "backoff",
        "steps": {
          "backoff": { "stepType": "Delay", "durationMs": 2000 },
          "check-job": {
            "stepType": "Agent",
            "agentId": "http",
            "capabilityId": "http-request",
            "inputMapping": { "url": { "$type": "reference", "path": "data.jobUrl" } }
          },
          "finish": {
            "stepType": "Finish",
            "output": { "$type": "reference", "path": "steps.check-job" }
          }
        },
        "executionPlan": [
          { "from": "backoff", "to": "check-job" },
          { "from": "check-job", "to": "finish" }
        ]
      }
    },
    "finish": {
      "stepType": "Finish",
      "output": {
        "iterations": { "$type": "reference", "path": "steps.polled.iterations" },
        "final": { "$type": "reference", "path": "steps.polled.output" }
      }
    }
  },
  "executionPlan": [{ "from": "polled", "to": "finish" }]
}"#,
    },
    CorpusEntry {
        name: "06_filter_and_group_by",
        lisp: r#"(ns corpus.group-active-orders
  (:require [runtara.core :as wf]))

(def config
  {:name "Group Active Orders"
   :inputs {:orders {:type :array :required true}}})

(defn run [data]
  (let [active  (filter (fn [o] (= (:active o) true)) (:orders data))
        grouped (group-by (fn [o] (:statusCode o)) active)]
    {:totalGroups (count grouped)
     :firstOkId   (get-in grouped ["200" 0 :id])}))"#,
        dsl4_json: r#"{
  "name": "Group Active Orders",
  "inputSchema": {
    "orders": { "type": "array", "required": true }
  },
  "entryPoint": "active",
  "steps": {
    "active": {
      "stepType": "Filter",
      "value": { "$type": "reference", "path": "data.orders" },
      "condition": {
        "op": "EQ",
        "arguments": [{ "$type": "reference", "path": "item.active" }, true]
      }
    },
    "grouped": {
      "stepType": "GroupBy",
      "value": { "$type": "reference", "path": "steps.active.items" },
      "key": { "$type": "reference", "path": "item.statusCode" },
      "expectedKeys": ["200", "404"]
    },
    "finish": {
      "stepType": "Finish",
      "output": {
        "totalGroups": { "$type": "reference", "path": "steps.grouped.totalGroups" },
        "firstOkId": { "$type": "reference", "path": "steps.grouped.groups.200[0].id" }
      }
    }
  },
  "executionPlan": [
    { "from": "active", "to": "grouped" },
    { "from": "grouped", "to": "finish" }
  ]
}"#,
    },
    CorpusEntry {
        name: "07_wait_for_signal_with_on_wait",
        lisp: r#"(ns corpus.manager-approval
  (:require [runtara.core :as wf]
            [http :as http]))

(def config
  {:name "Manager Approval"
   :inputs {:caseId {:type :string :required true}
            :webhookUrl {:type :string :required true}}})

(defn run [data {:keys [run]}]
  (let [decision (wf/wait-for-signal
                   {:timeout-ms 86400000
                    :response-schema {:decision {:type :string :required true :enum ["approve" "reject"]}
                                      :reason   {:type :string
                                                 :required-when (fn [form] (= (:decision form) "reject"))}}
                    :action {:key "case_review"
                             :correlation {:caseId (:caseId data)}
                             :context {:instanceId (:instanceId run)}}
                    :on-wait (fn [sig]
                               (http/http-request
                                 {:url (:webhookUrl data)
                                  :body {:signalId sig :caseId (:caseId data)}}
                                 {:id "notify-approver"}))})]
    decision))"#,
        dsl4_json: r#"{
  "name": "Manager Approval",
  "inputSchema": {
    "caseId": { "type": "string", "required": true },
    "webhookUrl": { "type": "string", "required": true }
  },
  "entryPoint": "decision",
  "steps": {
    "decision": {
      "stepType": "WaitForSignal",
      "timeoutMs": 86400000,
      "responseSchema": {
        "decision": { "type": "string", "required": true, "enum": ["approve", "reject"] },
        "reason": {
          "type": "string",
          "requiredWhen": {
            "op": "EQ",
            "arguments": [{ "$type": "reference", "path": "decision" }, "reject"]
          }
        }
      },
      "action": {
        "key": "case_review",
        "correlation": { "caseId": { "$type": "reference", "path": "data.caseId" } },
        "context": { "instanceId": { "$type": "reference", "path": "run.instanceId" } }
      },
      "onWait": {
        "entryPoint": "notify-approver",
        "steps": {
          "notify-approver": {
            "stepType": "Agent",
            "agentId": "http",
            "capabilityId": "http-request",
            "inputMapping": {
              "url": { "$type": "reference", "path": "data.webhookUrl" },
              "body": {
                "signalId": { "$type": "reference", "path": "run.signalId" },
                "caseId": { "$type": "reference", "path": "data.caseId" }
              }
            }
          },
          "finish": { "stepType": "Finish" }
        },
        "executionPlan": [{ "from": "notify-approver", "to": "finish" }]
      }
    },
    "finish": {
      "stepType": "Finish",
      "output": { "$type": "reference", "path": "steps.decision" }
    }
  },
  "executionPlan": [{ "from": "decision", "to": "finish" }]
}"#,
    },
    CorpusEntry {
        name: "08_wait_for_instances",
        lisp: r#"(ns corpus.fanout-children
  (:require [runtara.core :as wf]))

(def config
  {:name "Fan-Out Children"
   :inputs {:childIds {:type :array :required true}}})

(defn run [data]
  (let [settled (wf/wait-for-instances (:childIds data)
                  {:mode :any :deadline-ms 3600000})]
    {:resolution (:resolution settled)
     :finished (:finished settled)}))"#,
        dsl4_json: r#"{
  "name": "Fan-Out Children",
  "inputSchema": {
    "childIds": { "type": "array", "required": true }
  },
  "entryPoint": "settled",
  "steps": {
    "settled": {
      "stepType": "WaitForInstances",
      "instanceIds": { "$type": "reference", "path": "data.childIds" },
      "mode": "any",
      "deadlineMs": 3600000
    },
    "finish": {
      "stepType": "Finish",
      "output": {
        "resolution": { "$type": "reference", "path": "steps.settled.resolution" },
        "finished": { "$type": "reference", "path": "steps.settled.finished" }
      }
    }
  },
  "executionPlan": [{ "from": "settled", "to": "finish" }]
}"#,
    },
    CorpusEntry {
        name: "09_try_catch_error_routing",
        lisp: r#"(ns corpus.resilient-fetch
  (:require [runtara.core :as wf]
            [http :as http]))

(def config
  {:name "Resilient Fetch"
   :inputs {:url {:type :string :required true}}})

(defn run [data]
  (wf/try
    (fn []
      (let [resp (http/http-request
                   {:url (:url data)}
                   {:max-retries 3 :retry-delay-ms 500})]
        {:ok true :body (:body resp)}))
    (fn [err]
      (cond
        (= (:category err) "transient")
        (do
          (wf/log :warning (str "Transient error: " (:message err)) {:id "warn-transient"})
          {:ok false :retryable true :code (:code err)})
        :else
        (wf/fail {:category :permanent
                  :code "FATAL"
                  :message (:message err)
                  :severity :critical
                  :id "fatal-err"})))))"#,
        dsl4_json: r#"{
  "name": "Resilient Fetch",
  "inputSchema": {
    "url": { "type": "string", "required": true }
  },
  "entryPoint": "resp",
  "steps": {
    "resp": {
      "stepType": "Agent",
      "agentId": "http",
      "capabilityId": "http-request",
      "maxRetries": 3,
      "retryDelayMs": 500,
      "inputMapping": { "url": { "$type": "reference", "path": "data.url" } }
    },
    "finish_ok": {
      "stepType": "Finish",
      "output": { "ok": true, "body": { "$type": "reference", "path": "steps.resp.body" } }
    },
    "warn_transient": {
      "stepType": "Log",
      "level": "warning",
      "message": { "$type": "template", "value": "Transient error: {{ error.message }}" }
    },
    "finish_retryable": {
      "stepType": "Finish",
      "output": { "ok": false, "retryable": true, "code": { "$type": "reference", "path": "error.code" } }
    },
    "fatal_err": {
      "stepType": "Error",
      "category": "permanent",
      "code": "FATAL",
      "severity": "critical",
      "message": { "$type": "reference", "path": "error.message" }
    }
  },
  "executionPlan": [
    { "from": "resp", "to": "finish_ok" },
    {
      "from": "resp",
      "to": "warn_transient",
      "kind": "onError",
      "priority": 1,
      "condition": {
        "op": "EQ",
        "arguments": [{ "$type": "reference", "path": "error.category" }, "transient"]
      }
    },
    { "from": "warn_transient", "to": "finish_retryable" },
    { "from": "resp", "to": "fatal_err", "kind": "onError" }
  ]
}"#,
    },
    CorpusEntry {
        name: "10_ai_agent_full",
        lisp: r#"(ns corpus.support-triage
  (:require [runtara.core :as wf]))

(def config
  {:name "Support Triage"
   :inputs {:prompt {:type :string :required true}
            :sessionId {:type :string :required true}
            :llm {:type :connection :integration "openai" :required true}
            :crmMcp {:type :connection :integration "mcp" :required true}}})

(defn run [data]
  (let [reply (wf/ai-agent
                {:connection (:llm data)
                 :model "gpt-4o"
                 :temperature 0.2
                 :max-iterations 8
                 :turn-timeout-ms 60000
                 :system "Triage customer requests and ask before refunds."
                 :user (:prompt data)
                 :memory {:agent-id "memory"
                          :conversation-id (:sessionId data)
                          :compaction {:max-messages 40 :strategy :sliding-window}}
                 :mcp {:crm {:connection (:crmMcp data)}}
                 :tools {:lookup-order {:tool-type :agent
                                        :description "Look up an order"
                                        :agent-id "orders"
                                        :capability-id "get-order"
                                        :fixed-inputs {:includeItems true}}
                         :ask-human    {:tool-type :wait-for-signal
                                        :description "Request human approval"
                                        :timeout-ms 3600000
                                        :response-schema {:approved {:type :boolean :required true}}}}
                 :output-schema {:decision {:type :string :required true :enum ["resolved" "escalated"]}
                                 :summary  {:type :string :required true}}})]
    reply))"#,
        dsl4_json: r#"{
  "name": "Support Triage",
  "inputSchema": {
    "prompt": { "type": "string", "required": true },
    "sessionId": { "type": "string", "required": true },
    "llm": { "type": "connection", "integration": "openai", "required": true },
    "crmMcp": { "type": "connection", "integration": "mcp", "required": true }
  },
  "entryPoint": "reply",
  "steps": {
    "reply": {
      "stepType": "AiAgent",
      "connection": { "$type": "reference", "path": "data.llm" },
      "model": "gpt-4o",
      "temperature": 0.2,
      "maxIterations": 8,
      "turnTimeoutMs": 60000,
      "systemPrompt": "Triage customer requests and ask before refunds.",
      "userPrompt": { "$type": "reference", "path": "data.prompt" },
      "memory": {
        "agentId": "memory",
        "conversationId": { "$type": "reference", "path": "data.sessionId" },
        "compaction": { "maxMessages": 40, "strategy": "slidingWindow" }
      },
      "mcp": {
        "crm": { "connection": { "$type": "reference", "path": "data.crmMcp" } }
      },
      "tools": {
        "lookup-order": {
          "toolType": "Agent",
          "description": "Look up an order",
          "agentId": "orders",
          "capabilityId": "get-order",
          "fixedInputs": { "includeItems": true }
        },
        "ask-human": {
          "toolType": "WaitForSignal",
          "description": "Request human approval",
          "timeoutMs": 3600000,
          "responseSchema": { "approved": { "type": "boolean", "required": true } }
        }
      },
      "outputSchema": {
        "decision": { "type": "string", "required": true, "enum": ["resolved", "escalated"] },
        "summary": { "type": "string", "required": true }
      }
    },
    "finish": {
      "stepType": "Finish",
      "output": { "$type": "reference", "path": "steps.reply" }
    }
  },
  "executionPlan": [{ "from": "reply", "to": "finish" }]
}"#,
    },
    CorpusEntry {
        name: "11_state_and_label_concurrency",
        lisp: r#"(ns corpus.stateful-order
  (:require [runtara.core :as wf]))

(def config
  {:name "Stateful Order"
   :label-concurrency :queue
   :label-required true
   :keep-latest-per-label true
   :carry-state-forward true
   :state {:stage {:type :string :enum ["new" "done"]}
           :updatedAt {:type :string :format "date-time"}}})

(defn run [_]
  (let [prev (wf/get-state)
        _    (wf/set-state {:stage "done" :updatedAt "2026-11-28T09:00:00Z"} {:id "mark-done"})]
    {:previousStage (:stage prev)
     :currentStage  "done"}))"#,
        dsl4_json: r#"{
  "name": "Stateful Order",
  "labelConcurrency": "queue",
  "labelRequired": true,
  "keepLatestPerLabel": true,
  "carryStateForward": true,
  "stateSchema": {
    "stage": { "type": "string", "enum": ["new", "done"] },
    "updatedAt": { "type": "string", "format": "date-time" }
  },
  "entryPoint": "prev",
  "steps": {
    "prev": { "stepType": "GetState" },
    "mark-done": {
      "stepType": "SetState",
      "values": {
        "stage": "done",
        "updatedAt": "2026-11-28T09:00:00Z"
      }
    },
    "finish": {
      "stepType": "Finish",
      "output": {
        "previousStage": { "$type": "reference", "path": "steps.prev.stage" },
        "currentStage": "done"
      }
    }
  },
  "executionPlan": [
    { "from": "prev", "to": "mark-done" },
    { "from": "mark-done", "to": "finish" }
  ]
}"#,
    },
    CorpusEntry {
        name: "12_embed_delay_log_error",
        lisp: r#"(ns corpus.orchestrate-child
  (:require [runtara.core :as wf]
            [workflow.child-sync-wf :as child-sync]))

(def config
  {:name "Orchestrate Child"
   :variables {:env {:type :string :value "prod" :description "Target env"}}
   :inputs {:orderId {:type :string :required true}}})

(defn run [data {:keys [variables]}]
  (let [_     (wf/log :info (str "Starting " (:orderId data) " in " (:env variables)) {:id "log-start"})
        _     (wf/delay 1000 {:id "initial-wait"})
        child (child-sync/run {:orderId (:orderId data)} {:timeout-ms 30000})]
    (if (:ok child)
      child
      (wf/fail {:category :permanent
                :code "CHILD_FAILED"
                :message "Child sync returned failure"
                :id "err-child"}))))"#,
        dsl4_json: r#"{
  "name": "Orchestrate Child",
  "variables": {
    "env": { "type": "string", "value": "prod", "description": "Target env" }
  },
  "inputSchema": {
    "orderId": { "type": "string", "required": true }
  },
  "entryPoint": "log-start",
  "steps": {
    "log-start": {
      "stepType": "Log",
      "level": "info",
      "message": { "$type": "template", "value": "Starting {{ data.orderId }} in {{ variables.env }}" }
    },
    "initial-wait": { "stepType": "Delay", "durationMs": 1000 },
    "child": {
      "stepType": "EmbedWorkflow",
      "childWorkflowId": "child-sync-wf",
      "childVersion": "latest",
      "timeoutMs": 30000,
      "inputMapping": { "orderId": { "$type": "reference", "path": "data.orderId" } }
    },
    "check": {
      "stepType": "Conditional",
      "condition": { "$type": "reference", "path": "steps.child.ok" }
    },
    "finish": {
      "stepType": "Finish",
      "output": { "$type": "reference", "path": "steps.child" }
    },
    "err-child": {
      "stepType": "Error",
      "category": "permanent",
      "code": "CHILD_FAILED",
      "message": "Child sync returned failure"
    }
  },
  "executionPlan": [
    { "from": "log-start", "to": "initial-wait" },
    { "from": "initial-wait", "to": "child" },
    { "from": "child", "to": "check" },
    { "from": "check", "to": "finish", "kind": "branch", "branch": "true" },
    { "from": "check", "to": "err-child", "kind": "branch", "branch": "false" }
  ]
}"#,
    },
];

#[test]
fn all_12_corpus_workflows_parse_validate_format_project_and_lower() {
    let catalog = sample_catalog();
    let mut total_lisp_chars = 0usize;
    let mut total_json_chars = 0usize;
    let mut total_lisp_lines = 0usize;
    let mut total_json_lines = 0usize;

    for entry in CORPUS {
        // 1. Parse
        let wf = parse_workflow(entry.lisp)
            .unwrap_or_else(|e| panic!("{} failed to parse: {e}", entry.name));

        // 2. Validate against sample catalog
        let diags = validate_workflow(&wf, Some(&catalog));
        assert!(
            diags.is_empty(),
            "{} produced unexpected diagnostics: {diags:#?}",
            entry.name
        );

        // 3. Canonical pretty-print idempotency + structural AST preservation
        let formatted_1 = format_workflow(&wf);
        let reparsed = parse_workflow(&formatted_1).unwrap_or_else(|e| {
            panic!(
                "{} formatted output failed to reparse: {e}\n{formatted_1}",
                entry.name
            )
        });
        let formatted_2 = format_workflow(&reparsed);
        assert_eq!(
            formatted_1, formatted_2,
            "{} formatter is not idempotent",
            entry.name
        );
        assert_eq!(wf.namespace, reparsed.namespace);
        assert_eq!(wf.name, reparsed.name);
        assert_eq!(wf.description, reparsed.description);
        assert_eq!(wf.durable, reparsed.durable);
        assert_eq!(wf.rate_limit_budget_ms, reparsed.rate_limit_budget_ms);
        assert_eq!(wf.execution_timeout_ms, reparsed.execution_timeout_ms);
        assert_eq!(wf.label_concurrency, reparsed.label_concurrency);
        assert_eq!(wf.label_required, reparsed.label_required);
        assert_eq!(wf.keep_latest_per_label, reparsed.keep_latest_per_label);
        assert_eq!(wf.carry_state_forward, reparsed.carry_state_forward);
        assert_eq!(wf.inputs.len(), reparsed.inputs.len());
        assert_eq!(wf.outputs.len(), reparsed.outputs.len());
        assert_eq!(wf.state.len(), reparsed.state.len());
        assert_eq!(wf.variables.len(), reparsed.variables.len());

        // 4. Visual flow projection
        let view = project_flow_graph(&wf, None);
        assert!(
            view.nodes.len() >= 2,
            "{} flow view should have at least Start + Finish",
            entry.name
        );

        total_lisp_chars += entry.lisp.len();
        total_json_chars += entry.dsl4_json.len();
        total_lisp_lines += entry.lisp.lines().count();
        total_json_lines += entry.dsl4_json.lines().count();
    }

    assert!(
        total_lisp_chars < total_json_chars,
        "expected Lisp ({total_lisp_chars} chars) < JSON ({total_json_chars} chars)"
    );
    assert!(
        total_lisp_lines < total_json_lines,
        "expected Lisp ({total_lisp_lines} lines) < JSON ({total_json_lines} lines)"
    );
}

// ============================================================================
// Lexer & Parser Error / Fix-It Tests
// ============================================================================

#[test]
fn forbidden_and_legacy_forms_emit_helpful_fix_it_hints() {
    let cases = [
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [_] (defn helper [x] x))"#,
            "defn-",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [_] (fn [x] x))"#,
            "callback",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [_] #(str %1))"#,
            "callback",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [data] (filter #(and (:ok %) #(:x %)) (:items data)))"#,
            "inner `#(...)`",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [data] (mapv #(str %&) (:items data)))"#,
            "%1",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [data] (loop [x 0] (recur (inc x))))"#,
            "reduce",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [_] (atom 0))"#,
            "wf/set-state",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [_] (defmacro m [] nil))"#,
            "disallowed",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [data] (!= (:a data) 1))"#,
            "not=",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [data] (length (:items data)))"#,
            "count",
        ),
    ];
    for (src, expected_hint) in cases {
        let err = parse_workflow(src).expect_err(src);
        assert_eq!(err.code, "L010", "{src}: {err}");
        assert!(
            err.hint.as_deref().unwrap_or("").contains(expected_hint),
            "{src}: expected hint containing `{expected_hint}`, got `{:?}`",
            err.hint
        );
    }

    // Legacy `(workflow ...)` form gets clear migration hint
    let err = parse_workflow(r#"(workflow "Old" nil)"#).unwrap_err();
    assert_eq!(err.code, "L020");
    assert!(err.hint.as_deref().unwrap_or("").contains("(ns "));

    // Dotted path in value position rejected with `(:field target)` hint
    let err = parse_expr("data.orderId").unwrap_err();
    assert_eq!(err.code, "L013");
    assert!(
        err.hint
            .as_deref()
            .unwrap_or("")
            .contains("(:orderId data)")
    );
}

#[test]
fn parser_rejects_unknown_options_duplicates_zeros_and_case_else() {
    // Unknown config option
    let err = parse_workflow(r#"(ns t) (def config {:bogus 1}) (defn run [_] nil)"#).unwrap_err();
    assert_eq!(err.code, "L021");

    // Duplicate config option
    let err =
        parse_workflow(r#"(ns t) (def config {:durable true :durable false}) (defn run [_] nil)"#)
            .unwrap_err();
    assert_eq!(err.code, "L012");

    // Zero parallelism rejected
    let err = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (defn run [data]
             ^{:id "s" :parallelism 0} (mapv (fn [x] (wf/log :info x)) (:a data)))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L023");

    // `:else` inside `case` rejected with bare-default hint
    let err = parse_expr(r#"(case x 1 "a" :else "b")"#).unwrap_err();
    assert_eq!(err.code, "L024");
    assert!(err.hint.as_deref().unwrap_or("").contains(":else"));

    // `:json` DataType rejected with `:object` hint
    let err =
        parse_workflow(r#"(ns t) (def config {:inputs {:x {:type :json}}}) (defn run [_] nil)"#)
            .unwrap_err();
    assert_eq!(err.code, "L023");
    assert!(err.hint.as_deref().unwrap_or("").contains(":object"));

    // Underscore in EDN number rejected
    let err = parse_expr("300_000").unwrap_err();
    assert_eq!(err.code, "L004");
}

#[test]
fn lexer_handles_strings_escapes_comments_sets_and_commas() {
    let expr = parse_expr(
        r#"
        ; comment with (unbalanced parens
        {"Content-Type" "application/json", :line "a\nb\u0041"}
        "#,
    )
    .unwrap();
    let val = eval_pure_expr(&expr.node, &EvalContext::default()).unwrap();
    assert_eq!(
        val,
        json!({"Content-Type": "application/json", "line": "a\nbA"})
    );

    // Set literal membership with `contains?`
    let in_set = parse_expr(r#"(contains? #{"US" "CA"} "CA")"#).unwrap();
    assert_eq!(
        eval_pure_expr(&in_set.node, &EvalContext::default()).unwrap(),
        json!(true)
    );
    let not_in_set = parse_expr(r#"(contains? #{"US" "CA"} "DE")"#).unwrap();
    assert_eq!(
        eval_pure_expr(&not_in_set.node, &EvalContext::default()).unwrap(),
        json!(false)
    );
}

// ============================================================================
// Pure Evaluator Tests (Strict Semantics)
// ============================================================================

#[test]
fn evaluator_enforces_strict_equality_and_multi_arity_ordering() {
    let ctx = EvalContext::workflow(
        json!({"numStr": "5", "num": 5, "flag": true, "floatFive": 5.0}),
        json!({}),
        json!({}),
    );

    // Strict equality: "5" != 5, true != 1, 5 == 5.0
    assert!(
        !eval_condition(
            &parse_expr("(= (:numStr data) (:num data))").unwrap().node,
            &ctx
        )
        .unwrap()
    );
    assert!(!eval_condition(&parse_expr("(= (:flag data) 1)").unwrap().node, &ctx).unwrap());
    // Numbers compare by value: 5 equals 5.0.
    assert!(
        eval_condition(
            &parse_expr("(= (:num data) (:floatFive data))")
                .unwrap()
                .node,
            &ctx
        )
        .unwrap()
    );
    assert!(
        eval_condition(
            &parse_expr("(== (:num data) (:floatFive data))")
                .unwrap()
                .node,
            &ctx
        )
        .unwrap()
    );
    // `parse-long`, `parse-double`, `parse-boolean`, and type predicates
    assert!(
        eval_condition(
            &parse_expr("(= (parse-long (:numStr data)) (:num data))")
                .unwrap()
                .node,
            &ctx
        )
        .unwrap()
    );
    assert!(parse_expr("(wf/as (:numStr data) :integer)").is_err());
    // Strict ordering & multi-arity range checks
    // Ordering compares numbers only; anything else is refused.
    assert!(eval_condition(&parse_expr("(> (:numStr data) 3)").unwrap().node, &ctx).is_err());
    assert!(eval_condition(&parse_expr("(> (:flag data) 0)").unwrap().node, &ctx).is_err());
    assert!(eval_condition(&parse_expr("(<= 1 (:num data) 10)").unwrap().node, &ctx).unwrap());
    assert!(!eval_condition(&parse_expr("(< 5 (:num data) 10)").unwrap().node, &ctx).unwrap());
}

#[test]
fn evaluator_supports_get_get_in_filter_group_by_and_schema_predicates() {
    let ctx = EvalContext::workflow(
        json!({
            "items": [
                {"id": "a", "status": "200", "active": true},
                {"id": "b", "status": "404", "active": false},
                {"id": "c", "status": "200", "active": true}
            ],
            "idx": 1,
            "badBool": "random",
            "yesStr": "YES"
        }),
        json!({}),
        json!({}),
    );

    // `group-by` returns `{status [items...]}` directly
    let v = eval_pure_expr(
        &parse_expr(
            r#"(get-in (group-by (fn [x] (:status x)) (filter (fn [i] (= (:active i) true)) (:items data))) ["200" 1 :id])"#,
        )
        .unwrap()
        .node,
        &ctx,
    )
    .unwrap();
    assert_eq!(v, json!("c"));

    // Removed `wf/group-by` and `wf/coalesce` are rejected cleanly
    assert!(parse_expr(r#"(wf/group-by (:items data) :status)"#).is_err());
    assert!(parse_expr(r#"(wf/coalesce (:missing data) "fallback")"#).is_err());

    // Dynamic index in `get` + keyword default
    let second = eval_pure_expr(
        &parse_expr("(:id (get (:items data) (:idx data)))")
            .unwrap()
            .node,
        &ctx,
    )
    .unwrap();
    assert_eq!(second, json!("b"));
    assert_eq!(
        eval_pure_expr(
            &parse_expr(r#"(:missing data "fallback")"#).unwrap().node,
            &ctx
        )
        .unwrap(),
        json!("fallback")
    );

    // `parse-boolean` + type predicates (`string?`, `number?`, `boolean?`, `map?`, `vector?`)
    assert_eq!(
        eval_pure_expr(&parse_expr(r#"(parse-boolean "true")"#).unwrap().node, &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr(r#"(parse-boolean "false")"#).unwrap().node,
            &ctx
        )
        .unwrap(),
        json!(false)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(parse-boolean (:badBool data))").unwrap().node,
            &ctx
        )
        .unwrap(),
        json!(null)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(or (parse-boolean (:badBool data)) false)")
                .unwrap()
                .node,
            &ctx
        )
        .unwrap(),
        json!(false)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr(
                "[(string? (:yesStr data)) (number? (:idx data)) (boolean? true) (map? data) (vector? (:items data)) (string? (:idx data)) (map? (:items data)) (vector? data)]"
            )
            .unwrap()
            .node,
            &ctx
        )
        .unwrap(),
        json!([true, true, true, true, true, false, false, false])
    );

    // Filter on nil -> [], non-array -> error
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(filter (fn [x] true) nil)").unwrap().node,
            &ctx
        )
        .unwrap(),
        json!([])
    );
    assert!(matches!(
        eval_pure_expr(&parse_expr("(filter (fn [x] true) 42)").unwrap().node, &ctx),
        Err(EvalError::NotAnArray { op: "filter", .. })
    ));

    // Schema condition `(fn [form] ...)` evaluation
    let wf = parse_workflow(CORPUS[6].lisp).unwrap();
    if let Expr::Let { bindings, .. } = &wf.body.node
        && let Expr::WaitForSignal(w) = &bindings[0].value.node
    {
        let req_when = w.response_schema["reason"].required_when.as_ref().unwrap();
        assert!(eval_schema_condition(req_when, json!({"decision": "reject"})).unwrap());
        assert!(!eval_schema_condition(req_when, json!({"decision": "approve"})).unwrap());
    } else {
        panic!("expected WaitForSignal in CORPUS[6]");
    }
}

// ============================================================================
// Validator & Terminal Error Tests
// ============================================================================

#[test]
fn validator_catches_scope_purity_checkpoint_id_and_context_rules() {
    let catalog = sample_catalog();

    // Unbound symbol (L031)
    let wf = parse_workflow(r#"(ns t) (defn run [_] (:x unknownVar))"#).unwrap();
    assert!(
        validate_workflow(&wf, None)
            .iter()
            .any(|d| d.code == "L031")
    );

    // Effectful predicate (L030)
    let wf = parse_workflow(
        r#"(ns t (:require [http :as http]))
           (defn run [_] (if (http/http-request {:url "x"} {:id "a"}) 1 2))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf, None)
            .iter()
            .any(|d| d.code == "L030")
    );

    // Anonymous checkpointed step missing :id (L032)
    let wf = parse_workflow(
        r#"(ns t (:require [http :as http]))
           (defn run [_] (http/http-request {:url "x"}))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf, None)
            .iter()
            .any(|d| d.code == "L032")
    );

    // Duplicate checkpoint id between root and WaitForSignal :on-wait (E152)
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf] [http :as http]))
           (defn run [_]
             (let [notify (http/http-request {:url "https://a"})
                   sig    (wf/wait-for-signal
                            {:on-wait (fn [s]
                                        (http/http-request {:url "https://b"} {:id "notify"}))})]
               sig))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf, Some(&catalog))
            .iter()
            .any(|d| d.code == "E152")
    );

    // Non-durable delay (E145)
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (def config {:durable false})
           (defn run [_] (wf/delay 1000 {:id "d"}))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf, None)
            .iter()
            .any(|d| d.code == "E145")
    );

    // Suspending capability without timeout (E029) & in catch (E131) & low timeout (W078)
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf] [waiter :as waiter]))
           (defn run [_]
             (wf/try
               (fn [] (let [w (waiter/park-until {} {:timeout-ms 500})] w))
               (fn [e] (waiter/park-until {} {:id "bad-catch"}))))"#,
    )
    .unwrap();
    let codes: Vec<String> = validate_workflow(&wf, Some(&catalog))
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert!(codes.contains(&"W078".to_string()), "{codes:?}");
    assert!(codes.contains(&"E029".to_string()), "{codes:?}");
    assert!(codes.contains(&"E131".to_string()), "{codes:?}");

    // Control agent in split with constant runLabel (W074) and dynamic target (W077)
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf] [control :as control]))
           (defn run [data]
             (let [s (mapv (fn [x] (control/start
                           {:workflowId (:target data) :runLabel "fixed"}
                           {:id "spawn"})) (:items data))]
               s))"#,
    )
    .unwrap();
    let codes: Vec<String> = validate_workflow(&wf, Some(&catalog))
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert!(codes.contains(&"W074".to_string()), "{codes:?}");
    assert!(codes.contains(&"W077".to_string()), "{codes:?}");

    // State schema checks (E135 / STATE_ENUM_MISMATCH)
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (def config {:state {:stage {:type :string :enum ["open" "closed"]}}})
           (defn run [_] (wf/set-state {:stage "invalid" :unknown 1} {:id "st"}))"#,
    )
    .unwrap();
    let codes: Vec<String> = validate_workflow(&wf, None)
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert!(
        codes.contains(&"STATE_ENUM_MISMATCH".to_string()),
        "{codes:?}"
    );
    assert!(codes.contains(&"E135".to_string()), "{codes:?}");
}

#[test]
fn terminal_errors_include_on_wait_and_exclude_fully_caught_errors() {
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (defn run [data]
             (let [_ (wf/try
                       (fn [] (wf/fail {:category :permanent :code "CAUGHT" :message "handled" :id "e1"}))
                       (fn [e] "recovered"))
                   w (wf/wait-for-signal
                       {:on-wait (fn [s]
                                   (wf/fail {:category :permanent :code "NOTIFY_FAIL" :message "webhook failed" :id "e2"}))})]
               (if (:bad data)
                 (wf/fail {:category :permanent :code "TOP_FAIL" :message "top" :id "e3"})
                 w)))"#,
    )
    .unwrap();
    let errs = get_terminal_errors(&wf);
    let codes: Vec<&str> = errs.iter().map(|e| e.code.as_str()).collect();
    assert!(
        !codes.contains(&"CAUGHT"),
        "caught error should not be terminal: {codes:?}"
    );
    assert!(
        codes.contains(&"NOTIFY_FAIL"),
        "on-wait error must be collected: {codes:?}"
    );
    assert!(codes.contains(&"TOP_FAIL"), "{codes:?}");
}

// ============================================================================
// Sidecar Layout, Flow Projection & UI Edit Round-Trip Tests
// ============================================================================

#[test]
fn sidecar_layout_merges_overrides_tracks_orphans_and_prunes() {
    let wf = parse_workflow(CORPUS[0].lisp).unwrap();
    let mut nodes = BTreeMap::new();
    nodes.insert(
        "customer".to_string(),
        NodeLayout {
            position: Position { x: 420.0, y: 180.0 },
            collapsed: Some(true),
        },
    );
    nodes.insert(
        "deleted_step".to_string(),
        NodeLayout {
            position: Position { x: 999.0, y: 999.0 },
            collapsed: None,
        },
    );
    let sidecar = LayoutSidecar {
        schema_version: LAYOUT_SIDECAR_VERSION,
        viewport: Some(Viewport {
            x: 10.0,
            y: 20.0,
            zoom: 1.25,
        }),
        nodes,
    };

    let doc = WorkflowDocument {
        source: CORPUS[0].lisp.to_string(),
        layout: Some(sidecar.clone()),
    };
    let doc_json = serde_json::to_string(&doc).unwrap();
    let parsed_doc: WorkflowDocument = serde_json::from_str(&doc_json).unwrap();
    assert_eq!(parsed_doc.source, doc.source);

    let view = project_flow_graph(&wf, Some(&sidecar));
    let customer = view.nodes.iter().find(|n| n.id == "customer").unwrap();
    assert!(customer.collapsed);
    assert_eq!(customer.runtime_step_id.as_deref(), Some("customer"));
    assert_eq!(view.orphaned_layout_keys, vec!["deleted_step"]);

    let pruned = prune_sidecar(&wf, &sidecar);
    assert!(pruned.nodes.contains_key("customer"));
    assert!(!pruned.nodes.contains_key("deleted_step"));
}

#[test]
fn ui_edits_mutate_ast_and_round_trip_to_valid_canonical_source() {
    let src = CORPUS[0].lisp;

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
            expr_source: r#"(wf/log :info (str "Loaded " (:name customer)) {:id "log-loaded"})"#
                .into(),
        },
    )
    .unwrap();

    let wf = parse_workflow(&edited).expect("edited source parses");
    assert!(validate_workflow(&wf, Some(&sample_catalog())).is_empty());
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
    assert!(validate_workflow(&wrapped_wf, Some(&sample_catalog())).is_empty());
}

#[test]
fn validator_covers_catalog_context_limits_and_state_rules() {
    let catalog = sample_catalog();

    // E020 unknown agent, E021 unknown capability, E022 missing required input
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]
                           [unknown-agent :as unknown-agent]
                           [http :as http]))
           (defn run [_]
             (let [a (unknown-agent/do-thing)
                   b (http/no-such-cap)
                   c (http/http-request {})]
               [a b c]))"#,
    )
    .unwrap();
    // Removed `wf/call` and `wf/embed` are rejected cleanly
    assert!(parse_expr(r#"(wf/call "http" "http-request" {})"#).is_err());
    assert!(parse_expr(r#"(wf/embed "child-wf" {})"#).is_err());
    let codes: Vec<String> = validate_workflow(&wf, Some(&catalog))
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert!(codes.contains(&"E020".to_string()), "{codes:?}");
    assert!(codes.contains(&"E021".to_string()), "{codes:?}");
    assert!(codes.contains(&"E022".to_string()), "{codes:?}");

    // E028 non-durable suspending capability + wait-for-instances + W082 non-durable state
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf] [waiter :as waiter]))
           (def config {:durable false :state {:k {:type :string}}})
           (defn run [data]
             (let [p (waiter/park-until {} {:timeout-ms 5000})
                   w (wf/wait-for-instances [(:id data)] {:mode :all})
                   s (wf/get-state)]
               [p w s]))"#,
    )
    .unwrap();
    let codes: Vec<String> = validate_workflow(&wf, Some(&catalog))
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert!(codes.contains(&"E028".to_string()), "{codes:?}");
    assert!(codes.contains(&"W082".to_string()), "{codes:?}");

    // E132 control agent in :on-wait and ai-agent tool
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf] [control :as control]))
           (defn run [_]
             (let [w (wf/wait-for-signal
                       {:on-wait (fn [s] (control/start {:workflowId "w1"} {:id "bad-ctrl"}))})
                   ai (wf/ai-agent
                        {:system "sys"
                         :user "usr"
                         :tools {:spawn {:tool-type :agent
                                         :agent-id "control"
                                         :capability-id "start"}}})]
               [w ai]))"#,
    )
    .unwrap();
    let e132_count = validate_workflow(&wf, Some(&catalog))
        .into_iter()
        .filter(|d| d.code == "E132")
        .count();
    assert_eq!(e132_count, 2);

    // E134 get-state without :state, E147 invalid timeout, E150 variable type mismatch
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf] [http :as http]))
           (def config {:variables {:limit {:type :integer :value "not-an-int"}}})
           (defn run [_]
             (let [s (wf/get-state)
                   a (http/http-request {:url "https://x"} {:timeout-ms 0})]
               [s a]))"#,
    )
    .unwrap();
    let codes: Vec<String> = validate_workflow(&wf, Some(&catalog))
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert!(codes.contains(&"E134".to_string()), "{codes:?}");
    assert!(codes.contains(&"E147".to_string()), "{codes:?}");
    assert!(codes.contains(&"E150".to_string()), "{codes:?}");

    // E149 nested try/catch handler depth > 4
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (defn run [_]
             (wf/try (fn [] 1) (fn [e1]
               (wf/try (fn [] 2) (fn [e2]
                 (wf/try (fn [] 3) (fn [e3]
                   (wf/try (fn [] 4) (fn [e4]
                     (wf/try (fn [] 5) (fn [e5] 6)))))))))))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf, None)
            .iter()
            .any(|d| d.code == "E149")
    );

    // W075 operation-scoped step in parallel + W076 operation-scoped step in retrying split
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf] [waiter :as waiter] [http :as http]))
           (defn run [data]
             (let [a (future (do ^ {:max-retries 2} (mapv (fn [x] (waiter/park-until {} {:id "p" :timeout-ms 5000})) (:items data)))) b (future (let [y (http/http-request {:url "https://x"})] y))] {:a @a :b @b}))"#,
    )
    .unwrap();
    let codes: Vec<String> = validate_workflow(&wf, Some(&catalog))
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert!(codes.contains(&"W075".to_string()), "{codes:?}");
    assert!(codes.contains(&"W076".to_string()), "{codes:?}");
}

#[test]
fn evaluator_handles_pure_control_ops_coercions_and_rejects_effects() {
    let ctx = EvalContext::workflow(
        json!({"tag": "vip-order", "nums": [10, 20], "empty": "", "missing": null}),
        json!({}),
        json!({}),
    );

    assert_eq!(
        eval_pure_expr(
            &parse_expr(r#"(str/starts-with? (:tag data) "vip")"#)
                .unwrap()
                .node,
            &ctx
        )
        .unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr(r#"(str/ends-with? (:tag data) "order")"#)
                .unwrap()
                .node,
            &ctx
        )
        .unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr(r#"(str/includes? (:tag data) "-")"#)
                .unwrap()
                .node,
            &ctx
        )
        .unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(contains? #{10 20} 20)").unwrap().node, &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(contains? data :tag)").unwrap().node, &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(empty? (:empty data))").unwrap().node, &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(count (:nums data))").unwrap().node, &ctx).unwrap(),
        json!(2)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(some? (:missing data))").unwrap().node, &ctx).unwrap(),
        json!(false)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(nil? (:missing data))").unwrap().node, &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr(r#"(or (:missing data) "fallback")"#)
                .unwrap()
                .node,
            &ctx
        )
        .unwrap(),
        json!("fallback")
    );
    // Removed `wf/loop-indices`, `wf/variables`, `wf/run-info` are rejected cleanly
    assert!(parse_expr("(wf/loop-indices)").is_err());
    assert!(parse_expr("(wf/variables)").is_err());
    assert!(parse_expr("(wf/run-info)").is_err());
    assert_eq!(
        eval_pure_expr(
            &parse_expr(r#"(let [n (count (:nums data))] (case n 1 "one" 2 "two" "many"))"#)
                .unwrap()
                .node,
            &ctx
        )
        .unwrap(),
        json!("two")
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr(
                r#"(cond (= (count (:nums data)) 1) :a (> (count (:nums data)) 1) :b :else :c)"#
            )
            .unwrap()
            .node,
            &ctx
        )
        .unwrap(),
        json!("b")
    );
    assert_eq!(
        eval_pure_expr(&parse_expr(r#"(parse-double "42.5")"#).unwrap().node, &ctx).unwrap(),
        json!(42.5)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr(r#"(str 42)"#).unwrap().node, &ctx).unwrap(),
        json!("42")
    );
    assert!(matches!(
        eval_pure_expr(
            &parse_expr(r#"(wf/delay 100 {:id "d"})"#).unwrap().node,
            &ctx
        ),
        Err(EvalError::EffectfulExpression(_))
    ));
}

#[cfg(feature = "json-schema")]
#[test]
fn layout_sidecar_generates_valid_json_schema() {
    let schema = schemars::schema_for!(WorkflowDocument);
    let val = serde_json::to_value(&schema).unwrap();
    assert!(val.to_string().contains("LayoutSidecar"));
    assert!(val.to_string().contains("schemaVersion"));
}

#[test]
fn require_namespaces_aliases_workflow_imports_and_round_trip() {
    let src = r#"(ns orders.namespaced
  (:require [runtara.core :as wf]
            [common.utils :as utils]
            [premium.shopify :as shopify]
            [workflow.sync-inventory :as sync]))

(def config
  {:name "Namespaced Order"
   :inputs {:orderId {:type :string :required true}}})

(defn run [data]
  (let [req-id (utils/uuid)
        order  (shopify/get-order {:orderId (:orderId data)} {:timeout-ms 5000})
        synced (sync/run {:orderId (:orderId data) :reqId req-id} {:version 2})]
    {:reqId req-id :order order :synced synced}))"#;

    let wf = parse_workflow(src).expect("namespaced workflow parses");
    assert_eq!(wf.requires.len(), 4);
    assert_eq!(wf.requires[1].namespace, "common.utils");
    assert_eq!(wf.requires[1].alias.as_deref(), Some("utils"));
    assert_eq!(wf.requires[2].namespace, "premium.shopify");
    assert!(matches!(wf.requires[3].kind, RequireKind::Workflow { .. }));

    // Format round-trip preserves `(ns ... (:require ...))` and qualified calls idempotently
    let fmt1 = format_workflow(&wf);
    let reparsed = parse_workflow(&fmt1).expect("formatted namespaced workflow reparses");
    let fmt2 = format_workflow(&reparsed);
    assert_eq!(fmt1, fmt2);
    assert!(fmt1.contains("(ns orders.namespaced"));
    assert!(fmt1.contains("[common.utils :as utils]"));
    assert!(fmt1.contains("(utils/uuid)"));
    assert!(fmt1.contains("(shopify/get-order {:orderId (:orderId data)}"));
    assert!(fmt1.contains("(sync/run {:orderId (:orderId data) :reqId req-id}"));
    assert!(fmt1.contains(":version 2"));

    // Unrequired alias -> L033 with fix-it hint
    let err =
        parse_workflow(r#"(ns bad) (defn run [_] (let [x (missing/op {:a 1})] x))"#).unwrap_err();
    assert_eq!(err.code, "L033");
    assert!(err.hint.as_deref().unwrap_or("").contains(":require"));

    // Double slash in qualified symbol rejected (not valid EDN)
    let err = parse_workflow(
        r#"(ns bad (:require [common.utils])) (defn run [_] (let [x (common/utils/uuid)] x))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L013");

    // Slash in :require namespace rejected with dot hint
    let err =
        parse_workflow(r#"(ns bad (:require [common/utils])) (defn run [_] nil)"#).unwrap_err();
    assert_eq!(err.code, "L013");
    assert!(err.hint.as_deref().unwrap_or("").contains("common.utils"));

    // `:version` inside `(:require ...)` rejected
    let err = parse_workflow(
        r#"(ns bad (:require [workflow.child :as c :version 2])) (defn run [_] nil)"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L023");

    // Calling a required workflow alias directly without `/run` emits L015 with `alias/run` hint
    let err = parse_workflow(
        r#"(ns bad (:require [workflow.sync-inventory :as sync]))
           (defn run [_] (let [x (sync {:a 1})] x))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L015");
    assert!(err.hint.as_deref().unwrap_or("").contains("sync/run"));

    // Calling an unknown member on a workflow alias emits L015 with `alias/run` hint
    let err = parse_workflow(
        r#"(ns bad (:require [workflow.sync-inventory :as sync]))
           (defn run [_] (let [x (sync/other {:a 1})] x))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L015");
    assert!(err.hint.as_deref().unwrap_or("").contains("sync/run"));

    // REPL `(require '[common.utils :as u] '[premium.crypto])` parses natively via Quote
    let reqs = parse_require_specs(r#"(require '[common.utils :as u] '[premium.crypto])"#).unwrap();
    assert_eq!(reqs.len(), 2);
    let expr = parse_expr_with_requires("(u/uuid)", &reqs).unwrap();
    assert!(
        matches!(expr.node, Expr::Agent(a) if a.agent_id == "common.utils" && a.capability_id == "uuid")
    );
}

#[test]
fn full_effectful_workflow_parses_validates_and_formats() {
    let parent_wf = parse_workflow(
        r#"(ns parent.full-eval
             (:require [runtara.core :as wf]
                       [common.utils :as utils]
                       [workflow.double :as dbl]))

           (def config
             {:name "Full Eval"
              :inputs {:items {:type :array :required true}}
              :state {:stage {:type :string}}})

           (defn run [data]
             (let [_      (wf/log :info "starting" {:id "log-1"})
                   _      (wf/set-state {:stage "running"} {:id "st-1"})
                   st     (wf/get-state)
                   flaky  (wf/try
                            (fn [] (utils/flaky {:x 1} {:id "flaky-call" :max-retries 1 :retry-delay-ms 10}))
                            (fn [err]
                              (cond
                                (= (:category err) "transient") {:recovered (:code err)}
                                :else (wf/fail {:category :permanent :code "FATAL" :message (:message err) :id "fatal"}))))
                   mapped (map-indexed (fn [idx item] (dbl/run {:n item} {:id "call-child"})) (:items data))
                   polled (loop [prev nil i 0] (if (and (< i 5) (< i 2)) (recur (do (wf/delay 5 {:id "tick"}) {:iter i :prev prev}) (inc i)) prev))
                   sig    (wf/wait-for-signal
                            {:id "gate"
                             :on-wait (fn [s] (wf/log :info (:resumeUrl s) {:id "log-sig"}))})]
               {:stage (:stage st)
                :flaky flaky
                :mapped mapped
                :polled polled
                :approved (:approved sig)}))"#,
    )
    .unwrap();

    assert!(validate_workflow(&parent_wf, None).is_empty());
    let fmt = format_workflow(&parent_wf);
    assert_eq!(fmt, format_workflow(&parse_workflow(&fmt).unwrap()));
}

#[test]
fn run_param_styles_and_context_accessors_work_in_validator_and_formatter() {
    // 1. 2-arg `[input ctx]` style with arbitrary data parameter name + ctx map
    let wf = parse_workflow(
        r#"(ns orders.ctx-style
             (:require [runtara.core :as wf]
                       [hubspot :as hubspot]))

           (def config
             {:name "Ctx Style"
              :variables {:env {:type :string :value "prod"}}
              :inputs {:id {:type :string :required true}}})

           (defn run [input ctx]
             (let [order (hubspot/get-order {:id (:id input)})]
               {:id (:id input)
                :name (:name order)
                :env (get-in ctx [:variables :env])
                :inst (get-in ctx [:run :instanceId])}))"#,
    )
    .unwrap();

    assert!(validate_workflow(&wf, Some(&sample_catalog())).is_empty());
    let fmt = format_workflow(&wf);
    assert!(fmt.contains("(defn run [input ctx]"));
    assert_eq!(fmt, format_workflow(&parse_workflow(&fmt).unwrap()));

    // 2. Direct input destructuring `[{:keys [id]} {:keys [variables run]}]`
    let wf2 = parse_workflow(
        r#"(ns orders.destructured
             (:require [runtara.core :as wf]
                       [hubspot :as hubspot]))

           (def config
             {:name "Destructured"
              :variables {:env {:type :string :value "staging"}}
              :inputs {:id {:type :string :required true}}})

           (defn run [{:keys [id]} {:keys [variables run]}]
             (let [order (hubspot/get-order {:id id})]
               {:id id
                :name (:name order)
                :env (:env variables)
                :wf (:workflowId run)}))"#,
    )
    .unwrap();
    assert!(validate_workflow(&wf2, Some(&sample_catalog())).is_empty());
    let fmt2 = format_workflow(&wf2);
    assert!(
        fmt2.contains("(defn run [{:keys [id]} {:keys [variables run]}]"),
        "{fmt2}"
    );
    assert_eq!(fmt2, format_workflow(&parse_workflow(&fmt2).unwrap()));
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
                        (utils/echo {:value item} {:id "echo-item"}))
                      (:items data))
        indexed (vec (map-indexed (fn [idx item]
                                    {:idx idx :val item})
                                  (:items data)))
        bare    (map-indexed (fn [i x] {:i i :x x}) (:items data))]
    {:plain plain :indexed indexed :bare bare}))"#;

    let wf = parse_workflow(src).expect("parses mapv and map-indexed");
    assert!(validate_workflow(&wf, None).is_empty());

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
fn lisp_native_keyword_fns_threading_if_let_first_second_defn_private_and_anon_fn() {
    let src = r#"(ns demo.lisp-native
  (:require [runtara.core :as wf]
            [common.utils :as utils]))

(def config
  {:name "Lisp Native"
   :inputs {:orders {:type :array :required true}
            :customer {:type :object}
            :webhookUrl {:type :string}}})

(defn- valid-qty? [item]
  (<= 1 (:qty item) 100))

(defn- eligible? [item]
  (and (:active item) (valid-qty? item)))

(defn- summarize [item]
  (let [tag (str "ord:" (:id item))]
    {:id (:id item) :tag tag}))

(defn run [data]
  (let [cust-name (-> data :customer :profile :name)
        active    (filter :active (:orders data))
        by-status (group-by :status (:orders data))
        eligible  (filter eligible? (:orders data))
        ids       (->> (:orders data)
                       (filter :active)
                       (mapv :id))
        paid-ids  (mapv #(:id %) (filter #(= (:status %) "paid") (:orders data)))
        summaries (mapv summarize eligible)
        first-id  (-> active first :id)
        second-id (-> active second :id)
        greeting  (if-let [name cust-name]
                    (str "Hi " name)
                    "Hi Guest")
        hook-sent (when-let [url (:webhookUrl data)]
                    (utils/echo {:url url} {:id "notify-hook"}))
        par (let [a (future (utils/echo {:v "A"} {:id "par-a"})) b (future (utils/echo {:v "B"} {:id "par-b"}))] {:a @a :b @b})]
    {:custName cust-name
     :byStatus by-status
     :ids ids
     :paidIds paid-ids
     :summaries summaries
     :firstId first-id
     :secondId second-id
     :greeting greeting
     :hookSent hook-sent
     :par par}))"#;

    let wf = parse_workflow(src).expect("parses all 6 Lisp-native features");
    assert!(
        validate_workflow(&wf, None).is_empty(),
        "unexpected validation diagnostics: {:?}",
        validate_workflow(&wf, None)
    );

    // Format round-trip idempotency
    let fmt1 = format_workflow(&wf);
    let reparsed = parse_workflow(&fmt1).expect("formatted output reparses");
    assert_eq!(fmt1, format_workflow(&reparsed));

    // Visual canvas projection emits pure Binding chips by default (`includePureBindings = true`),
    // and collapses them into edge summaries when `includePureBindings = false`.
    let view = project_flow_graph(&wf, None);
    let node_ids: Vec<&str> = view.nodes.iter().map(|n| n.id.as_str()).collect();
    assert!(node_ids.contains(&"ids"), "{node_ids:?}");
    assert!(node_ids.contains(&"paid-ids"), "{node_ids:?}");
    let ids_node = view.nodes.iter().find(|n| n.id == "ids").unwrap();
    assert_eq!(ids_node.kind, FlowNodeKind::Binding);
    assert_eq!(ids_node.runtime_step_id, None);
    assert!(node_ids.contains(&"notify-hook"), "{node_ids:?}");
    assert!(node_ids.contains(&"par-a"), "{node_ids:?}");
    assert!(node_ids.contains(&"par-b"), "{node_ids:?}");

    let collapsed_view = project_flow_graph_with_options(
        &wf,
        Some(src),
        None,
        &FlowProjectionOptions {
            include_pure_bindings: false,
            include_helpers: true,
        },
    );
    let collapsed_ids: Vec<&str> = collapsed_view.nodes.iter().map(|n| n.id.as_str()).collect();
    assert!(!collapsed_ids.contains(&"ids"), "{collapsed_ids:?}");
    assert!(!collapsed_ids.contains(&"paid-ids"), "{collapsed_ids:?}");
    assert!(
        collapsed_view
            .edges
            .iter()
            .any(|e| e.collapsed_bindings.iter().any(|b| b.binding_name == "ids"))
    );
}

#[test]
fn if_let_shadowing_defn_private_hygiene_and_error_diagnostics() {
    // 1. Exact `if-let` scoping: `else` sees outer binding (not nil)
    let expr = parse_expr("(let [x 42] (if-let [x nil] :then x))").unwrap();
    assert_eq!(
        eval_pure_expr(&expr.node, &EvalContext::default()).unwrap(),
        json!(42)
    );

    // 2. Unbound symbol in `if-let` else branch is caught by validator (L031)
    let wf_unbound =
        parse_workflow(r#"(ns t) (defn run [data] (if-let [x (:a data)] x x))"#).unwrap();
    assert!(
        validate_workflow(&wf_unbound, None)
            .iter()
            .any(|d| d.code == "L031")
    );

    // 3. `if-let` with `{:keys [...]}` destructuring
    let expr_keys = parse_expr("(if-let [{:keys [a]} {:a 7}] a 0)").unwrap();
    assert_eq!(
        eval_pure_expr(&expr_keys.node, &EvalContext::default()).unwrap(),
        json!(7)
    );
    let expr_keys_nil = parse_expr("(if-let [{:keys [a]} nil] a 0)").unwrap();
    assert_eq!(
        eval_pure_expr(&expr_keys_nil.node, &EvalContext::default()).unwrap(),
        json!(0)
    );

    // 4. Capture-avoiding hygiene in `defn-` helper when call-site arg shares name with inner `let`
    let wf_hygiene = parse_workflow(
        r#"(ns t.hygiene)
           (defn- wrap [y]
             (let [x "inner"]
               {:inner x :outer y}))
           (defn run [data]
             (let [x (:val data)]
               (wrap x)))"#,
    )
    .unwrap();
    let res_hygiene = eval_pure_expr(
        &wf_hygiene.body.node,
        &EvalContext::workflow(json!({"val": "caller"}), json!({}), json!({})),
    )
    .unwrap();
    assert_eq!(res_hygiene, json!({"inner": "inner", "outer": "caller"}));

    // 5. Recursive `defn-` rejected with L010
    let err_rec = parse_workflow(
        r#"(ns t) (defn- loop-fn [x] (loop-fn x)) (defn run [data] (loop-fn data))"#,
    )
    .unwrap_err();
    assert_eq!(err_rec.code, "L010");

    // 6. Effectful `defn-` rejected with L030
    let err_eff = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (defn- bad-helper [x] (wf/delay x {:id "d"}))
           (defn run [data] (bad-helper 10))"#,
    )
    .unwrap_err();
    assert_eq!(err_eff.code, "L030");

    // 7. `defn-` declared after `(defn run ...)` rejected with L020
    let err_order =
        parse_workflow(r#"(ns t) (defn run [data] data) (defn- late [x] x)"#).unwrap_err();
    assert_eq!(err_order.code, "L020");

    // 8. Unused `defn-` referencing an unbound var still caught by validator (L031)
    let wf_unused_bad =
        parse_workflow(r#"(ns t) (defn- broken [x] (:a nope)) (defn run [data] data)"#).unwrap();
    assert!(
        validate_workflow(&wf_unused_bad, None)
            .iter()
            .any(|d| d.code == "L031")
    );

    // 9. Wrong arity calling a `defn-` helper rejected with L022
    let err_arity =
        parse_workflow(r#"(ns t) (defn- pair [a b] [a b]) (defn run [data] (pair data))"#)
            .unwrap_err();
    assert_eq!(err_arity.code, "L022");

    // 10. `#(...)` avoids colliding with a variable named `p1` in its body
    let wf_p1 = parse_workflow(
        r#"(ns t)
           (defn run [data]
             (let [p1 (:target data)]
               (filter #(= (:id %) p1) (:items data))))"#,
    )
    .unwrap();
    let res_p1 = eval_pure_expr(
        &wf_p1.body.node,
        &EvalContext::workflow(
            json!({"target": "b", "items": [{"id": "a"}, {"id": "b"}]}),
            json!({}),
            json!({}),
        ),
    )
    .unwrap();
    assert_eq!(res_p1, json!([{"id": "b"}]));
}

#[test]
fn pure_ops_map_vector_transforms_arithmetic_update_and_expr_lowering() {
    let ctx = EvalContext::workflow(
        json!({
            "a": 10,
            "b": 3,
            "price": 25,
            "qty": 4,
            "user": {"id": "u1", "name": "Ada", "secret": "shh", "count": 2, "tags": ["x"]},
            "extra": {"role": "admin"},
            "vec": [10, 20, 30],
            "items": [
                {"id": "i1", "price": 10, "qty": 2},
                {"id": "i2", "price": 30, "qty": 3}
            ]
        }),
        json!({"tax": 0.1}),
        json!({"workflowId": "wf-1"}),
    );

    // Map & vector transforms
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(assoc (:user data) :role :admin :active true)")
                .unwrap()
                .node,
            &ctx
        )
        .unwrap(),
        json!({"id": "u1", "name": "Ada", "secret": "shh", "count": 2, "tags": ["x"], "role": "admin", "active": true})
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(assoc nil :k 1)").unwrap().node, &ctx).unwrap(),
        json!({"k": 1})
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(assoc (:vec data) 1 99 3 40)").unwrap().node,
            &ctx
        )
        .unwrap(),
        json!([10, 99, 30, 40])
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(dissoc (:user data) :secret :missing)")
                .unwrap()
                .node,
            &ctx
        )
        .unwrap(),
        json!({"id": "u1", "name": "Ada", "count": 2, "tags": ["x"]})
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(dissoc nil :a)").unwrap().node, &ctx).unwrap(),
        json!(null)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(merge {:a 1} nil {:b 2 :a 9})").unwrap().node,
            &ctx
        )
        .unwrap(),
        json!({"a": 9, "b": 2})
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(merge nil nil)").unwrap().node, &ctx).unwrap(),
        json!(null)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(select-keys (:user data) [:id :name :nope])")
                .unwrap()
                .node,
            &ctx
        )
        .unwrap(),
        json!({"id": "u1", "name": "Ada"})
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(update (:user data) :count inc)").unwrap().node,
            &ctx
        )
        .unwrap()["count"],
        json!(3)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(update (:user data) :count + 5)").unwrap().node,
            &ctx
        )
        .unwrap()["count"],
        json!(7)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr(r#"(update (:user data) :tags conj "y")"#)
                .unwrap()
                .node,
            &ctx
        )
        .unwrap()["tags"],
        json!(["x", "y"])
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(update (:user data) :count #(* % 10))")
                .unwrap()
                .node,
            &ctx
        )
        .unwrap()["count"],
        json!(20)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(conj [1 2] 3 4)").unwrap().node, &ctx).unwrap(),
        json!([1, 2, 3, 4])
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(conj nil 1)").unwrap().node, &ctx).unwrap(),
        json!([1])
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(conj nil 1 2)").unwrap().node, &ctx).unwrap(),
        json!([1, 2])
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(conj {:a 1} {:b 2})").unwrap().node, &ctx).unwrap(),
        json!({"a": 1, "b": 2})
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(concat [1 2] nil [3] [4 5])").unwrap().node,
            &ctx
        )
        .unwrap(),
        json!([1, 2, 3, 4, 5])
    );
    assert_eq!(
        // A map keeps its literal order.
        eval_pure_expr(&parse_expr("(keys {:b 2 :a 1})").unwrap().node, &ctx).unwrap(),
        json!(["b", "a"])
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(vals {:b 2 :a 1})").unwrap().node, &ctx).unwrap(),
        json!([2, 1])
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(keys {})").unwrap().node, &ctx).unwrap(),
        json!(null)
    );

    // Arithmetic
    assert_eq!(
        eval_pure_expr(&parse_expr("(+)").unwrap().node, &ctx).unwrap(),
        json!(0)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(*)").unwrap().node, &ctx).unwrap(),
        json!(1)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(+ 1 2 3)").unwrap().node, &ctx).unwrap(),
        json!(6)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(- 5)").unwrap().node, &ctx).unwrap(),
        json!(-5)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(- 10 3 2)").unwrap().node, &ctx).unwrap(),
        json!(5)
    );
    assert_eq!(
        eval_pure_expr(
            &parse_expr("(* (:price data) (:qty data))").unwrap().node,
            &ctx
        )
        .unwrap(),
        json!(100)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(/ 6 2)").unwrap().node, &ctx).unwrap(),
        json!(3)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(/ 10.0 4)").unwrap().node, &ctx).unwrap(),
        json!(2.5)
    );
    // A division that does not come out even gives a decimal.
    assert_eq!(
        eval_pure_expr(&parse_expr("(/ 4)").unwrap().node, &ctx).unwrap(),
        json!(0.25)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(/ 4.0)").unwrap().node, &ctx).unwrap(),
        json!(0.25)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(quot -10 3)").unwrap().node, &ctx).unwrap(),
        json!(-3)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(rem -10 3)").unwrap().node, &ctx).unwrap(),
        json!(-1)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(mod -10 3)").unwrap().node, &ctx).unwrap(),
        json!(2)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(inc 41)").unwrap().node, &ctx).unwrap(),
        json!(42)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(dec 42)").unwrap().node, &ctx).unwrap(),
        json!(41)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(min 5 2 9 1)").unwrap().node, &ctx).unwrap(),
        json!(1)
    );
    assert_eq!(
        eval_pure_expr(&parse_expr("(max 5 2 9 1)").unwrap().node, &ctx).unwrap(),
        json!(9)
    );

    // Runtime error semantics
    assert!(matches!(
        eval_pure_expr(&parse_expr("(/ 10 0)").unwrap().node, &ctx),
        Err(EvalError::DivisionByZero)
    ));
    assert!(matches!(
        eval_pure_expr(&parse_expr("(quot 10 0)").unwrap().node, &ctx),
        Err(EvalError::DivisionByZero)
    ));
    assert!(matches!(
        eval_pure_expr(&parse_expr("(mod 10 0)").unwrap().node, &ctx),
        Err(EvalError::DivisionByZero)
    ));
    assert!(matches!(
        eval_pure_expr(&parse_expr("(assoc [1 2] 5 99)").unwrap().node, &ctx),
        Err(EvalError::IndexOutOfBounds { .. })
    ));
    assert!(matches!(
        eval_pure_expr(&parse_expr(r#"(+ 1 "two")"#).unwrap().node, &ctx),
        Err(EvalError::TypeError { .. })
    ));

    // Full workflow parse -> validate -> format round-trip -> ExecutionGraph lowering with MappingValue::Expr
    let wf_src = r#"(ns demo.pure-ops
  (:require [runtara.core :as wf]))

(def config
  {:name "Pure Ops"
   :inputs {:order {:type :object :required true}
            :items {:type :array :required true}
            :nums {:type :array :required true}}})

(defn- line-total [item]
  (* (:price item) (:qty item)))

(defn run [data]
  (let [subtotal (* (:price (:order data)) (:qty (:order data)))
        enriched (-> (:order data)
                     (dissoc :internal)
                     (assoc :subtotal subtotal)
                     (update :count inc)
                     (merge {:currency "USD"}))
        big      (filter #(> (line-total %) 50) (:items data))
        bumped   (mapv inc (:nums data))]
    {:enriched enriched
     :summary (select-keys enriched [:id :subtotal :count :currency])
     :bigCount (count big)
     :bumped bumped
     :discount (if (>= subtotal 100) 0.2 0.05)}))"#;

    let wf = parse_workflow(wf_src).expect("pure-ops workflow parses");
    let diags = validate_workflow(&wf, None);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");

    let fmt1 = format_workflow(&wf);
    let reparsed = parse_workflow(&fmt1).expect("formatted pure-ops reparses");
    assert_eq!(fmt1, format_workflow(&reparsed));
}

#[test]
fn pure_core_completion_ops_threading_destructuring_and_pure_mapv() {
    let reqs = parse_require_specs(r#"(require '[runtara.string :as str])"#).unwrap();
    let pe = |src: &str| parse_expr_with_requires(src, &reqs).unwrap().node;
    let ctx = EvalContext::workflow(
        json!({
            "order": {"shipping": {"cost": 5, "carrier": "ups"}, "items": [{"qty": 2}]},
            "nums": [3, 1, 2, 1, 3],
            "users": [
                {"name": "Bob", "age": 30},
                {"name": "Ada", "age": 25, "email": "ada@example.com"}
            ],
            "nested": [1, [2, [3, 4]], 5],
            "text": "  Hello, World!  "
        }),
        json!({}),
        json!({}),
    );

    // 1. Nested map updates: assoc-in & update-in
    assert_eq!(
        eval_pure_expr(
            &pe(r#"(assoc-in (:order data) [:shipping :cost] 10)"#),
            &ctx
        )
        .unwrap()["shipping"]["cost"],
        json!(10)
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(assoc-in nil [:a :b] 42)"#), &ctx).unwrap(),
        json!({"a": {"b": 42}})
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(assoc-in (:order data) [:items 0 :qty] 9)"#), &ctx).unwrap()["items"]
            [0]["qty"],
        json!(9)
    );
    assert_eq!(
        eval_pure_expr(
            &pe(r#"(update-in (:order data) [:shipping :cost] + 7)"#),
            &ctx
        )
        .unwrap()["shipping"]["cost"],
        json!(12)
    );
    assert_eq!(
        eval_pure_expr(
            &pe(r#"(update-in (:order data) [:shipping :carrier] str/upper-case)"#),
            &ctx
        )
        .unwrap()["shipping"]["carrier"],
        json!("UPS")
    );

    // 2. Pure sequence / vector basics
    assert_eq!(
        eval_pure_expr(&pe("(last [10 20 30])"), &ctx).unwrap(),
        json!(30)
    );
    assert_eq!(eval_pure_expr(&pe("(last [])"), &ctx).unwrap(), json!(null));
    assert_eq!(
        eval_pure_expr(&pe("(rest [10 20 30])"), &ctx).unwrap(),
        json!([20, 30])
    );
    assert_eq!(eval_pure_expr(&pe("(rest [])"), &ctx).unwrap(), json!([]));
    assert_eq!(eval_pure_expr(&pe("(rest nil)"), &ctx).unwrap(), json!([]));
    assert_eq!(
        eval_pure_expr(&pe("(nth [10 20] 1)"), &ctx).unwrap(),
        json!(20)
    );
    assert_eq!(
        eval_pure_expr(&pe("(nth nil 0)"), &ctx).unwrap(),
        json!(null)
    );
    assert_eq!(
        eval_pure_expr(&pe("(nth [10] 5 :missing)"), &ctx).unwrap(),
        json!("missing")
    );
    assert!(matches!(
        eval_pure_expr(&pe("(nth [10] 5)"), &ctx),
        Err(EvalError::IndexOutOfBounds { .. })
    ));
    assert_eq!(
        eval_pure_expr(&pe("(take 2 [1 2 3 4])"), &ctx).unwrap(),
        json!([1, 2])
    );
    assert_eq!(
        eval_pure_expr(&pe("(drop 2 [1 2 3 4])"), &ctx).unwrap(),
        json!([3, 4])
    );
    assert_eq!(
        eval_pure_expr(&pe("(distinct (:nums data))"), &ctx).unwrap(),
        json!([3, 1, 2])
    );
    assert_eq!(
        eval_pure_expr(&pe("(reverse [1 2 3])"), &ctx).unwrap(),
        json!([3, 2, 1])
    );
    assert_eq!(
        eval_pure_expr(&pe("(flatten (:nested data))"), &ctx).unwrap(),
        json!([1, 2, 3, 4, 5])
    );
    assert_eq!(
        eval_pure_expr(&pe("(flatten {:a 1})"), &ctx).unwrap(),
        json!([])
    );
    assert_eq!(
        eval_pure_expr(&pe("(mapcat (fn [x] [x (* x 10)]) [1 2])"), &ctx).unwrap(),
        json!([1, 10, 2, 20])
    );
    assert_eq!(
        eval_pure_expr(&pe("(some :email (:users data))"), &ctx).unwrap(),
        json!("ada@example.com")
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(some #{"b" "c"} ["a" "c" "b"])"#), &ctx).unwrap(),
        json!("c")
    );
    assert_eq!(
        eval_pure_expr(&pe("(every? pos? [1 2 3])"), &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(&pe("(every? pos? [])"), &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(&pe("(mapv :name (sort-by :age (:users data)))"), &ctx).unwrap(),
        json!(["Ada", "Bob"])
    );

    // 3. Pure bounded `reduce`
    assert_eq!(
        eval_pure_expr(&pe("(reduce + [1 2 3 4])"), &ctx).unwrap(),
        json!(10)
    );
    assert_eq!(
        eval_pure_expr(&pe("(reduce + [])"), &ctx).unwrap(),
        json!(0)
    );
    assert_eq!(
        eval_pure_expr(&pe("(reduce * [])"), &ctx).unwrap(),
        json!(1)
    );
    assert_eq!(
        eval_pure_expr(&pe("(reduce + 100 [1 2 3])"), &ctx).unwrap(),
        json!(106)
    );
    assert_eq!(
        eval_pure_expr(
            &pe("(reduce (fn [m u] (assoc m (:name u) (:age u))) {} (:users data))"),
            &ctx
        )
        .unwrap(),
        json!({"Bob": 30, "Ada": 25})
    );

    // 4. Basic `runtara.string` ops (including `str/split` limit rules)
    assert_eq!(
        eval_pure_expr(&pe("(str/trim (:text data))"), &ctx).unwrap(),
        json!("Hello, World!")
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/lower-case "AbC")"#), &ctx).unwrap(),
        json!("abc")
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/upper-case "AbC")"#), &ctx).unwrap(),
        json!("ABC")
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/blank? "  \t\n ")"#), &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/blank? nil)"#), &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/blank? "x")"#), &ctx).unwrap(),
        json!(false)
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/join ", " ["a" nil 1])"#), &ctx).unwrap(),
        json!("a, , 1")
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/join ["a" "b"])"#), &ctx).unwrap(),
        json!("ab")
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/replace "foo-bar-foo" "foo" "baz")"#), &ctx).unwrap(),
        json!("baz-bar-baz")
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/split "a,b," #",")"#), &ctx).unwrap(),
        json!(["a", "b"])
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/split "a,b," #"," -1)"#), &ctx).unwrap(),
        json!(["a", "b", ""])
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/split "a,b,c" #"," 2)"#), &ctx).unwrap(),
        json!(["a", "b,c"])
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/split "a  b\tc" #"\s+")"#), &ctx).unwrap(),
        json!(["a", "b", "c"])
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/split "1.2.3" #"\.")"#), &ctx).unwrap(),
        json!(["1", "2", "3"])
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/split "" #",")"#), &ctx).unwrap(),
        json!([""])
    );
    assert_eq!(
        eval_pure_expr(&pe(r#"(str/split ",,," #",")"#), &ctx).unwrap(),
        json!([])
    );
    // Unsupported regex metacharacter rejected statically with L015
    let bad_regex = parse_expr_with_requires(r#"(str/split "a1b" #"[0-9]+")"#, &reqs).unwrap_err();
    assert_eq!(bad_regex.code, "L015");
    // Bare regex outside `str/split` rejected with L010
    let bare_regex = parse_expr_with_requires(r#"#",""#, &reqs).unwrap_err();
    assert_eq!(bare_regex.code, "L010");

    // 5. Small math & numeric predicates
    assert_eq!(eval_pure_expr(&pe("(abs -42)"), &ctx).unwrap(), json!(42));
    assert_eq!(eval_pure_expr(&pe("(abs -3.5)"), &ctx).unwrap(), json!(3.5));
    assert_eq!(eval_pure_expr(&pe("(zero? 0)"), &ctx).unwrap(), json!(true));
    assert_eq!(eval_pure_expr(&pe("(pos? 1)"), &ctx).unwrap(), json!(true));
    assert_eq!(eval_pure_expr(&pe("(neg? -1)"), &ctx).unwrap(), json!(true));
    assert_eq!(eval_pure_expr(&pe("(even? 4)"), &ctx).unwrap(), json!(true));
    assert_eq!(eval_pure_expr(&pe("(odd? 5)"), &ctx).unwrap(), json!(true));
    assert!(matches!(
        eval_pure_expr(&pe("(even? 2.0)"), &ctx),
        Err(EvalError::TypeError { .. })
    ));
    assert_eq!(eval_pure_expr(&pe("(int 3.9)"), &ctx).unwrap(), json!(3));
    assert_eq!(eval_pure_expr(&pe("(int -3.9)"), &ctx).unwrap(), json!(-3));
    assert_eq!(eval_pure_expr(&pe("(double 3)"), &ctx).unwrap(), json!(3.0));

    // 6. Condition threading: `some->`, `some->>`, `cond->`, `cond->>`
    assert_eq!(
        eval_pure_expr(&pe("(some-> nil inc)"), &ctx).unwrap(),
        json!(null)
    );
    assert_eq!(
        eval_pure_expr(&pe("(some-> false not)"), &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_pure_expr(&pe("(some-> 0 inc)"), &ctx).unwrap(),
        json!(1)
    );
    assert_eq!(
        eval_pure_expr(&pe("(some->> [1 2 3] (mapv inc) (reduce + 0))"), &ctx).unwrap(),
        json!(9)
    );
    assert_eq!(
        eval_pure_expr(
            &pe("(cond-> {:a 1} true (assoc :b 2) false (assoc :c 3))"),
            &ctx
        )
        .unwrap(),
        json!({"a": 1, "b": 2})
    );
    assert_eq!(
        eval_pure_expr(
            &pe("(cond->> [1 2 3] true (mapv inc) false (take 1))"),
            &ctx
        )
        .unwrap(),
        json!([2, 3, 4])
    );

    // 7. Destructuring polish: vector `[a b & more]` and `:or` defaults (absent vs explicit nil!)
    assert_eq!(
        eval_pure_expr(
            &pe("(let [[a b & more] [10 20 30 40]] {:a a :b b :more more})"),
            &ctx
        )
        .unwrap(),
        json!({"a": 10, "b": 20, "more": [30, 40]})
    );
    assert_eq!(
        eval_pure_expr(
            &pe("(let [[a b & more] [10 20]] {:a a :b b :more more})"),
            &ctx
        )
        .unwrap(),
        json!({"a": 10, "b": 20, "more": null})
    );
    assert_eq!(
        eval_pure_expr(
            &pe("(let [{:keys [a b c] :or {b 99 c 77}} {:a 1 :b nil}] [a b c])"),
            &ctx
        )
        .unwrap(),
        json!([1, null, 77])
    );

    // 8. Full workflow with `(defn run [{:keys [...] :or {...}}])`, pure `mapv` inside `defn-`
    // and inline maps, `reduce`, `str/split`, `some->`, `cond->`, vector destructuring -> round-trip & lower!
    let wf_src = r#"(ns demo.pure-core-full
  (:require [runtara.string :as str]))

(def config {:name "Pure Core Full"})

(defn- normalize-tags [raw]
  (->> (str/split raw #",")
       (mapv str/trim)
       (filter #(not (str/blank? %)))
       (mapv str/lower-case)
       distinct))

(defn run [{:keys [tags prices limit] :or {limit 2}}]
  (let [[first-p second-p & rest-p] (sort-by identity prices)
        norm (normalize-tags tags)
        total (reduce + 0 prices)]
    {:tags (take limit norm)
     :joined (str/join "|" norm)
     :first first-p
     :second second-p
     :rest rest-p
     :total total
     :doubled (mapv #(* % 2) prices)}))"#;
    // Wait: `identity` isn't a core symbol yet — use `#(%)` -> `(fn [x] x)`!
    let wf_src = wf_src.replace("(sort-by identity prices)", "(sort-by (fn [x] x) prices)");
    let wf = parse_workflow(&wf_src).expect("pure-core-full parses");
    let diags = validate_workflow(&wf, None);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");

    let fmt1 = format_workflow(&wf);
    let reparsed = parse_workflow(&fmt1).expect("formatted pure-core-full reparses");
    assert_eq!(fmt1, format_workflow(&reparsed));

    // Effectful callback inside `reduce` is rejected statically by L030!
    let bad_reduce = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (defn run [data]
             (reduce (fn [acc x] (wf/log :info "no" {:id "l"}) (+ acc x)) 0 (:nums data)))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&bad_reduce, None)
            .iter()
            .any(|d| d.code == "L030")
    );
}

#[test]
fn helper_round_trip_preserves_defn_private_and_call_sites() {
    let src = r#"(ns demo.helpers
  (:require [runtara.core :as wf]
            [crm :as crm]))

(def config
  {:name "Helper Round Trip"
   :inputs {:items {:type :array :required true}}})

(defn- eligible? [item]
  (and (= (:status item) "active") (> (:amount item) 0)))

(defn- line-total [item]
  (* (:amount item) (:qty item 1)))

(defn- sum-acc [acc item]
  (+ acc (line-total item)))

(defn run [data]
  (let [valid (filter eligible? (:items data))
        totals (mapv line-total valid)
        grand (reduce sum-acc 0 valid)
        res (crm/sync {:total grand :count (count totals)})]
    {:res res :grand grand}))"#;

    let wf = parse_workflow(src).expect("helper workflow parses");
    assert_eq!(wf.helpers.len(), 3);
    assert!(validate_workflow(&wf, None).is_empty());

    let fmt1 = format_workflow(&wf);
    assert!(fmt1.contains("(defn- eligible? [item]"), "{fmt1}");
    assert!(fmt1.contains("(defn- line-total [item]"), "{fmt1}");
    assert!(fmt1.contains("(defn- sum-acc [acc item]"), "{fmt1}");
    // Point-free helper callbacks print as written, not as their `fn` expansion.
    assert!(fmt1.contains("(filter eligible? (:items data))"), "{fmt1}");
    assert!(fmt1.contains("(mapv line-total valid)"), "{fmt1}");
    assert!(fmt1.contains("(reduce sum-acc 0 valid)"), "{fmt1}");

    let reparsed = parse_workflow(&fmt1).expect("formatted helper workflow reparses");
    assert_eq!(fmt1, format_workflow(&reparsed));

    let view =
        project_flow_graph_with_options(&wf, Some(src), None, &FlowProjectionOptions::default());
    assert_eq!(view.helpers.len(), 3);
    let valid_node = view.nodes.iter().find(|n| n.id == "valid").unwrap();
    assert!(valid_node.calls_helpers.contains(&"eligible?".to_string()));
    let totals_node = view.nodes.iter().find(|n| n.id == "totals").unwrap();
    assert!(
        totals_node
            .calls_helpers
            .contains(&"line-total".to_string())
    );
    let grand_node = view.nodes.iter().find(|n| n.id == "grand").unwrap();
    assert!(grand_node.calls_helpers.contains(&"sum-acc".to_string()));

    let eligible_summary = view.helpers.iter().find(|h| h.name == "eligible?").unwrap();
    assert_eq!(eligible_summary.called_by, vec!["valid"]);
    assert!(
        eligible_summary
            .source_snippet
            .as_deref()
            .unwrap()
            .contains("defn- eligible?")
    );

    // Verify pure eval still executes HelperCall identically via `inlined`.
    let sum_expr = parse_workflow(
        r#"(ns t)
           (defn- double-x [x] (* x 2))
           (defn- quad-x [x] (+ (double-x x) (double-x x)))
           (defn run [data] (quad-x (:n data)))"#,
    )
    .unwrap();
    let eval_val = eval_pure_expr(
        &sum_expr.body.node,
        &EvalContext::workflow(json!({"n": 7}), json!({}), json!({})),
    )
    .unwrap();
    assert_eq!(eval_val, json!(28));
    let quad_fmt1 = format_workflow(&sum_expr);
    assert!(quad_fmt1.contains("(double-x x)"));
    assert!(quad_fmt1.contains("(quad-x (:n data))"));
    let quad_reparsed = parse_workflow(&quad_fmt1).unwrap();
    assert_eq!(quad_fmt1, format_workflow(&quad_reparsed));
}

#[test]
fn dataflow_analyzer_covers_scopes_shadowing_parallel_containers_state_and_bridging() {
    let src = r#"(ns demo.dataflow
  (:require [runtara.core :as wf]
            [crm :as crm]
            [erp :as erp]))

(def config
  {:name "Dataflow Full"
   :carry-state-forward true
   :state {:cursor {:type :string}}})

(defn run [{:keys [customerId items] :or {items []}} {:keys [variables]}]
  (let [x (:env variables)
        y (str "id:" customerId ":" x)
        x "shadowed"
        left (future (crm/fetch {:id customerId}))
        right (future (erp/stock {:env x}))
        _ (wf/set-state {:cursor (:id @left)} {:id "save-cursor"})
        cur (wf/get-state {:id "read-cursor"})
        batches ^{:id "split-items"} (map-indexed (fn [idx item] (let [tagged {:item item :idx idx :cur cur}]
                      (crm/process {:payload tagged} {:id "proc-item"}))) items)
        polled ^{:id "poll-job"} (loop [prev nil loop-i 0] (if (and (< loop-i 3) (< loop-i 2)) (recur (crm/poll {:prev prev :i loop-i} {:id "poll-step"}) (inc loop-i)) prev))
        guarded (wf/try
                  (fn [] (crm/risky {:b batches} {:id "risky-step"}))
                  (fn [err]
                    (wf/log :warning (str (:code err)) {:id "log-err"})))]
    {:y y
     :left @left
     :rightVal @right
     :cur cur
     :polled polled
     :guarded guarded}))"#;

    let wf = parse_workflow(src).expect("dataflow workflow parses");
    let analysis = analyze_dataflow(&wf);

    // WorkflowInput reads from "start"
    let y_reads = &analysis.reads_by_node["y"];
    assert!(y_reads.iter().any(|r| r.binding == "customerId"
        && r.producer_node_id == "start"
        && r.kind == DataFlowKind::WorkflowInput));
    assert!(
        y_reads.iter().any(|r| r.binding == "x"
            && r.producer_node_id == "x"
            && r.kind == DataFlowKind::Binding)
    );

    // Lexical shadowing: `right` branch sees second `x` (`x:2`), NOT first `x`
    let right_reads = &analysis.reads_by_node["right"];
    assert!(
        right_reads
            .iter()
            .any(|r| r.binding == "x" && r.producer_node_id == "x:2")
    );
    assert!(!right_reads.iter().any(|r| r.producer_node_id == "x"));

    // Future attribution: `(:id @left)` -> "left", `@right` -> "right"
    let save_reads = &analysis.reads_by_node["save-cursor"];
    assert!(
        save_reads
            .iter()
            .any(|r| r.path == vec!["left", "id"] && r.producer_node_id == "left"),
        "{save_reads:?}"
    );
    let finish_reads = &analysis.reads_by_node["finish"];
    assert!(
        finish_reads
            .iter()
            .any(|r| r.path == vec!["left"] && r.producer_node_id == "left"),
        "{finish_reads:?}"
    );
    assert!(
        finish_reads
            .iter()
            .any(|r| r.path == vec!["right"] && r.producer_node_id == "right"),
        "{finish_reads:?}"
    );

    // State flow: `read-cursor` reads `cursor` written by `save-cursor`
    let cur_reads = &analysis.reads_by_node["read-cursor"];
    assert!(cur_reads.iter().any(|r| r.binding == "cursor"
        && r.producer_node_id == "save-cursor"
        && r.kind == DataFlowKind::State));

    // Container ScopeVar: split item/idx, while prev/loop-i, try err
    let tagged_reads = &analysis.reads_by_node["tagged"];
    assert!(tagged_reads.iter().any(|r| r.binding == "item"
        && r.producer_node_id == "split-items"
        && r.kind == DataFlowKind::ScopeVar));
    assert!(tagged_reads.iter().any(|r| r.binding == "idx"
        && r.producer_node_id == "split-items"
        && r.kind == DataFlowKind::ScopeVar));
    let poll_step_reads = &analysis.reads_by_node["poll-step"];
    assert!(poll_step_reads.iter().any(|r| r.binding == "prev"
        && r.producer_node_id == "poll-job"
        && r.kind == DataFlowKind::ScopeVar));
    let log_err_reads = &analysis.reads_by_node["log-err"];
    assert!(log_err_reads.iter().any(|r| r.binding == "err"
        && r.producer_node_id == "guarded"
        && r.kind == DataFlowKind::ScopeVar));

    // Transitive bridging when include_pure_bindings == false:
    // "start" (variables) -> x -> y -> "finish" => "variables → x → y"
    let bridged = project_dataflow_edges(&analysis, false);
    assert!(
        bridged.iter().any(|e| {
            e.from_node_id == "start"
                && e.to_node_id == "finish"
                && e.transitive
                && e.kind == DataFlowKind::WorkflowInput
                && e.binding == "variables → x → y"
        }),
        "{bridged:?}"
    );
}

#[test]
fn diagnostic_node_id_and_source_span_view_attach_deepest_enclosing_node() {
    let src = r#"(ns demo.diag
  (:require [runtara.core :as wf]
            [http :as http]))

(defn- helper-bad [x]
  (+ x missing-in-helper))

(defn run [data]
  (wf/try
    (fn []
      (let [resp (http/request {:url missing-in-agent})]
        {:body (:body resp)}))
    (fn [err]
      (wf/log :error (:message err) {:id "log-err"}))))"#;

    let wf = parse_workflow(src).expect("parses for validation");
    let diags = validate_workflow(&wf, None);
    let helper_diag = diags
        .iter()
        .find(|d| d.message.contains("missing-in-helper"))
        .expect("helper diagnostic present");
    assert_eq!(
        helper_diag.node_id, None,
        "defn- diagnostic must not attach to start"
    );

    let agent_diag = diags
        .iter()
        .find(|d| d.message.contains("missing-in-agent"))
        .expect("agent diagnostic present");
    assert_eq!(agent_diag.node_id.as_deref(), Some("resp"));

    let view =
        project_flow_graph_with_options(&wf, Some(src), None, &FlowProjectionOptions::default());
    let resp_node = view.nodes.iter().find(|n| n.id == "resp").unwrap();
    assert!(resp_node.span.start < resp_node.span.end);
    assert!(resp_node.span.start_line >= 10);
    assert!(resp_node.span.end_line >= resp_node.span.start_line);
    assert!(
        resp_node
            .source_snippet
            .as_deref()
            .unwrap()
            .contains("http/request")
    );

    // Offset inside `resp` returns `resp` (not enclosing `try` or `start`)
    let hit = find_node_at_offset(&view.nodes, agent_diag.span.start).unwrap();
    assert_eq!(hit.id, "resp");
    // Default span 0..0 returns None
    assert!(find_node_at_span(&view.nodes, 0, 0).is_none());
}

#[test]
fn enriched_flow_graph_covers_all_21_node_kinds_and_corpus_runtime_step_ids() {
    // Verify runtime_step_id parity expectations across all 12 CORPUS workflows.
    let expected_step_ids: &[&[(&str, Option<&str>)]] = &[
        // 0: 01_linear_agent
        &[
            ("start", None),
            ("customer", Some("customer")),
            ("finish", Some("finish_1")),
        ],
        // 1: 02_branching_if_case_cond
        &[
            ("start", None),
            ("tier", None),
            ("case:1", Some("cond_1")),
            ("if:2", None),
            ("bad-status", Some("bad-status")),
            ("finish", Some("finish_4")),
        ],
        // 2: 03_parallel_fanout_join
        &[
            ("start", None),
            ("parallel:1", None),
            ("order", Some("order")),
            ("stock", Some("stock")),
            ("finish", Some("finish_9")),
        ],
        // 3: 04_split_nested_and_options
        &[
            ("start", None),
            ("batches", Some("batches")),
            ("reserve-lines", Some("reserve-lines")),
            ("reserve-sku", Some("reserve-sku")),
            ("finish", Some("finish_1")),
        ],
        // 4: 05_while_polling_loop
        &[
            ("start", None),
            ("polled", Some("polled")),
            ("backoff", Some("backoff")),
            ("check-job", Some("check-job")),
            ("finish", Some("finish_1")),
        ],
        // 5: 06_filter_and_group_by
        &[
            ("start", None),
            ("active", None),
            ("grouped", None),
            ("finish", Some("finish_1")),
        ],
        // 6: 07_wait_for_signal_with_on_wait
        &[
            ("start", None),
            ("decision", Some("decision")),
            ("notify-approver", Some("notify-approver")),
            ("finish", Some("finish_1")),
        ],
        // 7: 08_wait_for_instances
        &[
            ("start", None),
            ("settled", Some("settled")),
            ("finish", Some("finish_1")),
        ],
        // 8: 09_try_catch_error_routing
        &[
            ("start", None),
            ("try:1", None),
            ("resp", Some("resp")),
            ("warn-transient", Some("warn-transient")),
            ("fatal-err", Some("fatal-err")),
            ("finish", Some("finish_4")),
        ],
        // 9: 10_ai_agent_full
        &[
            ("start", None),
            ("reply", Some("reply")),
            ("finish", Some("finish_3")),
        ],
        // 10: 11_state_and_label_concurrency
        &[
            ("start", None),
            ("prev", Some("prev")),
            ("mark-done", Some("mark-done")),
            ("finish", Some("finish_1")),
        ],
        // 11: 12_embed_delay_log_error
        &[
            ("start", None),
            ("log-start", Some("log-start")),
            ("initial-wait", Some("initial-wait")),
            ("child", Some("child")),
            ("if:1", Some("cond_1")),
            ("err-child", Some("err-child")),
            ("finish", Some("finish_2")),
        ],
    ];

    let mut seen_kinds: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (idx, entry) in CORPUS.iter().enumerate() {
        let wf = parse_workflow(entry.lisp).expect(entry.name);
        let view = project_flow_graph_with_options(
            &wf,
            Some(entry.lisp),
            None,
            &FlowProjectionOptions::default(),
        );
        for n in &view.nodes {
            seen_kinds.insert(
                serde_json::to_value(n.kind)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string(),
            );
        }
        for (node_id, expected_rt) in expected_step_ids[idx] {
            let node = view
                .nodes
                .iter()
                .find(|n| n.id == *node_id)
                .unwrap_or_else(|| panic!("{} missing node {node_id}", entry.name));
            assert_eq!(
                node.runtime_step_id.as_deref(),
                *expected_rt,
                "{} node {node_id} runtime_step_id mismatch",
                entry.name
            );
        }
    }

    // Also project a Cond node directly to cover FlowNodeKind::Cond (so all 21 kinds are covered).
    let cond_wf = parse_workflow(
        r#"(ns demo.cond
  (:require [runtara.core :as wf]))
(defn run [data]
  (cond
    (:a data) (wf/log :info "a" {:id "log-a"})
    (:b data) (wf/log :info "b" {:id "log-b"})
    :else "done"))"#,
    )
    .unwrap();
    let cond_view = project_flow_graph(&cond_wf, None);
    for n in &cond_view.nodes {
        seen_kinds.insert(
            serde_json::to_value(n.kind)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    let cond_node = cond_view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Cond)
        .unwrap();
    assert_eq!(cond_node.runtime_step_id.as_deref(), Some("cond_1"));

    assert_eq!(
        seen_kinds.len(),
        21,
        "expected all 21 FlowNodeKind variants, got {seen_kinds:?}"
    );
}

#[test]
fn dataflow_destructuring_wait_on_wait_carry_state_and_line_index_utf8() {
    let src = r#"(ns demo.extra
  (:require [runtara.core :as wf]
            [notify :as notify]))

(def config
  {:name "Extra Coverage"
   :durable true
   :carry-state-forward true
   :state {:stage {:type :string}}})

(defn run [data]
  (let [initial (wf/get-state {:id "init-state"})
        {:keys [a b] :or {b (:fallback data)}} (:meta data)
        [first-v & rest-v] (:arr data)
        sig (wf/wait-for-signal
              {:id "wait-sig"
               :timeout-ms 5000
               :on-wait (fn [sig-id]
                          (notify/send {:sig sig-id :stage (:stage initial)} {:id "on-wait-notify"}))})]
    {:a a :b b :first first-v :rest rest-v :sig sig}))"#;

    let wf = parse_workflow(src).expect("extra workflow parses");
    let df = analyze_dataflow(&wf);

    // carry-state-forward true -> init-state reads "stage" from "start"
    assert!(df.reads_by_node["init-state"].iter().any(|r| {
        r.binding == "stage" && r.producer_node_id == "start" && r.kind == DataFlowKind::State
    }));

    // on-wait signal_var -> ScopeVar on "wait-sig"
    assert!(df.reads_by_node["on-wait-notify"].iter().any(|r| {
        r.binding == "sig-id"
            && r.producer_node_id == "wait-sig"
            && r.kind == DataFlowKind::ScopeVar
    }));

    // Keys + Vector destructuring writes & finish reads
    assert!(df.reads_by_node["finish"].iter().any(|r| r.binding == "a"));
    assert!(df.reads_by_node["finish"].iter().any(|r| r.binding == "b"));
    assert!(
        df.reads_by_node["finish"]
            .iter()
            .any(|r| r.binding == "first-v")
    );
    assert!(
        df.reads_by_node["finish"]
            .iter()
            .any(|r| r.binding == "rest-v")
    );

    // include_helpers = false hides helpers, WorkflowConfigSummary carries config
    let view_no_helpers = project_flow_graph_with_options(
        &wf,
        Some(src),
        None,
        &FlowProjectionOptions {
            include_pure_bindings: true,
            include_helpers: false,
        },
    );
    assert!(view_no_helpers.helpers.is_empty());
    assert_eq!(view_no_helpers.config.carry_state_forward, Some(true));
    assert_eq!(view_no_helpers.config.durable, Some(true));

    // LineIndex multi-byte UTF-8 col counting
    let utf8_src = "(ns a)\n; café\n(defn run [data] data)";
    let li = LineIndex::new(utf8_src);
    // Line 2 is "; café\n": ';' is col 1, ' ' col 2, 'c' col 3, 'a' col 4, 'f' col 5, 'é' col 6, end col 7
    let line2_end = utf8_src.find("\n(defn").unwrap();
    assert_eq!(li.line_col(line2_end), (2, 7));
}

#[test]
fn collapsed_bindings_per_branch_and_container_tails_preserve_ownership() {
    let opts_collapsed = FlowProjectionOptions {
        include_pure_bindings: false,
        include_helpers: true,
    };

    // 1. If: effectful `then`, pure `let` in `else` -> `then -> merge` has empty collapsed_bindings;
    //    `else -> merge` owns `fallback`.
    let if_src = r#"(ns demo.if-collapsed
  (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (if (:flag data)
    (http/request {:url (:u1 data)} {:id "req-true"})
    (let [fallback (str (:base data) "/default")]
      fallback)))"#;
    let if_wf = parse_workflow(if_src).unwrap();
    let if_view = project_flow_graph_with_options(&if_wf, Some(if_src), None, &opts_collapsed);
    let merge_id = if_view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Merge)
        .unwrap()
        .id
        .clone();
    let then_to_merge = if_view
        .edges
        .iter()
        .find(|e| e.from == "req-true" && e.to == merge_id)
        .unwrap();
    assert!(
        then_to_merge.collapsed_bindings.is_empty(),
        "then branch must NOT receive else's collapsed bindings: {:?}",
        then_to_merge.collapsed_bindings
    );
    let else_to_merge = if_view
        .edges
        .iter()
        .find(|e| e.from == "if:1" && e.to == merge_id && e.label.as_deref() == Some("false"))
        .unwrap();
    assert_eq!(
        else_to_merge
            .collapsed_bindings
            .iter()
            .map(|b| b.binding_name.as_str())
            .collect::<Vec<_>>(),
        vec!["fallback"]
    );

    // 2. Case: effectful 1st arm, pure `let` in 2nd arm and `:else` -> each arm owns its own.
    let case_src = r#"(ns demo.case-collapsed
  (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (case (:kind data)
    "a" (http/request {:url (:u1 data)} {:id "req-a"})
    "b" (let [b-val (str "b:" (:id data))] b-val)
    (let [else-val (str "other:" (:id data))] else-val)))"#;
    let case_wf = parse_workflow(case_src).unwrap();
    let case_view =
        project_flow_graph_with_options(&case_wf, Some(case_src), None, &opts_collapsed);
    let case_merge = case_view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Merge)
        .unwrap()
        .id
        .clone();
    let arm0_edge = case_view
        .edges
        .iter()
        .find(|e| e.from == "req-a" && e.to == case_merge)
        .unwrap();
    assert!(arm0_edge.collapsed_bindings.is_empty());
    let arm1_edge = case_view
        .edges
        .iter()
        .find(|e| e.from == "case:1" && e.to == case_merge && e.label.as_deref() == Some("\"b\""))
        .unwrap();
    assert_eq!(
        arm1_edge
            .collapsed_bindings
            .iter()
            .map(|b| b.binding_name.as_str())
            .collect::<Vec<_>>(),
        vec!["b-val"]
    );
    let case_else_edge = case_view
        .edges
        .iter()
        .find(|e| e.from == "case:1" && e.to == case_merge && e.label.as_deref() == Some("else"))
        .unwrap();
    assert_eq!(
        case_else_edge
            .collapsed_bindings
            .iter()
            .map(|b| b.binding_name.as_str())
            .collect::<Vec<_>>(),
        vec!["else-val"]
    );

    // 3. Cond: effectful 1st arm, pure `let` in 2nd arm -> `arm:0` empty, `arm:1` owns `second-val`.
    let cond_src = r#"(ns demo.cond-collapsed
  (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (cond
    (:primary data) (http/request {:url (:u1 data)} {:id "req-1"})
    (:secondary data) (let [second-val (str "sec:" (:id data))] second-val)
    :else "none"))"#;
    let cond_wf = parse_workflow(cond_src).unwrap();
    let cond_view =
        project_flow_graph_with_options(&cond_wf, Some(cond_src), None, &opts_collapsed);
    let cond_merge = cond_view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Merge)
        .unwrap()
        .id
        .clone();
    let cond_arm0 = cond_view
        .edges
        .iter()
        .find(|e| e.from == "req-1" && e.to == cond_merge)
        .unwrap();
    assert!(cond_arm0.collapsed_bindings.is_empty());
    let cond_arm1 = cond_view
        .edges
        .iter()
        .find(|e| {
            e.from == "cond:1"
                && e.to == cond_merge
                && matches!(
                    &e.insert_anchor,
                    Some(InsertAnchor::IntoSlot { slot, .. }) if slot == "arm:1"
                )
        })
        .unwrap();
    assert_eq!(
        cond_arm1
            .collapsed_bindings
            .iter()
            .map(|b| b.binding_name.as_str())
            .collect::<Vec<_>>(),
        vec!["second-val"]
    );

    // 4. Pure-only Parallel branch, pure-only Try body/catch, and trailing pure `let` in Split/While/WaitForSignal :on-wait
    let container_src = r#"(ns demo.container-collapsed
  (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [par (let [eff (future (http/request {:url (:u1 data)} {:id "par-eff"})) pure-br (future (let [p-br (str "p:" (:x data))] p-br))] {:eff @eff :pure-br @pure-br})
        tr (wf/try
             (fn [] (let [t-pure (str "t:" (:x data))] t-pure))
             (fn [err] (let [c-pure (str "c:" (:code err))] c-pure)))
        sp ^{:id "sp"} (mapv (fn [item] (let [s-step (http/request {:url item} {:id "s-step"})
                     s-tail (str "s:" s-step)]
                 s-tail)) (:items data))
        wh ^{:id "wh"} (loop [prev nil i 0] (if (and (< i 2) (< i 2)) (recur (let [w-step (http/request {:url (:u1 data)} {:id "w-step"})
                     w-tail (str "w:" w-step)]
                 w-tail) (inc i)) prev))
        ws (wf/wait-for-signal {:id "ws"
                                :on-wait (fn [sig]
                                           (let [ow-step (http/request {:url (:u1 data)} {:id "ow-step"})
                                                 ow-tail (str "ow:" ow-step)]
                                             ow-tail))})]
    [par tr sp wh ws]))"#;
    let container_wf = parse_workflow(container_src).unwrap();
    let container_collapsed =
        project_flow_graph_with_options(&container_wf, Some(container_src), None, &opts_collapsed);
    let collapsed_names: Vec<&str> = container_collapsed
        .edges
        .iter()
        .flat_map(|e| e.collapsed_bindings.iter().map(|b| b.binding_name.as_str()))
        .collect();
    for expected in ["p-br", "t-pure", "c-pure", "s-tail", "w-tail", "ow-tail"] {
        assert!(
            collapsed_names.contains(&expected),
            "missing collapsed binding `{expected}` in {collapsed_names:?}"
        );
    }
    // Verify expanded mode (`include_pure_bindings: true`) emits no spurious self-loop summary edges.
    let container_expanded = project_flow_graph_with_options(
        &container_wf,
        Some(container_src),
        None,
        &FlowProjectionOptions::default(),
    );
    assert!(
        !container_expanded.edges.iter().any(|e| e.from == e.to),
        "expanded projection should not emit container self-loop edges: {:?}",
        container_expanded.edges
    );
}

#[test]
fn let_bound_try_assigns_primary_normal_path_finish_runtime_step_id() {
    let simple_src = r#"(ns edge.try-in-let
  (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [res (wf/try
              (fn [] (http/http-request {:url (:url data)}))
              (fn [err] (wf/log :warning (:code err) {:id "warn-catch"}) {:fallback true}))
        after (http/http-request {:url (:next data)})]
    {:res res :after after}))"#;
    let wf = parse_workflow(simple_src).unwrap();
    let view = project_flow_graph_with_options(
        &wf,
        Some(simple_src),
        None,
        &FlowProjectionOptions::default(),
    );
    let finish = view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Finish)
        .unwrap();
    assert_eq!(finish.runtime_step_id.as_deref(), Some("finish_1"));

    // Multi-arm catch + post-try `if` continuation: normal path emits `finish_2`/`finish_3`,
    // while catch-arm clones emit later finish IDs (`finish_5`/`finish_7`/`finish_9`).
    let complex_src = r#"(ns edge.try-in-let-complex
  (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [res (wf/try
              (fn [] (http/http-request {:url (:url data)}))
              (fn [err]
                (= (:category err) "transient") (do (wf/log :info "t" {:id "log-t"}) {:t true})
                (= (:category err) "timeout") (do (wf/log :info "o" {:id "log-o"}) {:o true})
                (do (wf/log :info "e" {:id "log-e"}) {:e true})))
        after1 (http/http-request {:url (:next data)})]
    (if (:ok after1)
      (http/http-request {:url (:u2 data)} {:id "ok-step"})
      (wf/log :error "bad" {:id "bad-step"}))))"#;
    let complex_wf = parse_workflow(complex_src).unwrap();
    let complex_view = project_flow_graph_with_options(
        &complex_wf,
        Some(complex_src),
        None,
        &FlowProjectionOptions::default(),
    );
    let complex_finish = complex_view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Finish)
        .unwrap();
    assert_eq!(complex_finish.runtime_step_id.as_deref(), Some("finish_3"));
}

#[test]
fn nested_helper_to_helper_populates_called_by_and_round_trips() {
    let src = r#"(ns demo.nested-helpers
  (:require [runtara.core :as wf]))

(defn- h1 [x]
  (+ x 1))

(defn- h2 [y]
  (h1 (* y 3)))

(defn- unused-parent [z]
  (h1 z))

(defn run [data]
  (let [a (h2 (:n data))]
    a))"#;

    let wf = parse_workflow(src).unwrap();
    assert!(validate_workflow(&wf, None).is_empty());
    let fmt1 = format_workflow(&wf);
    let reparsed = parse_workflow(&fmt1).unwrap();
    assert_eq!(fmt1, format_workflow(&reparsed));

    let view =
        project_flow_graph_with_options(&wf, Some(src), None, &FlowProjectionOptions::default());
    let a_node = view.nodes.iter().find(|n| n.id == "a").unwrap();
    assert!(a_node.calls_helpers.contains(&"h2".to_string()));
    assert!(a_node.calls_helpers.contains(&"h1".to_string()));

    let h1 = view.helpers.iter().find(|h| h.name == "h1").unwrap();
    assert!(
        h1.called_by.contains(&"helper:h2".to_string()),
        "h1.called_by missing helper:h2: {:?}",
        h1.called_by
    );
    assert!(
        h1.called_by.contains(&"helper:unused-parent".to_string()),
        "h1.called_by missing helper:unused-parent: {:?}",
        h1.called_by
    );
    assert!(
        h1.called_by.contains(&"a".to_string()),
        "h1.called_by missing transitive node caller `a`: {:?}",
        h1.called_by
    );
    let h2 = view.helpers.iter().find(|h| h.name == "h2").unwrap();
    assert_eq!(h2.called_by, vec!["a"]);
}

#[test]
fn dataflow_seeds_loop_state_writers_through_nested_containers() {
    let src = r#"(ns demo.nested-loop-state
  (:require [runtara.core :as wf]))

(def config
  {:name "Nested Loop State"
   :state {:count {:type :integer}}})

(defn run [data]
  ^{:id "outer-while"} (loop [prev nil i 0] (if (and (< i 3) (< i 3)) (recur (let [cur (wf/get-state {:id "read-outer"})
            _ ^{:id "inner-split"} (map-indexed (fn [idx item] (wf/set-state {:count (+ idx 1)} {:id "set-in-s"})) (:items data))]
        cur) (inc i)) prev)))"#;

    let wf = parse_workflow(src).unwrap();
    let df = analyze_dataflow(&wf);
    let reads = &df.reads_by_node["read-outer"];
    assert!(
        reads.iter().any(|r| {
            r.binding == "count"
                && r.producer_node_id == "set-in-s"
                && r.kind == DataFlowKind::State
        }),
        "expected outer loop GetState to see nested Split SetState writer: {reads:?}"
    );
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
            expr_source: r#"(wf/log :info trimmed {:id "log-trimmed"})"#.into(),
            ensure_requires: vec![],
        },
    )
    .unwrap();
    let wf2 = assert_round_trip_idempotent(&s2);
    assert!(
        wf2.requires
            .iter()
            .any(|r| matches!(r.kind, RequireKind::Core))
    );
    assert!(validate_workflow(&wf2, None).is_empty());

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
fn runtara_math_and_runtara_time_parse_eval_and_round_trip() {
    let ctx = EvalContext::default();
    let pe = |s: &str| eval_pure_expr(&parse_expr(s).unwrap().node, &ctx);

    // `runtara.math`: JVM semantics.
    assert_eq!(pe("(math/round 2.5)").unwrap(), json!(3));
    assert_eq!(pe("(math/round -2.5)").unwrap(), json!(-2));
    assert_eq!(pe("(math/round 7)").unwrap(), json!(7));
    assert_eq!(pe("(math/floor 2.7)").unwrap(), json!(2.0));
    assert_eq!(pe("(math/ceil 2)").unwrap(), json!(2.0));
    assert_eq!(pe("(math/pow 2 10)").unwrap(), json!(1024.0));
    assert_eq!(pe("(math/sqrt 16)").unwrap(), json!(4.0));
    assert!(pe("(math/sqrt -1)").is_err(), "NaN is not JSON");
    assert_eq!(
        pe("(/ (math/round (* 2.71828 100)) 100.0)").unwrap(),
        json!(2.72)
    );
    assert_eq!(pe("(mapv math/round [1.4 1.6])").unwrap(), json!([1, 2]));
    assert_eq!(pe("(range 3)").unwrap(), json!([0, 1, 2]));
    assert_eq!(pe("(range 1 4)").unwrap(), json!([1, 2, 3]));
    assert_eq!(pe("(range 10 0 -3)").unwrap(), json!([10, 7, 4, 1]));
    assert_eq!(pe("(range 5 1)").unwrap(), json!([]));
    assert!(pe("(range 0 10 0)").is_err());
    assert!(pe("(range 1000000000)").is_err(), "bounded");
    assert!(parse_expr("(range)").is_err(), "no infinite range");

    // `runtara.time`: instants are epoch milliseconds.
    assert_eq!(
        pe(r#"(time/parse "2024-01-15T10:30:00Z")"#).unwrap(),
        json!(1_705_314_600_000i64)
    );
    assert_eq!(
        pe(r#"(time/parse "garbage")"#).unwrap(),
        serde_json::Value::Null
    );
    assert_eq!(
        pe(r#"(time/format-iso (time/plus (time/parse "2024-01-31") 1 :months))"#).unwrap(),
        json!("2024-02-29T00:00:00.000Z")
    );
    assert_eq!(
        pe(r#"(time/format (time/parse "2024-01-15T10:30:00Z") "dd MMM yyyy HH:mm" "Europe/Warsaw")"#)
            .unwrap(),
        json!("15 Jan 2024 11:30")
    );
    assert_eq!(
        pe(r#"(time/between (time/parse "2024-01-01") (time/parse "2024-03-01") :days)"#).unwrap(),
        json!(60)
    );
    assert_eq!(
        pe(r#"(time/field (time/parse "2024-01-15T23:30:00Z") :day "Asia/Kathmandu")"#).unwrap(),
        json!(16)
    );
    // In pure positions: sort and filter API data by date.
    assert_eq!(
        pe(r#"(mapv :id (sort-by #(time/parse (:at %)) [{:id 1 :at "2024-02-01T00:00:00+02:00"} {:id 2 :at "2024-01-31T23:00:00Z"}]))"#)
            .unwrap(),
        json!([1, 2])
    );

    // Literal mistakes are caught at parse time.
    for (src, needle) in [
        (r#"(time/plus 0 1 :fortnights)"#, "unknown unit"),
        (r#"(time/round 0 :days :nearest)"#, "unknown rounding mode"),
        (r#"(time/field 0 :quarter)"#, "unknown field"),
        (
            r#"(time/format 0 "YYYY-MM")"#,
            "unsupported pattern letters",
        ),
        (r#"(time/format-iso 0 "Mars/Olympus")"#, "unknown time zone"),
        (r#"(math/log 2)"#, "unsupported `runtara.math` function"),
        (r#"(time/now)"#, "unsupported `runtara.time` function"),
        (r#"(math/round)"#, "wrong number of arguments"),
    ] {
        let err = parse_expr(src).unwrap_err();
        assert!(err.message.contains(needle), "{src}: {}", err.message);
    }
    for (src, hint) in [
        ("(time/truncate 0 :days)", "time/round ms unit :floor"),
        ("(time/now)", "wf/now"),
        ("(time/minus 0 1 :days)", "negative `n`"),
        ("(wf/uuid)", "wf/random-uuid"),
        ("(time/plus)", "(time/plus ms n unit)"),
    ] {
        let err = parse_expr(src).unwrap_err();
        assert!(
            err.hint.as_deref().unwrap_or("").contains(hint),
            "{src}: {err:?}"
        );
    }

    let doc = builtin_namespace_doc("time").unwrap();
    assert!(
        doc.contains("(time/plus ms n unit)") && doc.contains("(wf/now)"),
        "{doc}"
    );
    assert!(
        builtin_namespace_doc("math")
            .unwrap()
            .contains("(math/round x)")
    );
    assert!(builtin_namespace_doc("utils").is_none());

    // A workflow file requires the namespaces; formatting keeps aliases.
    let src = r#"(ns demo.time
  (:require [runtara.math :as m]
            [runtara.time :as t]))

(defn run [{:keys [orders]}]
  (let [cutoff (t/parse "2024-01-01T00:00:00Z")]
    {:recent (filter #(> (t/parse (:created %)) cutoff) orders)
     :total (m/round (reduce + 0.0 (mapv :amount orders)))}))"#;
    let wf = parse_workflow(src).expect("parses");
    assert!(validate_workflow(&wf, None).is_empty());
    let fmt = format_workflow(&wf);
    assert!(
        fmt.contains("(t/parse ") && fmt.contains("(m/round "),
        "{fmt}"
    );
    assert_eq!(fmt, format_workflow(&parse_workflow(&fmt).unwrap()));

    // Without the require, the hint names the namespace to add.
    let missing = parse_workflow("(ns t)\n(defn run [d] (math/round 1.5))").unwrap_err();
    assert!(
        missing
            .hint
            .as_deref()
            .unwrap_or("")
            .contains("[runtara.math :as math]"),
        "{missing:?}"
    );
}

#[test]
fn ui_edits_insert_into_all_container_slots_and_merge_anchor() {
    let base = r#"(ns demo.slots
  (:require [runtara.core :as wf]))

(def config {:name "Slots" :durable true})

(defn run [data]
  (let [cond-res (if (:ok data)
                   (wf/log :info "then" {:id "then-log"}))
        c-res (cond
                (:a data) (wf/log :info "c1" {:id "c1-log"})
                :else (wf/log :info "ce" {:id "ce-log"}))
        k-res (case (:k data)
                :x (wf/log :info "kx" {:id "kx-log"})
                (wf/log :info "kd" {:id "kd-log"}))
        p-res (let [b1 (future (wf/log :info "b1" {:id "b1-log"})) b2 (future (wf/log :info "b2" {:id "b2-log"}))] {:b1 @b1 :b2 @b2})
        t-res (wf/try
                (fn [] (wf/log :info "tb" {:id "tb-log"}))
                (fn [err]
                  (cond
                    (= (:code err) "E1") (wf/log :warning "tc" {:id "tc-log"})
                    :else (wf/log :error "te" {:id "te-log"}))))
        s-res ^{:id "sp"} (mapv (fn [item] (wf/log :info "sp" {:id "sp-log"})) (:items data))
        w-res ^{:id "wh"} (loop [p nil i 0] (if (and (< i 10) (< i 1)) (recur (wf/log :info "wh" {:id "wh-log"}) (inc i)) p))
        sig (wf/wait-for-signal {:id "ws" :on-wait (fn [sig] (wf/log :info "ow" {:id "ow-log"}))})]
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
fn ui_edits_inspector_updates_for_steps_agent_ai_embed_control_binding_and_return() {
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
        ag (http/http-request {:url (:url data)} {:timeout-ms 1000})
        ai (wf/ai-agent {:id "ai-1" :system "sys" :user "usr"})
        emb (child-a/run {:v 1} {:id "emb-1"})
        dl (wf/delay 100 {:id "dl-1"})
        lg (wf/log :info "hi" {:id "lg-1"})
        st (wf/set-state {:stage "a"} {:id "st-1"})
        ws (wf/wait-for-signal {:id "ws-1"})
        wi (wf/wait-for-instances [(:id data)] {:id "wi-1"})
        sp (mapv (fn [item] (http/http-request {:url item} {:id "sp-http"})) (:items data))
        wh ^{:id "wh-1"} (loop [p nil i 0] (if (and (< i 10) (< i 2)) (recur (wf/delay 10 {:id "wh-dl"}) (inc i)) p))
        cond-v (if (:flag data) 1 2)
        case-v (case (:k data) :a 1 2)
        cd-v (cond (:a data) 1 :else 2)
        tr-v (wf/try (fn [] 1) (fn [err] (cond (= (:code err) "X") 2 :else 3)))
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

    // UpdateAiAgentStep with tools, memory, mcp, output_schema
    let s = apply_ui_edit(
        &s,
        UiEdit::UpdateAiAgentStep {
            node_id: "ai-1".into(),
            id: None,
            name: Some(Some("Planner".into())),
            connection: Some(Some("\"openai\"".into())),
            system: Some("\"You plan\"".into()),
            user: Some("(:prompt data)".into()),
            model: Some(Some("\"gpt-4o\"".into())),
            temperature: Some(Some("0.2".into())),
            max_tokens: Some(Some("512".into())),
            max_iterations: Some(Some(5)),
            max_retries: Some(Some(1)),
            retry_delay_ms: Some(Some(100)),
            timeout_ms: Some(Some("30000".into())),
            turn_timeout_ms: Some(Some(5000)),
            output_schema: Some(BTreeMap::from([(
                "answer".into(),
                SchemaFieldInput {
                    field_type: DataType::String,
                    description: None,
                    required: true,
                    nullable: None,
                    default: None,
                    example: None,
                    items: None,
                    enum_values: None,
                    integration: None,
                    properties: None,
                    label: None,
                    placeholder: None,
                    order: None,
                    format: None,
                    min: None,
                    max: None,
                    pattern: None,
                    visible_when: None,
                    required_when: None,
                },
            )])),
            tools: Some(BTreeMap::from([(
                "lookup".into(),
                AiToolInput::Agent {
                    description: Some("Lookup".into()),
                    agent_id: "http".into(),
                    capability_id: "http-request".into(),
                    connection: None,
                    fixed_inputs: BTreeMap::new(),
                    max_retries: None,
                    retry_delay_ms: None,
                    timeout_ms: None,
                },
            )])),
            memory: Some(Some(AiMemoryInput {
                agent_id: "memory".into(),
                connection: None,
                conversation_id: "\"conv-1\"".into(),
                max_messages: Some(20),
                strategy: Some("sliding-window".into()),
            })),
            mcp: Some(BTreeMap::from([(
                "docs".into(),
                AiMcpInput {
                    connection: "\"docs-mcp\"".into(),
                },
            )])),
            durable: Some(Some(true)),
            breakpoint: Some(false),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s);
    assert!(s.contains(":model \"gpt-4o\""));
    assert!(s.contains(":strategy :sliding-window"));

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
            response_schema: None,
            action_key: None,
            action_correlation: None,
            action_context: None,
            on_wait_signal_var: None,
            parallelism: None,
            batch_size: None,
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
            response_schema: None,
            action_key: None,
            action_correlation: None,
            action_context: None,
            on_wait_signal_var: None,
            parallelism: None,
            batch_size: None,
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
            response_schema: None,
            action_key: Some(Some("approve".into())),
            action_correlation: Some(BTreeMap::from([("id".into(), "y".into())])),
            action_context: None,
            on_wait_signal_var: Some(Some("sig".into())),
            parallelism: None,
            batch_size: None,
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
            response_schema: None,
            action_key: None,
            action_correlation: None,
            action_context: None,
            on_wait_signal_var: None,
            parallelism: None,
            batch_size: None,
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
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            error_var: None,
            catch_conds: None,
            branch_names: None,
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            batch_size: None,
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
            scrutinee_expr: Some("(:kind data)".into()),
            case_match_values: Some(vec![json!(":vip")]),
            arm_tests: None,
            error_var: None,
            catch_conds: None,
            branch_names: None,
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            batch_size: None,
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
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: Some(vec!["(:b data)".into()]),
            error_var: None,
            catch_conds: None,
            branch_names: None,
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            batch_size: None,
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
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            error_var: Some("ex".into()),
            catch_conds: Some(vec!["(= (:code ex) \"Y\")".into()]),
            branch_names: None,
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            batch_size: None,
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
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            error_var: None,
            catch_conds: None,
            branch_names: Some(vec!["left".into(), "right".into()]),
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            batch_size: None,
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
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            error_var: None,
            catch_conds: None,
            branch_names: None,
            item_var: Some("row".into()),
            index_var: Some(Some("idx".into())),
            collection_expr: None,
            parallelism: Some(Some("4".into())),
            batch_size: Some(Some(2)),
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
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            error_var: None,
            catch_conds: None,
            branch_names: None,
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            batch_size: None,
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
            expr_source: "{:y y :ag ag}".into(),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&s);
    assert!(s.contains("{:y y :ag ag}"));
    assert!(s.contains(":parallelism 4"));
    assert!(s.contains("left (future"), "{s}");

    // UpdateStepConfig on Error step
    let err_src = r#"(ns demo.err (:require [runtara.core :as wf]))
(defn run [data] (wf/fail {:category :permanent :code "OLD" :message "m" :id "e1"}))"#;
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
            response_schema: None,
            action_key: None,
            action_correlation: None,
            action_context: None,
            on_wait_signal_var: None,
            parallelism: None,
            batch_size: None,
            dont_stop_on_failed: None,
            max_iterations: None,
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&err_upd);
    assert!(err_upd.contains(":category :transient"));
    assert!(err_upd.contains(":code \"NEW\""));
    assert!(err_upd.contains(":severity :critical"));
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
    assert!(validate_workflow(&wf_try, Some(&sample_catalog())).is_empty());

    // AddTryCatchArm + UnwrapContainer (Try is bound to `resp` in `let`)
    let with_catch = apply_ui_edit(
        &in_try,
        UiEdit::AddTryCatchArm {
            node_id: "resp".into(),
            cond_source: Some(r#"(= (:category err) "transient")"#.into()),
            handler_source: Some("{:retry true}".into()),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&with_catch);

    let unwrapped_try = apply_ui_edit(
        &with_catch,
        UiEdit::UnwrapContainer {
            node_id: "resp".into(),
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
    assert!(validate_workflow(&wf_split, Some(&sample_catalog())).is_empty());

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
    assert!(validate_workflow(&wf_while, Some(&sample_catalog())).is_empty());

    // WrapInParallel + AddParallelBranch + RemoveParallelBranch + UnwrapContainer
    let in_par = apply_ui_edit(
        base,
        UiEdit::WrapInParallel {
            node_id: "resp".into(),
            branch_name: Some("primary".into()),
            second_branch_name: Some("audit".into()),
            second_branch_source: Some("(wf/log :info \"audit\" {:id \"audit-log\"})".into()),
        },
    )
    .unwrap();
    let wf_par = assert_round_trip_idempotent(&in_par);
    assert!(validate_workflow(&wf_par, Some(&sample_catalog())).is_empty());
    let added_br = apply_ui_edit(
        &in_par,
        UiEdit::AddParallelBranch {
            node_id: "resp".into(),
            branch_name: "extra".into(),
            expr_source: Some("42".into()),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&added_br);
    let removed_br = apply_ui_edit(
        &added_br,
        UiEdit::RemoveParallelBranch {
            node_id: "resp".into(),
            branch_name: "extra".into(),
        },
    )
    .unwrap();
    assert_round_trip_idempotent(&removed_br);
    let unwrapped_par = apply_ui_edit(
        &removed_br,
        UiEdit::UnwrapContainer {
            node_id: "resp".into(),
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
            execution_timeout_ms: Some(Some(120_000)),
            rate_limit_budget_ms: Some(5_000),
            data_param: Some("{:keys [n] :or {n 1}}".into()),
            ctx_param: Some(Some("{:keys [variables run]}".into())),
        },
    )
    .unwrap();
    let wf1 = assert_round_trip_idempotent(&s1);
    assert_eq!(wf1.namespace.as_deref(), Some("demo.renamed"));
    assert_eq!(wf1.name, "Renamed Flow");
    assert_eq!(wf1.durable, Some(true));
    assert_eq!(wf1.carry_state_forward, Some(true));
    assert_eq!(wf1.label_concurrency, Some(crate::LabelConcurrency::Queue));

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
fn build_repl_step_context_preserves_custom_prefixes_helpers_and_scopes() {
    let src = r#"(ns demo.repl-ctx
  (:require [runtara.core :as core]
            [runtara.string :as s]))

(def config
  {:name "REPL Ctx"
   :durable true
   :state {:stage {:type :string}}
   :variables {:rate {:type :number :value 0.2}}})

(defn- norm [x]
  (s/trim (s/upper-case x)))

(defn run [{:keys [orderId]} {:keys [variables]}]
  (let [tag (norm orderId)
        _ (core/log :info tag {:id "log-tag"})]
    (core/try
      (fn []
        ^{:id "sp"}
        (map-indexed (fn [idx item]
                       (core/log :info (str item idx tag) {:id "sp-log"}))
                     [1 2]))
      (fn [err]
        (core/log :error (:message err) {:id "err-log"})))))"#;

    let wf = parse_workflow(src).unwrap();

    // Helper formatting preserves `s/*` alias
    let helper_src = format_workflow_helper(&wf, &wf.helpers[0]);
    assert!(helper_src.contains("s/trim"), "{helper_src}");

    // `sp-log` sees `orderId`, `variables`, `tag`, `item`, `idx`
    let sp_ctx = build_repl_step_context(&wf, "sp-log").unwrap();
    assert_eq!(sp_ctx.helpers.len(), 1);
    assert!(sp_ctx.helpers[0].contains("s/upper-case"));
    assert!(sp_ctx.expression.contains("core/log"));
    let names: Vec<&str> = sp_ctx
        .in_scope_bindings
        .iter()
        .map(|b| b.name.as_str())
        .collect();
    assert!(names.contains(&"orderId"));
    assert!(names.contains(&"variables"));
    assert!(names.contains(&"tag"));
    assert!(names.contains(&"item"));
    assert!(names.contains(&"idx"));
    assert!(!names.contains(&"err"));

    // `err-log` sees `err` ScopeVar from `try`
    let err_ctx = build_repl_step_context(&wf, "err-log").unwrap();
    assert!(
        err_ctx
            .in_scope_bindings
            .iter()
            .any(|b| b.name == "err" && b.kind == DataFlowKind::ScopeVar)
    );

    // `finish` and `start` work; `merge:*` returns clear error
    let start_ctx = build_repl_step_context(&wf, "start").unwrap();
    assert!(!start_ctx.in_scope_bindings.is_empty());
    let finish_ctx = build_repl_step_context(&wf, "finish").unwrap();
    assert!(finish_ctx.in_scope_bindings.iter().any(|b| b.name == "tag"));
    assert!(build_repl_step_context(&wf, "merge:1").is_err());
}

#[test]
fn ui_edits_upsert_helper_renames_calls_across_ai_agent_step_options_and_defaults() {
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
   :state {:stage {:type :string
                   :visible-when (fn [f] (= (mk-str (:stage f)) "v:ready"))}}})

(defn run [{:keys [mode] :or {mode (mk-str "init")}}]
  (let [{:keys [tag] :or {tag (mk-str mode)}} {:tag nil}
        ai (wf/ai-agent
             {:id "ai-1"
              :connection (mk-str "openai")
              :system (mk-str "sys")
              :user (mk-str tag)
              :model (mk-str "gpt-4o")
              :temperature (/ (mk-num 0) 2000.0)
              :max-tokens (mk-num 500)
              :timeout-ms (mk-num 5000)
              :output-schema {:answer {:type :string
                                       :visible-when (fn [f] (= (mk-str (:kind f)) "v:full"))}}
              :memory {:agent-id "memory"
                       :connection (mk-str "mem-conn")
                       :conversation-id (mk-str tag)}
              :mcp {:crm {:connection (mk-str "mcp-conn")}}
              :tools {:lookup {:tool-type :agent
                               :agent-id "hubspot"
                               :capability-id "get-order"
                               :connection (mk-str "hs-tool")
                               :fixed-inputs {:id (mk-str "fixed")}
                               :timeout-ms (mk-num 2000)}
                      :sub {:tool-type :embed-workflow
                            :child-workflow-id "child-flow"
                            :fixed-inputs {:q (mk-str "q")}
                            :timeout-ms (mk-num 3000)}
                      :sig {:tool-type :wait-for-signal
                            :timeout-ms (mk-num 4000)
                            :response-schema {:ok {:type :boolean
                                                   :visible-when (fn [f] (= (mk-str (:ok f)) "v:true"))}}
                            :action {:key "approve"
                                     :correlation {:k (mk-str "corr")}
                                     :context {:c (mk-str "ctx")}}}}})
        ag (hubspot/get-order
             {:id (mk-str "ord")}
             {:connection (mk-str "hs-conn") :timeout-ms (mk-num 1500)})
        em (child/run
             {:x (mk-str "em")}
             {:timeout-ms (mk-num 2500)})
        sp ^{:id "sp"
              :timeout-ms (mk-num 3500)
              :input-schema {:item {:type :string
                                    :visible-when (fn [f] (= (mk-str (:item f)) "v:1"))}}} (mapv (fn [item] (wf/log :info (mk-str item) {:id "sp-log"})) [1])
        wh ^{:id "wh" :timeout-ms (mk-num 4500)} (loop [prev nil idx 0] (if (and (< idx 2) (< idx 1)) (recur (wf/log :info (mk-str idx) {:id "wh-log"}) (inc idx)) prev))
        ws (wf/wait-for-signal
             {:id "ws"
              :timeout-ms (mk-num 5500)
              :response-schema {:sig {:type :string
                                      :visible-when (fn [f] (= (mk-str (:sig f)) "v:go"))}}
              :action {:key "wait"
                       :correlation {:id (mk-str "wcorr")}
                       :context {:note (mk-str "wctx")}}})
        wi (wf/wait-for-instances
             [(mk-str "inst-1")]
             {:id "wi" :deadline-ms (mk-num 6500)})]
    [ai ag em sp wh ws wi]))"#;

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
    assert!(edited_str.contains("(build-str tag)"));
    assert!(edited_str.contains("(build-str \"openai\")"));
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
    assert!(edited_num.contains("(calc-num 5000)"));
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
                node_id: "case:1".into(),
                match_value: Some(json!(bad_kw)),
                body_source: Some("99".into()),
            },
        )
        .unwrap_err();
        assert_eq!(err_add.code, "L020", "bad_kw={bad_kw}: {err_add:?}");

        let err_upd = apply_ui_edit(
            case_src,
            UiEdit::UpdateControlExpr {
                node_id: "case:1".into(),
                cond_expr: None,
                scrutinee_expr: None,
                arm_tests: None,
                case_match_values: Some(vec![json!(bad_kw)]),
                error_var: None,
                catch_conds: None,
                branch_names: None,
                item_var: None,
                index_var: None,
                collection_expr: None,
                parallelism: None,
                batch_size: None,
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
            execution_timeout_ms: None,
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
        _ (core/log :info (s/upper-case tag) {:id "log-1"})]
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
    let FlowNodeDetail::Finish { return_expr } = &finish_node.detail else {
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
  (wf/log :info "only" {:id "log-only"}))"#;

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
    let diags_split = validate_workflow(&wf_split, Some(&sample_catalog()));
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
    let diags_while = validate_workflow(&wf_while, Some(&sample_catalog()));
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
            (wf/log :info "a" {:id "log-a"})
            (wf/delay 10 {:id "split-1"}))]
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
    let diags_arm_split = validate_workflow(&wf_arm_split, Some(&sample_catalog()));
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
    let diags_arm_while = validate_workflow(&wf_arm_while, Some(&sample_catalog()));
    assert!(
        diags_arm_while.is_empty(),
        "unexpected arm while diags: {diags_arm_while:?}"
    );
}

#[test]
fn flow_projection_try_in_let_exposes_alt_runtime_step_ids_for_catch_continuations() {
    let src = r#"(ns p.p1 (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [a (wf/try
            (fn [] (http/http-request {:url "https://a"}))
            (fn [err] (wf/log :warning "c" {:id "catch-log"}) {:fb true}))
        b (map-indexed (fn [idx item] (wf/log :info (str item) {:id "in-split"})) (:items data))]
    {:a a :b b}))"#;

    let wf = parse_workflow(src).unwrap();
    let view = project_flow_graph(&wf, None);

    let split_node = view.nodes.iter().find(|n| n.id == "b").unwrap();
    assert_eq!(split_node.runtime_step_id.as_deref(), Some("b"));
    assert_eq!(split_node.alt_runtime_step_ids, vec!["b__2".to_string()]);

    let in_split = view.nodes.iter().find(|n| n.id == "in-split").unwrap();
    assert_eq!(in_split.runtime_step_id.as_deref(), Some("in-split"));
    assert!(in_split.alt_runtime_step_ids.is_empty());

    let finish_node = view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Finish)
        .unwrap();
    assert_eq!(finish_node.runtime_step_id.as_deref(), Some("finish_1"));
    assert_eq!(
        finish_node.alt_runtime_step_ids,
        vec!["finish_3".to_string()]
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
            node_id: "parallel:1".into(),
            keep_slot: None,
        },
    )
    .unwrap();
    let wf_root = assert_round_trip_idempotent(&unwrapped_root);
    assert!(
        unwrapped_root.contains(":id \"delay-1\""),
        "{unwrapped_root}"
    );
    let diags_root = validate_workflow(&wf_root, Some(&sample_catalog()));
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
    (wf/log :info "no" {:id "no"})))"#;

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
    let diags_if = validate_workflow(&wf_if, Some(&sample_catalog()));
    assert!(
        diags_if.is_empty(),
        "unexpected if-arm unwrap diags: {diags_if:?}"
    );

    // 3. Multi-step `do` branch inside root wf/parallel
    let multi_step_par = r#"(ns test.parmulti
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [a (future (do (wf/log :info "start" {:id "start"}) (wf/delay 50))) b (future (wf/delay 60))] {:a @a :b @b}))"#;

    let unwrapped_multi = apply_ui_edit(
        multi_step_par,
        UiEdit::UnwrapContainer {
            node_id: "parallel:1".into(),
            keep_slot: Some("branch:a".into()),
        },
    )
    .unwrap();
    let wf_multi = assert_round_trip_idempotent(&unwrapped_multi);
    assert!(
        unwrapped_multi.contains(":id \"delay-1\""),
        "{unwrapped_multi}"
    );
    let diags_multi = validate_workflow(&wf_multi, Some(&sample_catalog()));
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
    let diags_bound = validate_workflow(&wf_bound, Some(&sample_catalog()));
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
    (wf/log :info (str v) {:id "log-v"})))"#;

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
    let diags = validate_workflow(&wf, Some(&sample_catalog()));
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
        let diags = validate_workflow(&wf, Some(&sample_catalog()));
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

    // 3. WrapInTry / WrapInSplit / WrapInWhile on If inside `wf/parallel`
    let par_if = r#"(ns t.parif (:require [runtara.core :as wf]))
(def config {:name "ParIf" :durable true})
(defn run [data]
  (let [a (future (if (:ok data) (wf/delay 50) 42)) b (future (wf/delay 60))] {:a @a :b @b}))"#;

    let par_try = apply_ui_edit(
        par_if,
        UiEdit::WrapInTry {
            node_id: "a".into(),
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
            node_id: "a".into(),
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
            node_id: "a".into(),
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
            expr_source: "\"done\"".into(),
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
            expr_source: "\"done\"".into(),
        },
    )
    .unwrap();
    assert_valid(&upd_tail_if, "UpdateReturnExpr on effectful If tail");
}

#[test]
fn ui_edits_wrap_in_parallel_avoids_branch_id_collisions() {
    let assert_valid = |src: &str, ctx: &str| {
        let wf = assert_round_trip_idempotent(src);
        let diags = validate_workflow(&wf, Some(&sample_catalog()));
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
            node_id: "if:1".into(),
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
        let diags = validate_workflow(&wf, Some(&sample_catalog()));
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
  (wf/try
    (fn [] (wf/delay 50 {:id "d1"}))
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
  (let [y (wf/delay 10 {:id "x"})
        x (wf/delay 20 {:id "x-2"})]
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
    let assert_valid = |src: &str, ctx: &str| {
        let wf = assert_round_trip_idempotent(src);
        let diags = validate_workflow(&wf, Some(&sample_catalog()));
        assert!(
            diags.is_empty(),
            "{ctx} produced diagnostics: {diags:?}\n{src}"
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
  (wf/try
    (fn [] (cond (:a data) (wf/delay 10 {:id "d1"}) :else 0))
    (fn [err] nil)))"#;
    let try_cond_added = apply_ui_edit(
        try_cond,
        UiEdit::AddCondArm {
            node_id: "cond:2".into(),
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
  (wf/try
    (fn [] (case (:k data) "a" (wf/delay 10 {:id "d1"}) 0))
    (fn [err] nil)))"#;
    let try_case_added = apply_ui_edit(
        try_case,
        UiEdit::AddCaseArm {
            node_id: "case:2".into(),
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
  (let [x (wf/try
            (fn [] (wf/delay 10 {:id "d1"}))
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
  (wf/try
    (fn []
      (wf/try
        (fn [] (wf/delay 10 {:id "d1"}))
        (fn [err] (wf/delay 5 {:id "d2"}))))
    (fn [err] nil)))"#;
    let nested_try_added = apply_ui_edit(
        nested_try,
        UiEdit::AddTryCatchArm {
            node_id: "try:2".into(),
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
            node_id: "parallel:1".into(),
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
            node_id: "parallel:1".into(),
            branch_name: "e".into(),
            expr_source: Some("(wf/delay 30)".into()),
        },
    )
    .unwrap();
    assert_valid(&par_added, "AddParallelBranch with colliding branchName");

    let par_renamed = apply_ui_edit(
        par_src,
        UiEdit::UpdateControlExpr {
            node_id: "parallel:1".into(),
            cond_expr: None,
            scrutinee_expr: None,
            case_match_values: None,
            arm_tests: None,
            error_var: None,
            catch_conds: None,
            branch_names: Some(vec!["b".into(), "d".into()]),
            item_var: None,
            index_var: None,
            collection_expr: None,
            parallelism: None,
            batch_size: None,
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
        let diags = validate_workflow(&wf, Some(&sample_catalog()));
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
        t (wf/try
            (fn [] (wf/delay 30 {:id "d1"}))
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
                container_node_id: "parallel:1".into(),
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
            node_id: "bind:1".into(),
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
            (wf/delay 10 {:id "d1"})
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
            node_id: "Log:1".into(),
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
            response_schema: None,
            action_key: None,
            action_correlation: None,
            action_context: None,
            on_wait_signal_var: None,
            parallelism: None,
            batch_size: None,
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
            expr_source: "(wf/delay 75)".into(),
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
        let diags = validate_workflow(&wf, Some(&sample_catalog()));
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
  (wf/delay 50 {:id "d1"}))"#;

    let try_src = r#"(ns t.parcomplex3 (:require [runtara.core :as wf]))
(def config {:name "ParComplex3" :durable true})
(defn run [data]
  (wf/try
    (fn [] (wf/delay 50 {:id "d1"}))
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
            second_branch_source: Some("(wf/try (fn [] (wf/delay 10)) (fn [err] nil))".into()),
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
                "(wf/wait-for-signal {:on-wait (fn [sig] (wf/delay 10))})".into(),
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
            second_branch_source: Some("(wf/delay 10 {:id \"x\"})".into()),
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
        let diags = validate_workflow(&wf, Some(&sample_catalog()));
        assert!(
            diags.is_empty(),
            "{ctx} produced diagnostics: {diags:?}\n{src}"
        );
    };

    // 1. UpdateStepConfig: id: null + breakpoint: true on Log & Error in Try.body, let [_ ...], IfThen
    let log_try_src = r#"(ns t.logtry (:require [runtara.core :as wf]))
(def config {:name "LogTry" :durable true})
(defn run [data]
  (wf/try
    (fn [] (wf/log :info "hi"))
    (fn [err] nil)))"#;
    let log_try_bp: UiEdit = serde_json::from_value(json!({
        "op": "updateStepConfig",
        "nodeId": "Log:2",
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
  (wf/try
    (fn [] (wf/fail {:category :permanent :code "E1" :message "boom"}))
    (fn [err] nil)))"#;
    let err_try_bp: UiEdit = serde_json::from_value(json!({
        "op": "updateStepConfig",
        "nodeId": "Error:2",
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
        "nodeId": "Log:1",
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
        "nodeId": "Log:1",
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
  (wf/try
    (fn [] (wf/delay 10 {:id "d1"}))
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
  (let [x (do (wf/delay 10 {:id "d1"}) (wf/delay 20))]
    x))"#;
    assert_valid(
        &apply_ui_edit(delay_do_src, clear_d1.clone()).unwrap(),
        "UpdateStepConfig id:null on Delay in Do non-last",
    );

    let delay_if_src = r#"(ns t.delif (:require [runtara.core :as wf]))
(def config {:name "DelIf" :durable true})
(defn run [data]
  (let [x (if (:ok data) (wf/delay 10 {:id "d1"}) (wf/delay 20))]
    x))"#;
    assert_valid(
        &apply_ui_edit(delay_if_src, clear_d1.clone()).unwrap(),
        "UpdateStepConfig id:null on Delay in colliding IfThen",
    );

    // Non-colliding let-bound Delay with explicit :id clears cleanly without redundant :id
    let delay_clean_src = r#"(ns t.delclean (:require [runtara.core :as wf]))
(def config {:name "DelClean" :durable true})
(defn run [data]
  (let [x (wf/delay 10 {:id "d1"})]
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
  (wf/try
    (fn []
      (wf/wait-for-signal {:id "w1"
                           :on-wait (fn [sig] (wf/delay 10 {:id "wait-signal-1"}))}))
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
    let dup_diags = validate_workflow(&wf_dup, Some(&sample_catalog()));
    assert!(
        dup_diags.iter().any(|d| d.code == "E152"),
        "expected explicit duplicate id to preserve E152: {dup_diags:?}"
    );

    // 3. UpdateAgentStep: id: null in Try.body and colliding IfThen
    let agent_try_src = r#"(ns t.agtry (:require [runtara.core :as wf] [http :as http]))
(def config {:name "AgTry" :durable true})
(defn run [data]
  (wf/try
    (fn [] (http/http-request {:url "https://example.com"} {:id "h1"}))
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
            (http/http-request {:url "https://example.com"} {:id "h1"})
            (wf/delay 20))]
    x))"#;
    assert_valid(
        &apply_ui_edit(agent_if_src, clear_h1_agent).unwrap(),
        "UpdateAgentStep id:null in colliding IfThen",
    );

    // 4. UpdateAiAgentStep: id: null in Try.body
    let ai_try_src = r#"(ns t.aitry (:require [runtara.core :as wf]))
(def config {:name "AiTry" :durable true})
(defn run [data]
  (wf/try
    (fn [] (wf/ai-agent {:id "ai1" :system "sys" :user "usr"}))
    (fn [err] nil)))"#;
    let clear_ai1: UiEdit = serde_json::from_value(json!({
        "op": "updateAiAgentStep",
        "nodeId": "ai1",
        "id": null
    }))
    .unwrap();
    assert_valid(
        &apply_ui_edit(ai_try_src, clear_ai1).unwrap(),
        "UpdateAiAgentStep id:null in Try.body",
    );

    // 5. UpdateEmbedStep: id: null in Try.body
    let emb_try_src = r#"(ns t.embtry (:require [runtara.core :as wf] [workflow.child-a :as child-a]))
(def config {:name "EmbTry" :durable true})
(defn run [data]
  (wf/try
    (fn [] (child-a/run {:v 1} {:id "em1"}))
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

    // 6. UpdateControlExpr: Split and While id: null in Try.body and colliding IfThen
    let split_try_src = r#"(ns t.sptry (:require [runtara.core :as wf]))
(def config {:name "SpTry" :durable true})
(defn run [data]
  (wf/try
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
  (wf/try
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
fn retired_utils_and_datetime_capabilities_point_at_the_language() {
    let src = |call: &str| {
        format!(
            "(ns t (:require [common.utils :as utils] [common.datetime :as dt]))\n(defn run [d] {call})"
        )
    };
    for (call, needle) in [
        (
            "(utils/calculate {:expression \"1+1\"})",
            "write the arithmetic inline",
        ),
        ("(utils/get-current-iso-datetime)", "wf/now"),
        ("(utils/random-double)", "wf/rand"),
        ("(utils/delay-in-ms {:delay-ms 5})", "wf/delay"),
        ("(dt/add-to-date {})", "time/plus"),
    ] {
        let err = parse_workflow(&src(call)).unwrap_err();
        assert_eq!(err.code, "L015", "{call}");
        assert!(
            err.hint.as_deref().unwrap_or("").contains(needle),
            "{call}: {err:?}"
        );
    }
    // A capability that stays is untouched.
    assert!(
        parse_workflow(&src(
            "(utils/country-name-to-iso-code {:country-name \"Poland\"})"
        ))
        .is_ok()
    );
}

#[test]
fn simple_schema_conditions_are_published_and_others_warn() {
    let src = r#"(ns t (:require [runtara.core :as wf]))
(def config
  {:name "conditions"
   :inputs {:amount {:type :number}
            :approved {:type :boolean}
            :note {:type :string :required-when (fn [r] (= (:amount r) 5))}
            :reason {:type :string :visible-when (fn [r] (not= "x" (:note r)))}
            :flag {:type :string :visible-when (fn [r] (:approved r))}
            :fancy {:type :string :required-when (fn [r] (> (:amount r) 5))}}})
(defn run [data] data)"#;
    let wf = parse_workflow(src).unwrap();
    let inputs = &wf.metadata_summary_json()["inputSchema"];
    assert_eq!(
        inputs["note"]["requiredWhen"],
        json!({"field": "amount", "equals": 5})
    );
    assert_eq!(
        inputs["reason"]["visibleWhen"],
        json!({"field": "note", "notEquals": "x"})
    );
    assert_eq!(
        inputs["flag"]["visibleWhen"],
        json!({"field": "approved", "equals": true})
    );
    assert!(inputs["fancy"].get("requiredWhen").is_none());
    let warned: Vec<_> = validate_workflow(&wf, None)
        .into_iter()
        .filter(|d| d.code == "L042")
        .collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].message.contains("`fancy`"));
}

#[test]
fn reading_an_undeclared_variable_is_an_error() {
    let l043 = |src: &str| -> Vec<String> {
        validate_workflow(&parse_workflow(src).unwrap(), None)
            .into_iter()
            .filter(|d| d.code == "L043")
            .map(|d| d.message)
            .collect()
    };
    let declared = r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "v" :variables {:color {:type :string :value "red"}}})
(defn run [data {:keys [variables]}]
  (let [n (map-indexed (fn [idx i] {:c (:color variables) :item (:_item variables)}) [1])]
    {:c (:color variables) :n n}))"#;
    assert!(l043(declared).is_empty(), "{:?}", l043(declared));

    let undeclared = r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "v" :variables {:color {:type :string :value "red"}}})
(defn run [data {:keys [variables]}]
  {:c (:colour variables)})"#;
    let found = l043(undeclared);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("`colour`"));

    let through_ctx = r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "v"})
(defn run [data ctx]
  {:c (:color (:variables ctx))})"#;
    assert_eq!(l043(through_ctx).len(), 1);

    let shadowed = r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "v"})
(defn run [data {:keys [variables]}]
  (let [variables {:color "x"}]
    {:c (:color variables)}))"#;
    assert!(l043(shadowed).is_empty(), "{:?}", l043(shadowed));
}

#[test]
fn declaring_a_runtime_variable_is_refused() {
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "v" :variables {:_index {:type :integer :value 1}}})
(defn run [data] {:ok true})"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf, None)
            .iter()
            .any(|d| d.code == "E137" && d.message.contains("`_index`"))
    );
}

#[test]
fn a_required_state_field_warns_w081() {
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "s" :durable true :state {:stage {:type :string :required true} :ok {:type :string}}})
(defn run [data] {:ok true})"#,
    )
    .unwrap();
    let w081: Vec<_> = validate_workflow(&wf, None)
        .into_iter()
        .filter(|d| d.code == "W081")
        .collect();
    assert_eq!(w081.len(), 1, "{w081:?}");
    assert!(w081[0].message.contains("'stage'") && w081[0].message.contains(":required"));
}

#[test]
fn formatting_keeps_sugar_forms_as_written() {
    let src = r#"(ns workflow.sugar
  (:require [runtara.core :as wf]
            [runtara.string :as s]))

(defn run [data]
  (let [items (:items data)
        ;; the paid ones
        paid (filter #(= (:status %) "paid") items)
        first-sku (-> paid first :sku)
        names (->> items (map :name) (remove s/blank?) (mapv s/trim))
        total (reduce + 0 (mapv :qty items))
        counts (frequencies (map :status items))
        m (update {:n 1} :n inc)
        {:keys [x] :as opts} (:opts data)
        ids (mapv (fn [{:keys [id]}] id) items)]
    (when-not (nil? x) 1)
    (if-let [y (:y data)]
      {:y y :first first-sku :names names :total total :m m}
      {:counts counts :ids ids :opts opts :second (second items)})))
"#;
    let wf = parse_workflow(src).expect("parses");
    let formatted = format_workflow(&wf);
    assert_eq!(
        formatted,
        src.trim_end(),
        "unedited sugar prints exactly as written"
    );
    let again = format_workflow(&parse_workflow(&formatted).expect("reparses"));
    assert_eq!(again, formatted, "formatting is idempotent");
}

#[test]
fn an_edited_sugar_form_prints_its_expansion() {
    let src = r#"(ns workflow.sugar
  (:require [runtara.core :as wf]))

(defn run [data]
  (when (:ok data) 1))
"#;
    let mut wf = parse_workflow(src).expect("parses");
    // Change the `when`'s condition: the written form no longer says what the tree says.
    let Expr::If { cond, .. } = &mut wf.body.node else {
        panic!("`when` expands to `if`");
    };
    cond.node = Expr::Bool(true);
    let formatted = format_workflow(&wf);
    assert!(formatted.contains("(if true"), "{formatted}");
    assert!(!formatted.contains("(when"), "{formatted}");
}

#[test]
fn destructured_callback_parameters_print_as_written() {
    let src = r#"(ns workflow.destructure
  (:require [runtara.core :as wf]
            [crm :as crm]))

(defn run [data]
  (let [synced ^{:parallelism 2} (map-indexed (fn [idx {:keys [id] :as item}] (crm/sync {:id id :at idx :raw item})) (:items data))
        last (loop [{:keys [n]} nil
                    i 0]
               (let [_ (wf/log :info "tick")]
                 (if (< i 2) (recur {:n (inc (or n 0))} (inc i)) {:n n})))]
    {:synced synced :last last}))"#;
    let wf = parse_workflow(src).expect("parses");
    let formatted = format_workflow(&wf);
    assert!(
        formatted.contains("(fn [idx {:keys [id] :as item}]"),
        "{formatted}"
    );
    assert!(formatted.contains("(loop [{:keys [n]} nil"), "{formatted}");
    assert!(!formatted.contains("__arg"), "{formatted}");
    let again = format_workflow(&parse_workflow(&formatted).expect("reparses"));
    assert_eq!(again, formatted, "formatting is idempotent");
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

/// One written example of every sugar head the parser records (`parse::SUGAR_HEADS`).
const SUGAR_EXAMPLES: &[(&str, &str)] = &[
    ("and", "(and (:a data) (:b data))"),
    ("or", "(or (:a data) (:b data) 1)"),
    ("when", "(when (:a data) 1)"),
    ("when-not", "(when-not (:a data) 1)"),
    ("if-not", "(if-not (:a data) 1 2)"),
    ("if-let", "(if-let [x (:a data)] x 0)"),
    ("when-let", "(when-let [x (:a data)] (inc x))"),
    ("first", "(first (:items data))"),
    ("second", "(second (:items data))"),
    ("update", "(update {:n 1} :n inc)"),
    ("update-in", "(update-in {:a {:b 1}} [:a :b] + 2)"),
    ("->", "(-> data :items first :k)"),
    ("->>", "(->> (:items data) (map :k) (remove nil?))"),
    ("some->", "(some-> data :items first)"),
    ("some->>", "(some->> (:items data) (mapv :k))"),
    ("cond->", "(cond-> 1 (:a data) inc)"),
    ("cond->>", "(cond->> (:items data) (:a data) (mapv :k))"),
    ("vec", "(vec (:items data))"),
    ("map", "(map :k (:items data))"),
    ("remove", "(remove :v (:items data))"),
    ("keep", "(keep :k (:items data))"),
    ("filter", "(filter #(> (:v %) 1) (:items data))"),
    ("group-by", "(group-by :k (:items data))"),
    ("mapv", "(mapv (fn [{:keys [k]}] k) (:items data))"),
    ("pmap", "(pmap :k (:items data))"),
    (
        "map-indexed",
        "(map-indexed (fn [i x] [i x]) (:items data))",
    ),
    ("mapcat", "(mapcat (fn [x] [x x]) (:items data))"),
    ("some", "(some :v (:items data))"),
    ("every?", "(every? :v (:items data))"),
    ("sort-by", "(sort-by :v > (:items data))"),
    ("sort", "(sort > (mapv :v (:items data)))"),
    ("reduce", "(reduce + 0 (mapv :v (:items data)))"),
    ("not-empty", "(not-empty (:items data))"),
    ("identity", "(identity (:a data))"),
    ("zipmap", "(zipmap [:a :b] [1 2])"),
    ("frequencies", "(frequencies (map :k (:items data)))"),
    ("into", "(into {} [[:a 1]])"),
    ("set", "(set (map :k (:items data)))"),
    ("name", "(name (:k data))"),
    ("keyword", "(keyword (:k data))"),
    ("merge-with", "(merge-with + {:a 1} {:a 2})"),
    (
        "reduce-kv",
        "(reduce-kv (fn [m k v] (assoc m k v)) {} {:a 1})",
    ),
];

#[test]
fn every_sugar_head_has_an_example() {
    for head in crate::lisp::parse::SUGAR_HEADS {
        assert!(
            SUGAR_EXAMPLES.iter().any(|(h, _)| h == head),
            "sugar head `{head}` has no example in SUGAR_EXAMPLES"
        );
    }
}

#[test]
fn every_sugar_form_formats_as_written() {
    for (head, form) in SUGAR_EXAMPLES {
        let src = format!(
            "(ns workflow.sugar\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (let [v {form}]\n    {{:v v}}))"
        );
        let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("`{head}`: {d}"));
        let formatted = format_workflow(&wf);
        assert_eq!(formatted, src, "`{head}` prints as written");
        let again = format_workflow(&parse_workflow(&formatted).expect("reparses"));
        assert_eq!(again, formatted, "`{head}` formats idempotently");
    }
}

#[test]
fn and_or_expand_to_let_and_if_so_an_effect_runs_only_when_reached() {
    let wf = parse_workflow(
        r#"(ns workflow.and-or
  (:require [runtara.core :as wf]
            [http :as http]))

(defn run [data]
  (and (:enabled data)
       (http/http-request {:url "x"} {:id "call"})))"#,
    )
    .expect("parses");
    // `(and a b)` with `a` pure is `(if a b a)`: the call is only in the then-branch.
    let Expr::If {
        cond,
        then_branch,
        else_branch,
    } = &wf.body.node
    else {
        panic!("expected an `if`, got {:?}", wf.body.node);
    };
    assert!(matches!(cond.node, Expr::KeywordLookup { .. }));
    assert!(matches!(then_branch.node, Expr::Agent(_)));
    assert!(matches!(
        else_branch.as_deref().map(|e| &e.node),
        Some(Expr::KeywordLookup { .. })
    ));

    // A call as the tested value is bound once, then tested.
    let wf = parse_workflow(
        r#"(ns workflow.and-or
  (:require [runtara.core :as wf]
            [http :as http]))

(defn run [data]
  (or (http/http-request {:url "x"} {:id "call"}) (:fallback data)))"#,
    )
    .expect("parses");
    let Expr::Let { bindings, body } = &wf.body.node else {
        panic!("expected a `let`, got {:?}", wf.body.node);
    };
    assert_eq!(bindings.len(), 1);
    assert!(matches!(bindings[0].value.node, Expr::Agent(_)));
    assert!(matches!(body.node, Expr::If { .. }));
    assert_eq!(
        format_workflow(&wf).lines().last(),
        Some(r#"  (or (http/http-request {:url "x"} {:id "call"}) (:fallback data)))"#),
        "prints as written"
    );
}

#[test]
fn pmap_and_metadata_make_a_split_and_format_stably() {
    let wrap = |body: &str| {
        format!(
            "(ns workflow.p\n  (:require [runtara.core :as wf]\n            [http :as http]))\n\n(defn run [data]\n  (let [r {body}]\n    {{:r r}}))"
        )
    };
    let split_of = |src: &str| {
        let wf = parse_workflow(src).unwrap_or_else(|d| panic!("{d}"));
        let Expr::Let { bindings, .. } = &wf.body.node else {
            panic!("{:?}", wf.body.node)
        };
        let Expr::Split(s) = &bindings[0].value.node else {
            panic!("{:?}", bindings[0].value.node)
        };
        (s.clone(), format_workflow(&wf))
    };

    // `pmap` over an effectful fn is a split that runs its items in parallel.
    let src = wrap("(pmap (fn [u] (http/http-request {:url u})) (:urls data))");
    let (s, formatted) = split_of(&src);
    assert_eq!(s.syntax, SplitSyntax::Pmap);
    assert_eq!(s.parallelism, Some(Parallelism::Unlimited));
    assert!(formatted.contains("(pmap (fn [u]"), "{formatted}");
    assert!(
        !formatted.contains('^'),
        "the default parallelism needs no metadata"
    );
    assert_eq!(
        split_of(&formatted).1,
        formatted,
        "formatting is idempotent"
    );

    // Metadata gives the split its options, and prints back as metadata.
    let src = wrap(
        "^{:parallelism 4\n           :batch-size 2}\n         (pmap (fn [u] (http/http-request {:url u})) (:urls data))",
    );
    let (s, _) = split_of(&src);
    assert_eq!(
        s.parallelism,
        Some(Parallelism::Bounded(4.try_into().unwrap()))
    );
    assert_eq!(s.batch_size.map(|b| b.get()), Some(2));
    let (_, formatted) = split_of(&src);
    let (again, reformatted) = split_of(&formatted);
    assert_eq!(
        (again.syntax, again.parallelism, again.batch_size),
        (s.syntax, s.parallelism, s.batch_size),
        "metadata survives formatting"
    );
    assert_eq!(reformatted, formatted, "formatting is idempotent");
    assert!(formatted.contains("^{:parallelism 4"), "{formatted}");

    let src = wrap("^{:max-retries 2} (mapv (fn [u] (http/http-request {:url u})) (:urls data))");
    let (s, _) = split_of(&src);
    assert_eq!(s.syntax, SplitSyntax::Mapv);
    assert_eq!(s.max_retries, Some(2));

    // Metadata anywhere else is refused.
    let err = parse_workflow(&wrap("^{:parallelism 2} (mapv inc [1 2])")).unwrap_err();
    assert_eq!(err.code, "L010", "{err}");
}

#[test]
fn dont_stop_on_failed_is_refused() {
    let src = r#"(ns workflow.d (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  ^{:dont-stop-on-failed true} (mapv (fn [u] (http/http-request {:url u})) (:urls data)))"#;
    let err = parse_workflow(src).unwrap_err();
    assert_eq!(err.code, "L021", "{err}");
    assert!(
        err.hint.as_deref().unwrap_or("").contains("wf/try"),
        "{err:?}"
    );
}

#[test]
fn loop_and_recur_parse_format_project_and_refuse_what_would_run_forever() {
    let wrap = |body: &str| {
        format!(
            "(ns workflow.l\n  (:require [runtara.core :as wf]\n            [http :as http]))\n\n(defn run [data]\n  (let [pages {body}]\n    pages))"
        )
    };
    let src = wrap(
        "^{:id \"pages\" :timeout-ms 60000}\n          (loop [cursor nil\n                 acc []]\n            (let [page (http/http-request {:url (str \"/orders?c=\" cursor)})]\n              (if (:next (:body page))\n                (recur (:next (:body page)) (vec (concat acc (:items (:body page)))))\n                acc)))",
    );
    let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{d}"));
    let Expr::Let { bindings, .. } = &wf.body.node else {
        panic!()
    };
    let Expr::Loop(l) = &bindings[0].value.node else {
        panic!("{:?}", bindings[0].value.node)
    };
    assert_eq!(l.bindings.len(), 2);
    assert_eq!(l.id.as_deref(), Some("pages"));
    assert!(
        validate_workflow(&wf, None).is_empty(),
        "{:?}",
        validate_workflow(&wf, None)
    );

    // Formatting keeps it a loop, metadata and all, idempotently.
    let formatted = format_workflow(&wf);
    assert!(formatted.contains("(loop [cursor nil"), "{formatted}");
    assert!(
        formatted.contains("^{:id \"pages\" :timeout-ms 60000}"),
        "{formatted}"
    );
    assert!(
        formatted.contains("(recur (:next (:body page))"),
        "{formatted}"
    );
    assert_eq!(
        format_workflow(&parse_workflow(&formatted).expect("reparses")),
        formatted
    );

    // The studio shows a loop node with its bindings.
    let view = project_flow_graph(&wf, None);
    let node = view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Loop)
        .expect("a loop node");
    assert_eq!(node.runtime_step_id.as_deref(), Some("pages"));

    // In the kernel it is the durable while, unbounded in iterations.
    let k = crate::lisp::kernel::expand(&bindings[0].value);
    let crate::lisp::kernel::KExpr::Control(crate::lisp::kernel::Control::While(w)) = k.node else {
        panic!()
    };
    assert_eq!(w.max_iterations, Some(std::num::NonZeroU32::MAX));

    let refused = |body: &str| parse_workflow(&wrap(body)).unwrap_err();
    // A pure loop could run forever where nothing would stop it.
    let err = refused("(loop [i 0] (if (< i 3) (recur (inc i)) i))");
    assert_eq!(err.code, "L010", "{err}");
    assert!(
        err.hint.as_deref().unwrap_or("").contains("reduce"),
        "{err:?}"
    );
    // `recur` only in tail position, with one value per binding.
    let err = refused("(loop [i 0] (let [r (http/http-request {:url \"x\"})] (inc (recur i))))");
    assert_eq!(err.code, "L010", "{err}");
    let err = refused("(loop [i 0] (let [r (http/http-request {:url \"x\"})] (recur i 2)))");
    assert_eq!(err.code, "L022", "{err}");
    let err = refused(
        "(loop [i 0] (let [r (http/http-request {:url \"x\"})] (mapv (fn [x] (recur x)) [1])))",
    );
    assert_eq!(err.code, "L010", "{err}");
    let err = refused("(recur 1)");
    assert_eq!(err.code, "L010", "{err}");
}

#[test]
fn max_lifetime_parses_prints_and_reaches_the_definition() {
    let src = "(ns workflow.life\n  (:require [runtara.core :as wf]))\n\n(def config\n  {:max-lifetime \"30d\"})\n\n(defn run [data]\n  data)";
    let wf = parse_workflow(src).expect("parses");
    assert_eq!(wf.max_lifetime.as_deref(), Some("30d"));
    assert_eq!(
        wf.metadata_summary_json()["maxLifetimeSeconds"],
        serde_json::json!(30 * 86_400)
    );
    assert!(format_workflow(&wf).contains(":max-lifetime \"30d\""));
    assert_eq!(crate::lisp::ast::parse_lifetime_secs("10m"), Some(600));
    assert_eq!(
        crate::lisp::ast::parse_lifetime_secs("1y"),
        Some(31_536_000)
    );
    for bad in ["0d", "30", "d", "1.5h", "-1d"] {
        assert_eq!(crate::lisp::ast::parse_lifetime_secs(bad), None, "{bad}");
    }
    let err = parse_workflow(&src.replace("30d", "soon")).unwrap_err();
    assert_eq!(err.code, "L023", "{err}");
}

#[test]
fn futures_are_a_parallel_block_that_prints_back_as_futures() {
    let wrap = |body: &str| {
        format!(
            "(ns workflow.f\n  (:require [runtara.core :as wf]\n            [http :as http]))\n\n(defn run [data]\n  {body})"
        )
    };
    let src = wrap(
        "(let [order (future (http/http-request {:url \"/order\"}))\n        stock (future (http/http-request {:url \"/stock\"}))]\n    {:order @order\n     :stock @stock})",
    );
    let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{d}\n{src}"));
    assert!(
        validate_workflow(&wf, None).is_empty(),
        "{:?}",
        validate_workflow(&wf, None)
    );
    let formatted = format_workflow(&wf);
    assert!(
        formatted.contains("order (future (http/http-request"),
        "{formatted}"
    );
    assert!(
        formatted.contains("stock (future (http/http-request"),
        "{formatted}"
    );
    assert!(formatted.contains("{:order @order"), "{formatted}");
    assert!(!formatted.contains("__futures"), "{formatted}");
    assert_eq!(
        format_workflow(&parse_workflow(&formatted).expect("reparses")),
        formatted
    );
    // The studio draws the futures as one fork with a branch each.
    let view = project_flow_graph(&wf, None);
    let fork = view
        .nodes
        .iter()
        .find(|n| n.kind == FlowNodeKind::Parallel)
        .expect("a parallel node");
    let FlowNodeDetail::Parallel { branches } = &fork.detail else {
        panic!("{:?}", fork.detail)
    };
    let names: Vec<&str> = branches.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["order", "stock"]);

    let refused = |body: &str| parse_workflow(&wrap(body)).unwrap_err();
    // A future's name without `@`: the future itself, which is never passed around.
    let err = refused("(let [a (future (http/http-request {:url \"x\"}))] a)");
    assert_eq!(err.code, "L010", "{err}");
    // A future outside a `let` binding.
    let err = refused("(future (http/http-request {:url \"x\"}))");
    assert_eq!(err.code, "L010", "{err}");
    // `@` of something that is not a future.
    let err = refused("(let [a 1] @a)");
    assert_eq!(err.code, "L010", "{err}");
    // A future does not see its siblings.
    let err = refused(
        "(let [a (future (http/http-request {:url \"x\"})) b (future (http/http-request {:url (str @a)}))] [@a @b])",
    );
    assert_eq!(err.code, "L010", "{err}");
    // Nor its bare name, which is the future itself, not an outer `a`.
    let err = refused(
        "(let [a 1 a (future (http/http-request {:url \"x\"})) b (future (http/http-request {:url (str a)}))] [@a @b])",
    );
    assert_eq!(err.code, "L010", "{err}");
    // A later binding of the `let` may not take a future's name.
    let err = refused("(let [a (future (http/http-request {:url \"x\"})) a 2] a)");
    assert_eq!(err.code, "L012", "{err}");
}

#[test]
fn recursion_and_the_removed_wf_forms_are_refused_with_their_replacements() {
    let file = |helpers: &str, body: &str| {
        format!(
            "(ns t.rec (:require [runtara.core :as wf] [http :as http]))\n(def config {{:name \"Rec\"}})\n{helpers}\n(defn run [data]\n  {body})"
        )
    };
    // A self-calling helper: no recursion.
    let err = parse_workflow(&file(
        "(defn- countdown [n] (if (= n 0) 0 (countdown (dec n))))",
        "(countdown 3)",
    ))
    .unwrap_err();
    assert_eq!(err.code, "L010", "{err}");
    // `declare`, which only mutual recursion needs: not a top-level form of a workflow.
    let err = parse_workflow(&file("(declare countdown)", "1")).unwrap_err();
    assert_eq!(err.code, "L020", "{err}");

    // The removed `wf/` forms point at the form that replaced them.
    for (body, replacement) in [
        (
            "(wf/while {:max-iterations 3} (fn [p i] (< i 3)) (fn [p i] (wf/delay 1)))",
            "loop",
        ),
        (
            "(wf/split (:items data) (fn [x i] (http/http-request {:url x})))",
            "map-indexed",
        ),
        (
            "(wf/parallel {:a (fn [] (wf/delay 1)) :b (fn [] (wf/delay 2))})",
            "future",
        ),
    ] {
        let err = parse_workflow(&file("", body)).unwrap_err();
        assert_eq!(err.code, "L010", "{body}: {err}");
        assert!(
            err.hint.as_deref().unwrap_or("").contains(replacement),
            "{body}: {err:?}"
        );
    }
}

/// Futures: the steps after a group run alongside it until something reads one
/// of its futures, and a future's failure surfaces where it is read.
#[test]
fn futures_overlap_later_steps_and_fail_where_they_are_read() {
    use crate::lisp::kernel::{Control, KExpr, MAIN_BRANCH, RETHROW_CODE, expand};
    let src = r#"(ns t.f (:require [runtara.core :as wf]))
(def config {:name "F"})
(defn run [data]
  (let [ok (future (let [_ (wf/log :info "f")] 1))
        bad (future (wf/fail {:category :permanent :code "FUT" :message "bad"}))
        between (let [_ (wf/log :info "between")] 2)
        caught (wf/try (fn [] @bad) (fn [err] (:code err)))]
    [@ok between caught]))"#;
    let wf = parse_workflow(src).unwrap();
    let k = expand(&wf.body);
    let KExpr::Let { bindings, .. } = &k.node else {
        panic!()
    };
    // `between` runs as a branch of the group, then is bound from its result.
    let KExpr::Control(Control::Parallel(branches)) = &bindings[0].value.node else {
        panic!("{:?}", bindings[0].value.node)
    };
    let names: Vec<&str> = branches.iter().map(|b| b.name.node.as_str()).collect();
    assert_eq!(names, ["ok", "bad", MAIN_BRANCH]);
    assert_eq!(bindings[1].pattern.single_name(), Some("between"));
    // Every future keeps its failure as its value.
    for b in &branches[..2] {
        assert!(matches!(b.value.node, KExpr::Control(Control::Try { .. })));
    }
    // The re-raise for `@bad` is inside the `wf/try` that reads it, so its handler catches it.
    fn tries_with_rethrow(e: &KExpr, inside_user_try: bool, found: &mut bool) {
        let user_try =
            matches!(e, KExpr::Control(Control::Try { error_var, .. }) if error_var.node == "err");
        if let KExpr::Effect(crate::lisp::kernel::Effect::Fail(f)) = e
            && f.code == RETHROW_CODE
        {
            assert!(inside_user_try, "a re-raise outside the reading try");
            *found = true;
        }
        for c in e.children() {
            tries_with_rethrow(&c.node, inside_user_try || user_try, found);
        }
    }
    let KExpr::Let { body, .. } = &k.node else {
        panic!()
    };
    let mut found = false;
    let KExpr::Let {
        bindings: after, ..
    } = &body.node
    else {
        panic!("{:?}", body.node)
    };
    tries_with_rethrow(&after[0].value.node, false, &mut found);
    assert!(found, "no re-raise for @bad");

    // A future read inside a callback has no single place to fail: refused, unless the
    // callback declares it.
    let refused = |body: &str| parse_workflow(&src.replace("[@ok between caught]", body));
    let err = refused("(mapv (fn [x] (+ x @ok)) [1 2])").unwrap_err();
    assert_eq!(err.code, "L010", "{err}");
    // A read under a condition inside a value computed at once: the other branch does not read
    // the future, and Runtara cannot raise its error under the condition there.
    let err = refused("(str (if (:a data) 0 @ok))").unwrap_err();
    assert_eq!(err.code, "L010", "{err}");
    // Under a condition where a step can stand, it is read where the branch reads it.
    refused("(if (:a data) 0 @ok)").unwrap();
    refused("(let [v (if (:a data) 0 @ok)] (str v))").unwrap();
    refused("(mapv (fn [x] (let [f (future (wf/log :info \"x\"))] @f)) [1 2])").unwrap();
}

#[test]
fn an_unknown_option_names_the_options_the_form_accepts() {
    let err = |body: &str| {
        let src = format!(
            "(ns workflow.t (:require [runtara.core :as wf]))\n(def config {{:name \"T\"}})\n(defn run [data] {body})"
        );
        parse_workflow(&src).expect_err("refused")
    };
    let e = err("(wf/wait-for-signal {:bogus 1})");
    assert_eq!(e.code, "L021");
    let hint = e.hint.expect("a hint");
    assert!(
        hint.contains("`:timeout-ms`") && hint.contains("`:response-schema`"),
        "{hint}"
    );
    let e = err("(wf/fail {:reason \"x\"})");
    assert!(e.hint.expect("a hint").contains("`:code`"));
}

/// `:on-timeout` gives a value when a wait times out: kept and formatted as written,
/// expanded to a `wf/try` that gives the value for `WAIT_TIMEOUT` and re-raises anything else.
#[test]
fn a_wait_on_timeout_gives_its_value_and_re_raises_other_errors() {
    use crate::lisp::format::format_workflow;
    use crate::lisp::kernel::{Control, KExpr, RETHROW_CODE, expand};
    use crate::lisp::validate::validate_workflow;
    let wrap = |opts: &str| {
        format!(
            "(ns workflow.t (:require [runtara.core :as wf]))\n(def config {{:name \"T\" :durable true}})\n(defn run [data] (wf/wait-for-signal {opts}))"
        )
    };
    let src = wrap("{:id \"ok\" :timeout-ms 1000 :on-timeout {:decision \"auto\"}}");
    let wf = parse_workflow(&src).expect("parses");
    assert!(
        validate_workflow(&wf, None)
            .iter()
            .all(|d| d.code != "L030")
    );
    let formatted = format_workflow(&wf);
    assert!(
        formatted.contains(":on-timeout {:decision \"auto\"}"),
        "{formatted}"
    );
    assert_eq!(
        format_workflow(&parse_workflow(&formatted).expect("reparses")),
        formatted
    );

    let k = expand(&wf.body);
    let KExpr::Control(Control::Try { body, handler, .. }) = &k.node else {
        panic!("{:?}", k.node)
    };
    assert!(matches!(body.node, KExpr::Await(_)));
    let KExpr::If { else_branch, .. } = &handler.node else {
        panic!("{:?}", handler.node)
    };
    assert!(matches!(
        &else_branch.as_ref().expect("re-raise").node,
        KExpr::Effect(crate::lisp::kernel::Effect::Fail(f)) if f.code == RETHROW_CODE
    ));

    // Without `:timeout-ms` the wait never times out.
    let e = parse_workflow(&wrap("{:on-timeout 1}")).expect_err("refused");
    assert_eq!(e.code, "L023");
    // The value is computed without steps.
    let wf = parse_workflow(&wrap("{:timeout-ms 1000 :on-timeout (wf/log :info \"x\")}"))
        .expect("parses");
    assert!(
        validate_workflow(&wf, None)
            .iter()
            .any(|d| d.code == "L030")
    );
}
