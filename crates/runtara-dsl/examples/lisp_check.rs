// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI validator for the Runtara Lisp PoC (`cargo run -p runtara-dsl --example lisp_check --features lisp-poc`).
//!
//! Reads a Runtara Lisp workflow from stdin, parses and validates it (optionally
//! against an `AgentCatalog` JSON file passed via `--catalog <path>`), projects
//! its `FlowGraphView`, and prints a machine-readable JSON report to stdout.

use std::io::Read;

use runtara_dsl::agent_meta::AgentCatalog;
use runtara_dsl::lisp::{
    DiagnosticSeverity, format_workflow, parse_workflow, project_flow_graph, validate_workflow,
};
use serde_json::json;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut catalog: Option<AgentCatalog> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--catalog" && i + 1 < args.len() {
            let path = &args[i + 1];
            let content = std::fs::read_to_string(path).unwrap_or_else(|e| {
                eprintln!("failed to read catalog {path}: {e}");
                std::process::exit(2);
            });
            catalog = Some(AgentCatalog::from_json(&content).unwrap_or_else(|e| {
                eprintln!("failed to parse catalog {path}: {e}");
                std::process::exit(2);
            }));
            i += 2;
        } else {
            eprintln!("usage: lisp_check [--catalog <agents.json>] < workflow.lisp");
            std::process::exit(2);
        }
    }

    let mut source = String::new();
    std::io::stdin()
        .read_to_string(&mut source)
        .unwrap_or_else(|e| {
            eprintln!("failed to read stdin: {e}");
            std::process::exit(2);
        });

    let wf = match parse_workflow(&source) {
        Ok(wf) => wf,
        Err(diag) => {
            let out = json!({
                "valid": false,
                "stage": "parse",
                "diagnostics": [diag],
                "errors": [diag.to_string()],
                "warnings": [],
                "stepIds": []
            });
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
            std::process::exit(1);
        }
    };

    let diagnostics = validate_workflow(&wf, catalog.as_ref());
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    for d in &diagnostics {
        match d.severity {
            DiagnosticSeverity::Error => errors.push(d.to_string()),
            DiagnosticSeverity::Warning => warnings.push(d.to_string()),
        }
    }
    let valid = errors.is_empty();
    let view = project_flow_graph(&wf, None);
    let step_ids: Vec<String> = view
        .nodes
        .iter()
        .filter(|n| n.id != "start" && n.id != "finish")
        .map(|n| n.id.clone())
        .collect();
    let formatted = format_workflow(&wf);

    let out = json!({
        "valid": valid,
        "stage": if valid { "ok" } else { "validate" },
        "workflowName": wf.name,
        "diagnostics": diagnostics,
        "errors": errors,
        "warnings": warnings,
        "stepIds": step_ids,
        "formatted": formatted
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
    if !valid {
        std::process::exit(1);
    }
}
