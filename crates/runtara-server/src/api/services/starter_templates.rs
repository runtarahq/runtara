//! Curated Runtara Lisp starter templates for onboarding suggestions (SYN-986).
//!
//! When a user starts a workflow from one of the suggested starters on `/new`
//! (`sug_approvals`, `sug_documents`, `sug_reconciliation`, `sug_support`, `sug_orders`),
//! we scaffold a valid, runnable Runtara Lisp workflow instead of an empty canvas.

fn escape_lisp_string(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

fn namespace_for(suggestion_id: &str, workflow_name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in workflow_name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            slug.push(lower);
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    let suffix = if trimmed.is_empty() || trimmed.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        suggestion_id.replace('_', "-")
    } else {
        trimmed.chars().take(40).collect()
    };
    format!("starter.{suffix}")
}

/// Return a curated Runtara Lisp workflow scaffold for `suggestion_id`, if recognized.
pub fn starter_lisp_for(suggestion_id: &str, workflow_name: &str) -> Option<String> {
    let ns = namespace_for(suggestion_id, workflow_name);
    let escaped_name = escape_lisp_string(workflow_name.trim());
    let source = match suggestion_id.trim() {
        "sug_approvals" => format!(
            r#"(ns {ns}
  (:require [runtara.core :as wf]))

(def config
  {{:name "{escaped_name}"
   :description "Pause for manager approval before paying large bills."
   :inputs {{:vendor {{:type :string :required false}}
            :amount {{:type :number :required false}}
            :invoice_id {{:type :string :required false}}}}}})

(defn run [data]
  (let [vendor (or (:vendor data) "Acme Supplier")
        amount (or (:amount data) 2500)
        invoice-id (or (:invoice_id data) "INV-1001")]
    (if (> amount 1000)
      (let [approval ^{{:id "approve-bill" :name "Approve payment"}}
            (wf/wait-for-signal
              {{:timeout-ms 86400000
               :message "Approve payment for this invoice?"
               :response-schema {{:decision {{:type :string
                                            :required true
                                            :enum ["approve" "reject"]}}}}
               :action {{:key "approve_bill_payment"
                        :context {{:vendor vendor
                                  :amount amount
                                  :invoice invoice-id}}}}}})]
        (if (= (:decision approval) "approve")
          (do
            ^{{:id "log-approved" :name "Log approval" :context {{:vendor vendor :amount amount :invoice invoice-id}}}}
            (wf/log :info "Payment approved")
            {{:status "approved" :vendor vendor :amount amount :invoice_id invoice-id}})
          (do
            ^{{:id "log-rejected" :name "Log rejection" :context {{:vendor vendor :amount amount :invoice invoice-id}}}}
            (wf/log :warning "Payment rejected")
            {{:status "rejected" :vendor vendor :amount amount :invoice_id invoice-id}})))
      (do
        ^{{:id "log-auto-approved" :name "Log auto-approval" :context {{:vendor vendor :amount amount :invoice invoice-id}}}}
        (wf/log :info "Auto-approved below threshold")
        {{:status "auto_approved" :vendor vendor :amount amount :invoice_id invoice-id}}))))
"#
        ),
        "sug_documents" => format!(
            r#"(ns {ns}
  (:require [runtara.core :as wf]))

(def config
  {{:name "{escaped_name}"
   :description "Record incoming invoice emails and route them for review."
   :inputs {{:subject {{:type :string :required false}}
            :from {{:type :string :required false}}}}}})

(defn run [data]
  (let [subject (or (:subject data) "Incoming invoice")
        sender (or (:from data) "billing@vendor.example")]
    ^{{:id "log-invoice-email" :name "Log incoming invoice" :context {{:subject subject :from sender}}}}
    (wf/log :info "Received invoice email")
    {{:status "received" :subject subject :from sender}}))
"#
        ),
        "sug_reconciliation" => format!(
            r#"(ns {ns}
  (:require [runtara.core :as wf]))

(def config
  {{:name "{escaped_name}"
   :description "Nightly payout reconciliation check."}})

(defn run [data]
  (let [run-at ^{{:id "reconciliation-time" :name "Capture run timestamp"}} (wf/now)]
    ^{{:id "log-reconciliation" :name "Log reconciliation start" :context {{:timestamp run-at :trigger data}}}}
    (wf/log :info "Starting payout reconciliation")
    {{:status "checked" :checked_at run-at}}))
"#
        ),
        "sug_support" => format!(
            r#"(ns {ns}
  (:require [runtara.core :as wf]))

(def config
  {{:name "{escaped_name}"
   :description "Inspect incoming support email and route by urgency."
   :inputs {{:subject {{:type :string :required false}}
            :from {{:type :string :required false}}
            :urgent {{:type :boolean :required false}}}}}})

(defn run [data]
  (let [subject (or (:subject data) "Support request")
        sender (or (:from data) "customer@example.com")]
    (if (:urgent data)
      (do
        ^{{:id "log-urgent" :name "Flag urgent request" :context {{:subject subject :from sender}}}}
        (wf/log :warning "Urgent support ticket received")
        {{:queue "priority" :subject subject :from sender}})
      (do
        ^{{:id "log-standard" :name "Route standard request" :context {{:subject subject :from sender}}}}
        (wf/log :info "Standard support ticket received")
        {{:queue "standard" :subject subject :from sender}}))))
"#
        ),
        "sug_orders" => format!(
            r#"(ns {ns}
  (:require [runtara.core :as wf]))

(def config
  {{:name "{escaped_name}"
   :description "Validate incoming orders before releasing them to the warehouse."
   :inputs {{:order_id {{:type :string :required false}}
            :total {{:type :number :required false}}}}}})

(defn run [data]
  (let [order-id (or (:order_id data) "ORD-1001")
        total (or (:total data) 0)]
    ^{{:id "log-order" :name "Log order release" :context {{:order_id order-id :total total}}}}
    (wf/log :info "Releasing order to warehouse")
    {{:status "released" :order_id order-id :total total}}))
"#
        ),
        _ => return None,
    };
    Some(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_dsl::agent_meta::AgentCatalog;
    use runtara_lisp::DiagnosticSeverity;

    #[test]
    fn every_starter_template_parses_and_validates_cleanly() {
        let catalog = AgentCatalog::new();
        for (id, name) in [
            ("sug_approvals", "Ask before paying large bills"),
            ("sug_documents", "Read invoices that arrive by email"),
            (
                "sug_reconciliation",
                "Match yesterday's payouts to the books",
            ),
            ("sug_support", "Sort support email and route it"),
            ("sug_orders", "Release new orders to the warehouse"),
        ] {
            let src = starter_lisp_for(id, name).expect("starter should exist");
            let wf = runtara_dsl::lisp_steps::parse_workflow(&src)
                .unwrap_or_else(|e| panic!("{id} failed to parse: {e}\n{src}"));
            assert_eq!(wf.name, name);
            let diags =
                runtara_workflows::lisp_check::check_lisp_workflow_against(&wf, Some(&catalog));
            let errors: Vec<_> = diags
                .iter()
                .filter(|d| d.severity == DiagnosticSeverity::Error)
                .collect();
            assert!(
                errors.is_empty(),
                "{id} has validation errors: {errors:?}\n{src}"
            );
        }
        assert!(starter_lisp_for("unknown_starter", "Foo").is_none());
    }
}
