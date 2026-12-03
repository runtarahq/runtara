// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A pure expression of Runtara Lisp, evaluated by compiling it.
//!
//! An expression is evaluated in one place, a compiled module: the compiler
//! lowers it to its pure IR, compiles that with the plain runtime module (the
//! language's runtime and nothing else, `runtara_rt_plain.wasm` in the
//! components directory), and the module runs in wasmtime with no imports,
//! under a limit on its fuel and on its memory. A module is kept for the
//! same expression asked again.
//!
//! What an expression reads:
//!
//! - in a workflow, `data`, `variables` and `run`, and the names a caller
//!   binds from outside ([`ExpressionInput::bindings`]), which the expression
//!   reads as locals;
//! - in form mode, for a schema field's `:visible-when` and `:required-when`,
//!   any other free name is a field of the form, which is `data`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use runtara_lisp::pure_expr::{PureExprIr, PureLetBinding, PureLetPattern};
use runtara_lisp::{EvalContext, lower_pure_expr, parse_expr};
use serde_json::{Value, json};
use wasmtime::{Config, Engine, Instance, Module, ResourceLimiter, Store};

/// The plain runtime module's file in the components directory.
pub const PLAIN_RUNTIME_FILE: &str = "runtara_rt_plain.wasm";

/// The name the compiled module exports the expression under.
const EXPORT: &str = "evaluate";

/// How many compiled expressions are kept before the cache starts again.
const KEPT_MODULES: usize = 256;

/// The directory the process compiles workflows from, where it names one.
static INSTALLED: OnceLock<PathBuf> = OnceLock::new();

/// Name the directory the process's evaluator reads the plain runtime module
/// from: the one workflows are compiled from, which on a server is its
/// installed component release. Set once, at boot, before anything is
/// evaluated; a later call changes nothing.
pub fn install_components_dir(dir: PathBuf) {
    let _ = INSTALLED.set(dir);
}

/// What an expression is evaluated against.
#[derive(Debug, Clone, Default)]
pub struct ExpressionInput {
    pub data: Value,
    pub variables: Value,
    pub run: Value,
    /// Names bound from outside, read by the expression as locals.
    pub bindings: BTreeMap<String, Value>,
    /// Form mode: a free name other than `data` is a field of `data`.
    pub form: bool,
}

/// How much an evaluation may use.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Wasmtime fuel, about one unit for each instruction run.
    pub fuel: u64,
    /// The most memory the module may grow to, in bytes.
    pub memory_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            fuel: 2_000_000_000,
            memory_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Why an expression gave no value.
#[derive(Debug, Clone, PartialEq)]
pub enum ExpressionError {
    /// The text is not an expression: the parser's diagnostic.
    Parse(Box<runtara_lisp::Diagnostic>),
    /// The expression makes an effect, or did not compile.
    Invalid(String),
    /// The expression ran and failed: its reason.
    Failed(String),
    /// It used all its fuel or its memory.
    Limit(String),
    /// The runtime module or the engine is not there.
    Unavailable(String),
}

impl std::fmt::Display for ExpressionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(diagnostic) => write!(f, "{diagnostic}"),
            Self::Invalid(reason)
            | Self::Failed(reason)
            | Self::Limit(reason)
            | Self::Unavailable(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for ExpressionError {}

/// An expression's source, the names bound from outside, and whether it is a form's.
type ModuleKey = (String, Vec<String>, bool);

/// Compiles expressions and runs them.
pub struct Evaluator {
    engine: Engine,
    runtime: Vec<u8>,
    modules: Mutex<HashMap<ModuleKey, Module>>,
}

/// What a store may grow to, and whether it asked for more.
struct Limited {
    memory_bytes: usize,
    refused: bool,
}

impl ResourceLimiter for Limited {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let allowed = desired <= self.memory_bytes;
        self.refused |= !allowed;
        Ok(allowed)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        _desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(true)
    }
}

impl Evaluator {
    /// An evaluator over the plain runtime module `runtime`.
    pub fn new(runtime: Vec<u8>) -> Result<Self, ExpressionError> {
        let mut config = Config::new();
        config.consume_fuel(true);
        let engine = Engine::new(&config)
            .map_err(|e| ExpressionError::Unavailable(format!("the engine did not build: {e}")))?;
        Ok(Self {
            engine,
            runtime,
            modules: Mutex::new(HashMap::new()),
        })
    }

    /// An evaluator over the plain runtime module in `dir`.
    pub fn from_dir(dir: &Path) -> Result<Self, ExpressionError> {
        let path = dir.join(PLAIN_RUNTIME_FILE);
        let runtime = std::fs::read(&path).map_err(|e| {
            ExpressionError::Unavailable(format!(
                "the runtime module for expressions is missing ({}): {e}",
                path.display()
            ))
        })?;
        Self::new(runtime)
    }

    /// An evaluator over the plain runtime module in `installed`, the
    /// directory workflows are compiled from (a server's installed component
    /// release); without one, in the directory the environment names
    /// (`RUNTARA_DIRECT_WASM_COMPONENTS_DIR`, else
    /// `RUNTARA_AGENT_COMPONENTS_DIR`).
    pub fn for_components(installed: Option<&Path>) -> Result<Self, ExpressionError> {
        let dir = installed
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("RUNTARA_DIRECT_WASM_COMPONENTS_DIR").map(PathBuf::from))
            .or_else(|| std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR").map(PathBuf::from))
            .or_else(workspace_components)
            .ok_or_else(|| {
                ExpressionError::Unavailable(
                    "expressions are evaluated with the components directory, and \
                     RUNTARA_AGENT_COMPONENTS_DIR is not set"
                        .into(),
                )
            })?;
        Self::from_dir(&dir)
    }

    /// The process's evaluator, over the directory [`install_components_dir`]
    /// named, else the one the environment names ([`Self::for_components`]),
    /// made when first asked for.
    pub fn shared() -> Result<&'static Evaluator, ExpressionError> {
        static SHARED: OnceLock<Result<Evaluator, ExpressionError>> = OnceLock::new();
        SHARED
            .get_or_init(|| Self::for_components(INSTALLED.get().map(PathBuf::as_path)))
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Evaluate `source` against `input`, within `limits`.
    pub fn evaluate(
        &self,
        source: &str,
        input: &ExpressionInput,
        limits: Limits,
    ) -> Result<Value, ExpressionError> {
        let names: Vec<String> = input.bindings.keys().cloned().collect();
        let module = self.module(source, names, input.form)?;
        let input = json!({
            "data": input.data,
            "variables": input.variables,
            "run": input.run,
            "bindings": input.bindings,
        });
        self.run(&module, &input.to_string(), limits)
    }

    /// The compiled module of `source`, compiled once.
    fn module(
        &self,
        source: &str,
        names: Vec<String>,
        form: bool,
    ) -> Result<Module, ExpressionError> {
        let key = (source.to_string(), names, form);
        if let Some(module) = self.modules.lock().expect("modules").get(&key) {
            return Ok(module.clone());
        }
        let bytes = compile(&self.runtime, source, &key.1, form)?;
        let module = Module::new(&self.engine, bytes)
            .map_err(|e| ExpressionError::Invalid(format!("the module did not load: {e:#}")))?;
        let mut modules = self.modules.lock().expect("modules");
        if modules.len() >= KEPT_MODULES {
            modules.clear();
        }
        modules.insert(key, module.clone());
        Ok(module)
    }

    fn run(&self, module: &Module, input: &str, limits: Limits) -> Result<Value, ExpressionError> {
        let mut store = Store::new(
            &self.engine,
            Limited {
                memory_bytes: limits.memory_bytes,
                refused: false,
            },
        );
        store.limiter(|state| state as &mut dyn ResourceLimiter);
        store
            .set_fuel(limits.fuel)
            .map_err(|e| ExpressionError::Unavailable(format!("{e:#}")))?;
        let outcome = Self::call(&mut store, module, input);
        match outcome {
            Err(ExpressionError::Failed(_)) if store.data().refused => Err(ExpressionError::Limit(
                "the expression held more memory than allowed".into(),
            )),
            other => other,
        }
    }

    fn call(
        store: &mut Store<Limited>,
        module: &Module,
        input: &str,
    ) -> Result<Value, ExpressionError> {
        let trapped = |e: wasmtime::Error| match e.downcast_ref::<wasmtime::Trap>() {
            Some(wasmtime::Trap::OutOfFuel) => {
                ExpressionError::Limit("the expression ran past its limit".into())
            }
            _ => ExpressionError::Failed(format!("{e:#}")),
        };
        let mut store = store;
        let instance = Instance::new(&mut store, module, &[]).map_err(trapped)?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| ExpressionError::Invalid("the module exports no memory".into()))?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&mut store, "alloc")
            .map_err(|e| ExpressionError::Invalid(format!("{e:#}")))?;
        let length = i32::try_from(input.len())
            .map_err(|_| ExpressionError::Limit("the input is too large".into()))?;
        let at = alloc.call(&mut store, length).map_err(trapped)?;
        memory
            .write(&mut store, at as usize, input.as_bytes())
            .map_err(|e| ExpressionError::Limit(format!("the input does not fit: {e}")))?;
        let function = instance
            .get_typed_func::<(i32, i32), i32>(&mut store, EXPORT)
            .map_err(|e| ExpressionError::Invalid(format!("{e:#}")))?;
        let record = function.call(&mut store, (at, length)).map_err(trapped)? as usize;
        let mut words = [0; 12];
        memory
            .read(&store, record, &mut words)
            .map_err(|e| ExpressionError::Failed(e.to_string()))?;
        let word = |i: usize| u32::from_le_bytes(words[i * 4..i * 4 + 4].try_into().expect("4"));
        let mut text = vec![0; word(2) as usize];
        memory
            .read(&store, word(1) as usize, &mut text)
            .map_err(|e| ExpressionError::Failed(e.to_string()))?;
        let text = String::from_utf8_lossy(&text).into_owned();
        if word(0) != 1 {
            return Err(ExpressionError::Failed(text));
        }
        serde_json::from_str(&text)
            .map_err(|e| ExpressionError::Failed(format!("the result is not JSON: {e}")))
    }
}

/// The module of `source`, which exports it as [`EXPORT`]: `names` are read
/// from the input's `bindings`.
fn compile(
    runtime: &[u8],
    source: &str,
    names: &[String],
    form: bool,
) -> Result<Vec<u8>, ExpressionError> {
    let parsed = parse_expr(source).map_err(|d| ExpressionError::Parse(Box::new(d)))?;
    let mut context = if form {
        EvalContext::form(Value::Null)
    } else {
        EvalContext::workflow(Value::Null, Value::Null, Value::Null)
    };
    for name in names {
        context.locals.insert(name.clone(), Value::Null);
    }
    let mut ir = lower_pure_expr(&parsed.node, &context)
        .map_err(|e| ExpressionError::Invalid(e.to_string()))?;
    // The lowering binds each name it was given around the expression, to the
    // value the context held for it. The module is compiled once and run with
    // other values, so each is read from the input's `bindings` instead.
    let from_input = |name: &str| PureExprIr::GetKey {
        key: name.to_string(),
        target: Box::new(PureExprIr::Ref {
            path: "bindings".into(),
        }),
        default: None,
    };
    if !names.is_empty() {
        match &mut ir {
            PureExprIr::Let { bindings, .. } => {
                for binding in bindings.iter_mut() {
                    if let PureLetPattern::Ident { name } = &binding.pattern
                        && names.contains(name)
                    {
                        binding.value = from_input(name);
                    }
                }
            }
            _ => {
                ir = PureExprIr::Let {
                    bindings: names
                        .iter()
                        .map(|name| PureLetBinding {
                            pattern: PureLetPattern::Ident { name: name.clone() },
                            value: from_input(name),
                        })
                        .collect(),
                    body: Box::new(ir),
                };
            }
        }
    }
    let runtime = runtara_compiler::link::Runtime::parse(runtime)
        .map_err(|e| ExpressionError::Unavailable(format!("the runtime module: {e}")))?;
    let linked = runtara_compiler::pure::compile(&runtime, &[(EXPORT, &ir)])
        .map_err(|e| ExpressionError::Invalid(e.to_string()))?;
    Ok(linked.bytes)
}

/// Where a test finds the components when no directory is named: the
/// workspace's staged components. Outside tests, none.
fn workspace_components() -> Option<PathBuf> {
    cfg!(test).then(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/agent-components"))
}

/// The process's evaluator, for a test: none when the components build has
/// not run, and the test says it was skipped.
#[cfg(test)]
pub(crate) fn test_evaluator() -> Option<&'static Evaluator> {
    let found = Evaluator::shared().ok();
    if found.is_none() {
        eprintln!("SKIPPED: {PLAIN_RUNTIME_FILE} not found; run scripts/build-agent-components.sh");
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evaluator() -> Option<&'static Evaluator> {
        test_evaluator()
    }

    #[test]
    fn an_expression_reads_its_input_and_its_bindings() {
        let Some(evaluator) = evaluator() else { return };
        let input = ExpressionInput {
            data: json!({"items": [1, 2, 3]}),
            variables: json!({"rate": 2}),
            bindings: [("extra".to_string(), json!(10))].into(),
            ..Default::default()
        };
        assert_eq!(
            evaluator
                .evaluate(
                    "(+ extra (* (:rate variables) (reduce + 0 (:items data))))",
                    &input,
                    Limits::default()
                )
                .unwrap(),
            json!(22)
        );
    }

    #[test]
    fn a_condition_reads_the_form_s_fields() {
        let Some(evaluator) = evaluator() else { return };
        let input = ExpressionInput {
            data: json!({"role": "admin"}),
            form: true,
            ..Default::default()
        };
        assert_eq!(
            evaluator
                .evaluate(r#"(= role "admin")"#, &input, Limits::default())
                .unwrap(),
            json!(true)
        );
        assert_eq!(
            evaluator
                .evaluate(r#"(= (:role form) "user")"#, &input, Limits::default())
                .unwrap(),
            json!(false)
        );
    }

    #[test]
    fn a_pure_loop_runs_and_its_limits_hold() {
        let Some(evaluator) = evaluator() else { return };
        let input = ExpressionInput::default();
        assert_eq!(
            evaluator
                .evaluate(
                    "(loop [i 0 acc 0] (if (< i 10) (recur (inc i) (+ acc i)) acc))",
                    &input,
                    Limits::default()
                )
                .unwrap(),
            json!(45)
        );
        let endless = "(loop [i 0] (recur (inc i)))";
        assert!(matches!(
            evaluator.evaluate(
                endless,
                &input,
                Limits {
                    fuel: 1_000_000,
                    ..Limits::default()
                }
            ),
            Err(ExpressionError::Limit(_))
        ));
    }

    #[test]
    fn what_is_not_a_pure_expression_is_refused() {
        let Some(evaluator) = evaluator() else { return };
        let input = ExpressionInput::default();
        assert!(matches!(
            evaluator.evaluate("(+ 1", &input, Limits::default()),
            Err(ExpressionError::Parse(_))
        ));
        assert!(matches!(
            evaluator.evaluate("(wf/now)", &input, Limits::default()),
            Err(ExpressionError::Invalid(_) | ExpressionError::Parse(_))
        ));
        assert!(matches!(
            evaluator.evaluate(
                r#"(fail {:code "X" :message "no"})"#,
                &input,
                Limits::default()
            ),
            Err(ExpressionError::Failed(_) | ExpressionError::Invalid(_))
        ));
    }
}
