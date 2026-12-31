// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compile a workflow or a pure expression and run it, with the plain runtime module and no
//! effects declared: the language on its own.
//!
//! ```sh
//! cargo run -p runtara-lisp-run -- -e '(+ 1 (:a data))' --data '{"a": 41}'
//! cargo run -p runtara-lisp-run -- workflow.rt --data '{"a": 41}'
//! ```
//!
//! The compiled module imports nothing and runs in wasmtime. A workflow that calls an effect
//! does not compile here: none is declared. The result is printed as JSON; an error or a
//! refusal goes to standard error, and the exit status is 1.
//!
//! The runtime module is built from this checkout on every run, so a change to an operator
//! is in the next run. `--runtime` names one already built instead.
//!
//! With `RUNTARA_LISP_RUN_MEMORY` set, the size the instance's memory grew to is written to
//! standard error.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use runtara_compiler::link::Runtime;
use runtara_compiler::{pure, workflow};
use runtara_lisp::{EffectDeclarations, EvalContext, lower_pure_expr, parse_expr};
use serde_json::{Value, json};
use wasmtime::{Engine, Instance, Module, Store};

const USAGE: &str = "\
usage: runtara-lisp-run [options] <workflow.rt>
       runtara-lisp-run [options] -e <expression>

options:
  -h, --help          show this help and exit
  --data <json>       what `data` is; `{}` when not given
  --data-file <path>  the same, read from a file
  --runtime <path>    a plain runtime module; built from this checkout when not given
  -o <path>           also write the compiled module there";

/// What to compile.
#[derive(Debug, PartialEq, Eq)]
enum Source {
    Workflow(PathBuf),
    Expression(String),
}

#[derive(Debug, PartialEq)]
struct Arguments {
    source: Source,
    data: Value,
    runtime: Option<PathBuf>,
    output: Option<PathBuf>,
}

#[derive(Debug, PartialEq)]
enum Action {
    Help,
    Run(Arguments),
}

fn parse_args<I, S>(given: I) -> Result<Action, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let (mut source, mut data, mut runtime, mut output) = (None, json!({}), None, None);
    let mut given = given.into_iter().map(Into::into);
    while let Some(argument) = given.next() {
        if matches!(argument.as_str(), "-h" | "--help") {
            return Ok(Action::Help);
        }
        let mut value = || {
            given
                .next()
                .ok_or_else(|| format!("`{argument}` needs a value"))
        };
        let read = match argument.as_str() {
            "-e" => Source::Expression(value()?),
            "--data" => {
                data = serde_json::from_str(&value()?)
                    .map_err(|e| format!("`--data` is not JSON: {e}"))?;
                continue;
            }
            "--data-file" => {
                let path = PathBuf::from(value()?);
                data = serde_json::from_slice(&read(&path)?)
                    .map_err(|e| format!("{}: not JSON: {e}", path.display()))?;
                continue;
            }
            "--runtime" => {
                runtime = Some(PathBuf::from(value()?));
                continue;
            }
            "-o" => {
                output = Some(PathBuf::from(value()?));
                continue;
            }
            option if option.starts_with('-') => return Err(format!("no option `{option}`")),
            path => Source::Workflow(PathBuf::from(path)),
        };
        if source.replace(read).is_some() {
            return Err("one workflow or one expression".to_string());
        }
    }
    Ok(Action::Run(Arguments {
        source: source.ok_or("nothing to compile")?,
        data,
        runtime,
        output,
    }))
}

/// The plain runtime module's bytes, built from this checkout.
fn build_runtime() -> Result<Vec<u8>, String> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(&workspace)
        .args(["build", "--quiet", "--locked", "-p", "runtara-rt-plain"])
        .args([
            "--target",
            "wasm32-unknown-unknown",
            "--profile",
            "wasm-release",
        ])
        .status()
        .map_err(|e| format!("cargo did not run: {e}"))?;
    if !status.success() {
        return Err("the runtime module failed to build".to_string());
    }
    read(&workspace.join("target/wasm32-unknown-unknown/wasm-release/runtara_rt_plain.wasm"))
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The module of a workflow, with the name of its file before a diagnostic's place.
fn compile_workflow(path: &Path, runtime: &[u8]) -> Result<Vec<u8>, String> {
    let source = String::from_utf8(read(path)?).map_err(|e| format!("{}: {e}", path.display()))?;
    match workflow::compile(&source, &EffectDeclarations::new(), runtime) {
        Ok(compiled) => Ok(compiled.module),
        Err(workflow::CompileError::Parse(d)) => {
            let hint = d.hint.map(|h| format!("\n  {h}")).unwrap_or_default();
            Err(format!(
                "{}:{}:{}: {}{hint}",
                path.display(),
                d.span.line,
                d.span.col,
                d.message
            ))
        }
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The module of an expression, which exports it as `run`.
fn compile_expression(text: &str, runtime: &[u8]) -> Result<Vec<u8>, String> {
    let parsed =
        parse_expr(text).map_err(|d| format!("{}:{}: {}", d.span.line, d.span.col, d.message))?;
    let context = EvalContext::workflow();
    let ir = lower_pure_expr(&parsed.node, &context).map_err(|e| e.to_string())?;
    let runtime = Runtime::parse(runtime).map_err(|e| e.to_string())?;
    let linked = pure::compile(&runtime, &[("run", &ir)]).map_err(|e| e.to_string())?;
    Ok(linked.bytes)
}

/// Call the module's `run` with `input` in an instance with no imports: the status it gave
/// and its text.
fn run(module: &[u8], input: &Value) -> Result<(u32, String), String> {
    let engine = Engine::default();
    let module = Module::new(&engine, module).map_err(|e| format!("{e:#}"))?;
    run_module(&engine, &module, input)
}

/// [`run`], for a module wasmtime has compiled: an instance of its own for each call.
fn run_module(engine: &Engine, module: &Module, input: &Value) -> Result<(u32, String), String> {
    let failed = |e: wasmtime::Error| format!("{e:#}");
    let mut store = Store::new(engine, ());
    let instance = Instance::new(&mut store, module, &[]).map_err(failed)?;
    let memory = instance
        .get_memory(&mut store, "memory")
        .ok_or("the module exports no memory")?;
    let alloc = instance
        .get_typed_func::<i32, i32>(&mut store, "alloc")
        .map_err(failed)?;
    let input = input.to_string();
    let at = alloc.call(&mut store, input.len() as i32).map_err(failed)?;
    memory
        .write(&mut store, at as usize, input.as_bytes())
        .map_err(|e| e.to_string())?;
    let function = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, "run")
        .map_err(failed)?;
    let record = function
        .call(&mut store, (at, input.len() as i32))
        .map_err(failed)? as usize;
    let mut words = [0; 12];
    memory
        .read(&store, record, &mut words)
        .map_err(|e| e.to_string())?;
    let word = |i: usize| u32::from_le_bytes(words[i * 4..i * 4 + 4].try_into().unwrap());
    let mut text = vec![0; word(2) as usize];
    memory
        .read(&store, word(1) as usize, &mut text)
        .map_err(|e| e.to_string())?;
    // What the run's memory grew to, for whoever asks: the size is the most it ever held.
    if std::env::var_os("RUNTARA_LISP_RUN_MEMORY").is_some() {
        eprintln!("memory: {} KiB", memory.data_size(&store) / 1024);
    }
    Ok((word(0), String::from_utf8_lossy(&text).into_owned()))
}

/// JSON text over several lines; any other text as it is.
fn pretty(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .and_then(|value| serde_json::to_string_pretty(&value))
        .unwrap_or_else(|_| text.to_string())
}

fn main() -> ExitCode {
    let arguments = match parse_args(std::env::args().skip(1)) {
        Ok(Action::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Action::Run(arguments)) => arguments,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let ran = arguments
        .runtime
        .as_deref()
        .map_or_else(build_runtime, read)
        .and_then(|runtime| match &arguments.source {
            Source::Workflow(path) => compile_workflow(path, &runtime),
            Source::Expression(text) => compile_expression(text, &runtime),
        })
        .and_then(|module| {
            if let Some(path) = &arguments.output {
                std::fs::write(path, &module).map_err(|e| format!("{}: {e}", path.display()))?;
            }
            let input = json!({"data": arguments.data, "variables": {}, "run": {}});
            run(&module, &input)
        });
    match ran {
        Ok((1, text)) => {
            println!("{}", pretty(&text));
            ExitCode::SUCCESS
        }
        Ok((2, text)) => {
            eprintln!("suspended: {}", pretty(&text));
            ExitCode::FAILURE
        }
        Ok((_, text)) => {
            eprintln!("error: {}", pretty(&text));
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every workflow of `examples/plain` gives, for each input recorded beside it in
    /// `cases.json`, the result or the error recorded there.
    #[test]
    fn every_example_gives_its_recorded_results() {
        let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plain");
        let cases: Value = serde_json::from_slice(&read(&examples.join("cases.json")).unwrap())
            .expect("cases.json is JSON");
        let cases = cases.as_object().expect("cases.json is an object");
        let mut files: Vec<String> = std::fs::read_dir(&examples)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".rt"))
            .collect();
        files.sort();
        assert!(!files.is_empty(), "no examples");
        let recorded: Vec<&String> = cases.keys().collect();
        assert_eq!(
            files.iter().collect::<Vec<_>>(),
            recorded,
            "each example has its cases, and each set of cases its example"
        );
        let runtime = build_runtime().unwrap();
        // A test build of wasmtime is slow to compile a module, and slower to optimise one.
        let mut config = wasmtime::Config::new();
        config.cranelift_opt_level(wasmtime::OptLevel::None);
        let engine = Engine::new(&config).unwrap();
        let mut failures = Vec::new();
        for file in &files {
            let module =
                compile_workflow(&examples.join(file), &runtime).unwrap_or_else(|e| panic!("{e}"));
            let module = Module::new(&engine, &module).unwrap_or_else(|e| panic!("{file}: {e}"));
            let cases = cases[file]
                .as_array()
                .expect("an example's cases are a list");
            assert!(!cases.is_empty(), "{file} has no case");
            for case in cases {
                let input = json!({"data": case["data"], "variables": {}, "run": {}});
                let (status, text) =
                    run_module(&engine, &module, &input).unwrap_or_else(|e| panic!("{file}: {e}"));
                let got: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
                let (wanted, want) = match case.get("error") {
                    Some(error) => (0, error),
                    None => (1, &case["result"]),
                };
                if (status, &got) != (wanted, want) {
                    failures.push(format!(
                        "{file} with {}:\n    recorded: {wanted} {want}\n    gives:    {status} {got}",
                        case["data"]
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn help_flags_request_help_and_usage_documents_them() {
        assert_eq!(parse_args(["--help"]), Ok(Action::Help));
        assert_eq!(parse_args(["-h"]), Ok(Action::Help));
        assert_eq!(parse_args(["--data", "{}", "--help"]), Ok(Action::Help));
        assert!(USAGE.contains("-h, --help"));
    }

    #[test]
    fn parses_expressions_workflows_and_options() {
        assert_eq!(
            parse_args(["-e", "(+ 1 (:a data))", "--data", "{\"a\": 41}"]),
            Ok(Action::Run(Arguments {
                source: Source::Expression("(+ 1 (:a data))".to_string()),
                data: json!({"a": 41}),
                runtime: None,
                output: None,
            }))
        );
        assert_eq!(
            parse_args([
                "examples/plain/01_binary_search.rt",
                "--runtime",
                "plain.wasm",
                "-o",
                "out.wasm",
            ]),
            Ok(Action::Run(Arguments {
                source: Source::Workflow(PathBuf::from("examples/plain/01_binary_search.rt")),
                data: json!({}),
                runtime: Some(PathBuf::from("plain.wasm")),
                output: Some(PathBuf::from("out.wasm")),
            }))
        );
    }

    #[test]
    fn rejects_invalid_arguments() {
        assert_eq!(parse_args([""; 0]), Err("nothing to compile".to_string()));
        assert_eq!(
            parse_args(["--unknown"]),
            Err("no option `--unknown`".to_string())
        );
        assert_eq!(parse_args(["-e"]), Err("`-e` needs a value".to_string()));
        assert_eq!(
            parse_args(["a.rt", "b.rt"]),
            Err("one workflow or one expression".to_string())
        );
    }
}
