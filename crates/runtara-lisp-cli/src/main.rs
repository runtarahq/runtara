// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `runtara-lisp` CLI: interactive Linked-WASM REPL, WASM workflow runner,
//! validator, and compiler sharing a unified hierarchical `--agents-dir`
//! (`<ns>/<id>.wasm` + `<ns>/<id>.meta.json`).

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use runtara_dsl::agent_meta::AgentCatalog;
use runtara_dsl::lisp_steps::parse_workflow;
use runtara_lisp::DiagnosticSeverity;
use runtara_lisp_cli::repl::ReplSession;
use runtara_lisp_cli::wasm_repl::{WasmReplExecutor, read_child_lisp_sources};
use runtara_workflows::direct_wasm::DirectStdlibMode;
use runtara_workflows::lisp_compile::{
    LispCompileOptions, compile_lisp_workflow, discover_lisp_agents,
};
use serde_json::{Value, json};

fn usage() {
    eprintln!(
        r#"Usage: runtara-lisp <COMMAND> [OPTIONS]

COMMANDS:
    repl                  Start interactive Runtara Lisp WASM REPL
    run <file.rt>        Compile & execute a workflow inside the Linked-WASM sandbox
    compile <file.rt>    Compile a workflow to a composed workflow.wasm
    check <file.rt>      Parse and statically validate a workflow

COMMON OPTIONS:
    --agents-dir <dir>         Hierarchical agents directory (<ns>/<id>.wasm + .meta.json)
    --extra-agents-dir <dir>   Additional ad-hoc agents directory (repeatable)
    --runtime-dir <dir>        Directory with runtara_workflow_stdlib.wasm & runtara_api_component.wasm
    --workflows-dir <dir>      Directory with child .rt workflows for embed-workflow
    --data <json>              Workflow input JSON object (for `run`)
    -o, --output <path>        Output path for compiled workflow.wasm (for `compile`)
    --linked                   Use linked stdlib mode instead of self-contained fused mode
    --trace                    Print step execution trace (for `run`)
    -h, --help                 Show this help message"#
    );
}

#[derive(Default)]
struct CliOpts {
    command: String,
    file: Option<PathBuf>,
    agents_dirs: Vec<PathBuf>,
    runtime_dir: Option<PathBuf>,
    workflows_dir: Option<PathBuf>,
    data_json: Option<String>,
    output: Option<PathBuf>,
    linked: bool,
    trace: bool,
}

fn parse_cli() -> Result<CliOpts, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        usage();
        std::process::exit(0);
    }
    let mut opts = CliOpts {
        command: args[0].clone(),
        ..Default::default()
    };
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                usage();
                std::process::exit(0);
            }
            "--agents-dir" | "--extra-agents-dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or("--agents-dir requires a directory path")?;
                opts.agents_dirs.push(PathBuf::from(v));
            }
            "--runtime-dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or("--runtime-dir requires a directory path")?;
                opts.runtime_dir = Some(PathBuf::from(v));
            }
            "--workflows-dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or("--workflows-dir requires a directory path")?;
                opts.workflows_dir = Some(PathBuf::from(v));
            }
            "--data" => {
                i += 1;
                let v = args.get(i).ok_or("--data requires a JSON string")?;
                opts.data_json = Some(v.clone());
            }
            "-o" | "--output" => {
                i += 1;
                let v = args.get(i).ok_or("--output requires a file path")?;
                opts.output = Some(PathBuf::from(v));
            }
            "--linked" => opts.linked = true,
            "--trace" => opts.trace = true,
            arg if !arg.starts_with('-') && opts.file.is_none() => {
                opts.file = Some(PathBuf::from(arg));
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
        i += 1;
    }
    if opts.agents_dirs.is_empty()
        && let Ok(env_dir) = std::env::var("RUNTARA_AGENT_COMPONENTS_DIR")
        && !env_dir.is_empty()
    {
        opts.agents_dirs.push(PathBuf::from(env_dir));
    }
    Ok(opts)
}

fn main() -> ExitCode {
    let opts = match parse_cli() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("failed to start tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    let res = match opts.command.as_str() {
        "repl" => run_repl(rt.handle().clone(), opts),
        "run" => run_file(rt.handle().clone(), opts),
        "compile" => compile_file(opts),
        "check" => check_file(opts),
        other => Err(format!(
            "unknown command `{other}` (use repl, run, compile, or check)"
        )),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_repl(rt_handle: tokio::runtime::Handle, opts: CliOpts) -> Result<(), String> {
    let mut session = ReplSession::new(
        rt_handle,
        opts.agents_dirs,
        opts.runtime_dir,
        opts.workflows_dir,
    )
    .map_err(|e| e.to_string())?;

    println!(
        "Runtara Lisp WASM REPL (Linked stdlib) — {} agent(s) loaded. Type `:help` for commands.",
        session.executor.catalog().len()
    );

    let stdin = io::stdin();
    let mut buf = String::new();
    let mut depth: i32 = 0;

    loop {
        if depth == 0 {
            print!("runtara> ");
        } else {
            print!("     ..> ");
        }
        let _ = io::stdout().flush();

        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => return Err(format!("stdin error: {e}")),
        }

        buf.push_str(&line);
        depth = paren_depth(&buf);
        if depth > 0 {
            continue;
        }

        let input = std::mem::take(&mut buf);
        depth = 0;
        match session.eval_input(&input) {
            Ok(Some(out)) => {
                if !out.is_empty() {
                    println!("{out}");
                }
            }
            Ok(None) => break,
            Err(err) => eprintln!("error: {err}"),
        }
    }
    Ok(())
}

fn paren_depth(s: &str) -> i32 {
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escape = false;
    let mut in_comment = false;
    for ch in s.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
            }
            continue;
        }
        if in_str {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            ';' => in_comment = true,
            '"' => in_str = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
    }
    depth
}

fn run_file(rt_handle: tokio::runtime::Handle, opts: CliOpts) -> Result<(), String> {
    let path = opts.file.ok_or("`run` requires a <file.rt> path")?;
    let src = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let executor = WasmReplExecutor::new(
        rt_handle,
        opts.agents_dirs,
        opts.runtime_dir,
        opts.workflows_dir,
    )
    .map_err(|e| e.to_string())?;

    let data: Value = match opts.data_json {
        Some(raw) => serde_json::from_str(&raw).map_err(|e| format!("invalid --data JSON: {e}"))?,
        None => json!({}),
    };

    let res = executor.eval_workflow_source(&src, data, &BTreeMap::new(), None, opts.trace)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&res.value).unwrap_or_else(|_| res.value.to_string())
    );
    if opts.trace {
        eprintln!(
            "--- trace ({} event(s); compile={:.1}ms, exec={:.1}ms) ---",
            res.events.len(),
            res.compile_ms,
            res.exec_ms
        );
        for (kind, payload) in &res.events {
            eprintln!("  [{kind}] {payload}");
        }
    }
    Ok(())
}

fn check_file(opts: CliOpts) -> Result<(), String> {
    let path = opts.file.ok_or("`check` requires a <file.rt> path")?;
    let src = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let wf = parse_workflow(&src).map_err(|d| d.to_string())?;
    let catalog = if opts.agents_dirs.is_empty() {
        AgentCatalog::new()
    } else {
        let discovered = discover_lisp_agents(&opts.agents_dirs)?;
        AgentCatalog::from_agents(discovered.into_iter().map(|a| a.namespace_info).collect())
    };
    let diags = runtara_workflows::lisp_check::check_lisp_workflow_against(
        &wf,
        (!catalog.is_empty()).then_some(&catalog),
    );
    let mut has_error = false;
    for d in &diags {
        if d.severity == DiagnosticSeverity::Error {
            has_error = true;
        }
        eprintln!("{d}");
    }
    if has_error {
        Err("validation failed".to_string())
    } else {
        println!("OK: `{}` ({} warning(s))", wf.name, diags.len());
        Ok(())
    }
}

fn compile_file(opts: CliOpts) -> Result<(), String> {
    let path = opts.file.ok_or("`compile` requires a <file.rt> path")?;
    let out_path = opts.output.unwrap_or_else(|| path.with_extension("wasm"));
    let runtime_dir = opts
        .runtime_dir
        .or_else(|| opts.agents_dirs.first().cloned())
        .ok_or("`compile` requires --runtime-dir (containing runtara_workflow_stdlib.wasm)")?;
    let src = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let children = match &opts.workflows_dir {
        Some(dir) => read_child_lisp_sources(dir).map_err(|e| e.to_string())?,
        None => HashMap::new(),
    };
    let build_dir = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .join(".runtara-lisp-build");
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("workflow")
        .to_string();

    let res = compile_lisp_workflow(
        &src,
        &children,
        LispCompileOptions {
            output_dir: build_dir,
            runtime_components_dir: runtime_dir,
            agents_dirs: opts.agents_dirs,
            workflow_id: stem,
            tenant_id: "local".to_string(),
            version: 1,
            track_events: false,
            stdlib: Some(if opts.linked {
                DirectStdlibMode::Linked
            } else {
                DirectStdlibMode::Fused
            }),
        },
    )?;

    std::fs::copy(&res.binary_path, &out_path).map_err(|e| {
        format!(
            "failed to copy {} -> {}: {e}",
            res.binary_path.display(),
            out_path.display()
        )
    })?;
    println!("compiled {} -> {}", path.display(), out_path.display());
    Ok(())
}
