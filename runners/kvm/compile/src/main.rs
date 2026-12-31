//! `compile INPUT OUTPUT`: checks a workflow's component against the guest
//! runtime and compiles it ahead of time for it. What it refuses, and why,
//! goes to standard error, and it exits non-zero.
//!
//! Two passes. The first types the component against the runtime's host
//! interfaces on this host's engine (its code discarded, so unoptimized): a
//! component that imports what the runtime does not offer, or that is not a
//! command, is refused here rather than when its run starts. The second makes
//! the code the guest runs, for the runtime's target. Nothing of the
//! component is run: no Store is made.
//!
//! It is the first thing to parse a tenant's bytes, and is confined before
//! it reads them (`confine`): no path, no network, no new privileges, its
//! memory, time and output bounded.
//!
//! Derived from Fenders' `fenders-component` (Apache-2.0; see NOTICE).
#[cfg(target_os = "linux")]
mod confine;

use anyhow::{Context, Result, ensure};
use runtara_kvm_engine::{MAX_COMPONENT_BYTES, RUN_EXPORTS, TARGET};
use std::io::{Read, Write};
use std::process::ExitCode;
use wasmtime::component::{Component, Linker, ResourceTable, types::ComponentItem};
use wasmtime::{Engine, OptLevel};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

/// A host for typing only: never instantiated.
struct Host {
    wasi: WasiCtx,
    http: WasiHttpCtx,
    table: ResourceTable,
}

impl WasiView for Host {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for Host {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: wasmtime_wasi_http::default_hooks(),
        }
    }
}

/// Refuses what the runtime cannot run: not a component, imports it does
/// not offer, or no command `run`.
fn check(wasm: &[u8]) -> Result<()> {
    ensure!(
        wasm.len() <= MAX_COMPONENT_BYTES,
        "the component is over {MAX_COMPONENT_BYTES} bytes"
    );
    ensure!(
        wasm.starts_with(b"\0asm\x0d\0\x01\0"),
        "not a WebAssembly component"
    );
    let mut config = runtara_kvm_engine::config();
    config.cranelift_opt_level(OptLevel::None);
    let engine = Engine::new(&config)?;
    let component = Component::new(&engine, wasm)
        .map_err(anyhow::Error::from)
        .context("not a valid component")?;
    let mut linker = Linker::<Host>::new(&engine);
    runtara_kvm_engine::link(&mut linker)?;
    let pre = linker
        .instantiate_pre(&component)
        .map_err(anyhow::Error::from)
        .context("the component imports what the runtime does not offer")?;
    // `instantiate_pre` checks names; a function's type is checked only when
    // an instance is made, so `run`'s is checked here.
    let command = RUN_EXPORTS.into_iter().any(|interface| {
        let Some((_, index)) = component.get_export(None, interface) else {
            return false;
        };
        match component.get_export(Some(&index), "run") {
            Some((ComponentItem::ComponentFunc(run), _)) => run
                .typecheck::<(), (Result<(), ()>,)>(&pre.instance_type())
                .is_ok(),
            _ => false,
        }
    });
    ensure!(command, "the component is not a WASI command (no `run`)");
    Ok(())
}

/// The code the guest runtime loads.
fn compile(wasm: &[u8]) -> Result<Vec<u8>> {
    check(wasm)?;
    let mut config = runtara_kvm_engine::config();
    config.target(TARGET)?;
    Ok(Engine::new(&config)?.precompile_component(wasm)?)
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [input, output] = args.as_slice() else {
        anyhow::bail!("usage: compile INPUT OUTPUT");
    };
    // Both opened before it is confined: from then on it reaches no path.
    let input =
        std::fs::File::open(input).with_context(|| format!("{}", input.to_string_lossy()))?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .with_context(|| format!("{}", output.to_string_lossy()))?;
    #[cfg(target_os = "linux")]
    confine::compiler()?;
    let mut wasm = Vec::new();
    input
        .take(MAX_COMPONENT_BYTES as u64 + 1)
        .read_to_end(&mut wasm)?;
    let compiled = compile(&wasm)?;
    output.write_all(&compiled)?;
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND: &str = r#"(component
      (core module $m (func (export "run") (result i32) i32.const 0))
      (core instance $i (instantiate $m))
      (func $run (result (result)) (canon lift (core func $i "run")))
      (instance $cli (export "run" (func $run)))
      (export "wasi:cli/run@0.2.6" (instance $cli)))"#;

    #[test]
    fn a_command_is_accepted() {
        check(&wat::parse_str(COMMAND).unwrap()).unwrap();
    }

    #[test]
    fn what_is_not_a_command_is_refused() {
        for wasm in [
            b"\0asm\x0d\0\x01\0".to_vec(),
            b"\0asm\x01\0\0\0".to_vec(),
            b"\0asm\x0d\0\x01\0invalid".to_vec(),
            // `run` of the wrong type.
            wat::parse_str(COMMAND.replace("(result (result))", "(result u32)")).unwrap(),
            // `run` under another name.
            wat::parse_str(COMMAND.replace("wasi:cli/run@0.2.6", "my:own/run@1.0.0")).unwrap(),
        ] {
            assert!(check(&wasm).is_err());
        }
    }

    #[test]
    fn imports_the_runtime_does_not_offer_are_refused() {
        let wasm = wat::parse_str(COMMAND.replacen(
            "(component",
            "(component (import \"untrusted:host/magic\" (instance (export \"call\" (func))))",
            1,
        ))
        .unwrap();
        assert!(format!("{:#}", check(&wasm).unwrap_err()).contains("does not offer"));
    }

    #[test]
    fn checking_never_runs_the_component() {
        let wasm = wat::parse_str(COMMAND.replace(
            "(core module $m",
            "(core module $m (func $start unreachable) (start $start)",
        ))
        .unwrap();
        check(&wasm).unwrap();
    }

    // The runtime's target is x86-64, which a build for another host cannot
    // compile for.
    #[test]
    #[cfg_attr(not(target_arch = "x86_64"), ignore)]
    fn a_command_compiles_the_same_each_time() {
        let wasm = wat::parse_str(COMMAND).unwrap();
        assert_eq!(compile(&wasm).unwrap(), compile(&wasm).unwrap());
    }
}
