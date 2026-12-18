//! Python engine on RustPython (feature `python`).
//!
//! The interpreter has no OS-facing standard library: no `os`, `socket`,
//! `subprocess` or file `io` module is registered, so `import os` fails and `open`
//! is not defined, by construction. Only the audited pure-computation modules of
//! ADR 0046 (`stdlib.rs`) are registered; the prelude loads them before it closes
//! the import machinery and hands them out by name. The only ways out are the host calls the prelude
//! (`prelude.py`) wraps, which go through the same [`ScriptHost`] as the
//! JavaScript engine. Each run gets a fresh interpreter on its own thread with a
//! wall-clock deadline and a heap cap; a watcher thread enforces both by raising
//! an exception inside the script.

mod alloc;
mod convert;
pub mod stdlib;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rustpython_vm::builtins::{PyBaseExceptionRef, PyDict, PyStrRef};
use rustpython_vm::compiler::Mode;
use rustpython_vm::function::OptionalArg;
use rustpython_vm::scope::Scope;
use rustpython_vm::signal::{UserSignalReceiver, UserSignalSender, user_signal_channel};
use rustpython_vm::{Interpreter, PyObjectRef, PyResult, VirtualMachine};

use crate::{
    HostRef, Limits, ScriptEngine, ScriptError, ScriptInput, ScriptLang, ScriptOutput,
    js::host_call,
};

#[global_allocator]
static ALLOC: alloc::CountingAlloc = alloc::CountingAlloc;

const PRELUDE: &str = include_str!("prelude.py");
/// Name of the user script in tracebacks.
pub const SCRIPT_FILE: &str = "<script>";
/// Extra time the caller waits for a script that ignores the interrupt.
const ABANDON_GRACE: Duration = Duration::from_millis(500);
const STACK_BYTES: usize = 48 * 1024 * 1024;
const RECURSION_LIMIT: usize = 200;

/// Sandboxed Python scripts (`lang = "python"`).
pub struct PythonEngine;

impl ScriptEngine for PythonEngine {
    fn lang(&self) -> ScriptLang {
        ScriptLang::Python
    }

    fn run(
        &self,
        code: &str,
        input: &ScriptInput,
        limits: &Limits,
    ) -> Result<ScriptOutput, ScriptError> {
        self.run_with_host(code, input, limits, None)
    }

    fn run_with_host(
        &self,
        code: &str,
        input: &ScriptInput,
        limits: &Limits,
        host: Option<HostRef>,
    ) -> Result<ScriptOutput, ScriptError> {
        let input_json =
            serde_json::to_string(input).map_err(|e| ScriptError::Internal(e.to_string()))?;
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        let code = code.to_owned();
        let limits = *limits;
        let base = Instant::now();
        let mem_flag = Arc::new(AtomicBool::new(false));
        let (sig_tx, sig_rx) = user_signal_channel();
        let finished = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));

        let worker = {
            let (mem_flag, finished, timed_out) =
                (mem_flag.clone(), finished.clone(), timed_out.clone());
            std::thread::Builder::new()
                .name("rigel-python".into())
                .stack_size(STACK_BYTES)
                .spawn(move || {
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_interpreter(
                            &code,
                            &input_json,
                            &limits,
                            host,
                            base,
                            sig_rx,
                            mem_flag,
                            &finished,
                            &timed_out,
                        )
                    }))
                    .unwrap_or_else(|_| Err("the Python interpreter crashed".to_owned()));
                    finished.store(true, Ordering::Relaxed);
                    let _ = tx.send(res);
                })
                .map_err(|e| ScriptError::Internal(e.to_string()))?
        };
        let watcher = {
            let (finished, timed_out, mem_flag) =
                (finished.clone(), timed_out.clone(), mem_flag.clone());
            let timeout = limits.timeout;
            std::thread::spawn(move || {
                watch(&sig_tx, &finished, &timed_out, &mem_flag, base, timeout)
            })
        };
        let wait = limits.timeout + ABANDON_GRACE;
        let mut abandoned = false;
        let result = match rx.recv_timeout(wait.saturating_sub(base.elapsed())) {
            Ok(r) => {
                let _ = worker.join();
                r
            }
            // The script ignores interrupts; its thread is left behind and keeps
            // being interrupted until it gives in.
            Err(_) => {
                abandoned = true;
                Err(format!(
                    "script timed out after {} ms",
                    limits.timeout.as_millis()
                ))
            }
        };
        // An abandoned script keeps its watcher, which stops when the thread
        // finally exits or after a hard limit.
        if !abandoned {
            finished.store(true, Ordering::Relaxed);
            let _ = watcher.join();
        }
        match result {
            Ok(json) => serde_json::from_str::<ScriptOutput>(&json)
                .map_err(|e| ScriptError::Internal(e.to_string())),
            Err(e) => Ok(ScriptOutput::unchanged(input, e)),
        }
    }
}

fn watch(
    tx: &UserSignalSender,
    finished_arc: &Arc<AtomicBool>,
    timed_out: &AtomicBool,
    mem_flag: &AtomicBool,
    base: Instant,
    timeout: Duration,
) {
    let hard_stop = timeout + Duration::from_secs(30);
    let finished = &**finished_arc;
    while !finished.load(Ordering::Relaxed) && base.elapsed() < hard_stop {
        std::thread::sleep(Duration::from_millis(4));
        let over_time = base.elapsed() >= timeout;
        let over_mem = mem_flag.load(Ordering::Relaxed);
        if !(over_time || over_mem) || finished.load(Ordering::Relaxed) {
            continue;
        }
        if over_time {
            timed_out.store(true, Ordering::Relaxed);
        }
        let done = finished_arc.clone();
        let _ = tx.send(Box::new(move |vm: &VirtualMachine| {
            // Interrupts queued before the script ended must not hit result collection.
            if done.load(Ordering::Relaxed) {
                return Ok(());
            }
            Err(if over_time {
                vm.new_exception_msg(
                    vm.ctx.exceptions.runtime_error.to_owned(),
                    "script timed out".into(),
                )
            } else {
                vm.new_memory_error("script exceeded its memory limit")
            })
        }));
        // Keep raising (a script may catch the exception) without flooding.
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn fmt_exc(vm: &VirtualMachine, exc: &PyBaseExceptionRef) -> String {
    let mut s = String::new();
    let _ = vm.write_exception(&mut s, exc);
    s.trim().to_owned()
}

/// The prelude's bytecode, compiled once per process. Every script runs in a fresh
/// interpreter on its own thread, and compiling the 2,600-line prelude each time cost
/// more than running the script (about 20 ms in a release build, 150 ms in a debug one).
fn prelude_code(vm: &VirtualMachine) -> PyResult<rustpython_vm::bytecode::CodeObject> {
    static CODE: OnceLock<Result<rustpython_vm::bytecode::CodeObject, String>> = OnceLock::new();
    let cached = CODE.get_or_init(|| {
        rustpython_vm::compiler::compile(PRELUDE, Mode::Exec, "<rigel>", vm.compile_opts())
            .map_err(|e| e.to_string())
    });
    match cached {
        Ok(code) => Ok(code.clone()),
        Err(e) => Err(vm.new_runtime_error(format!("cannot compile the prelude: {e}"))),
    }
}

/// Runs the whole script on the current (dedicated) thread; returns the output JSON.
#[allow(clippy::too_many_arguments)]
fn run_interpreter(
    code: &str,
    input_json: &str,
    limits: &Limits,
    host: Option<HostRef>,
    base: Instant,
    sig_rx: UserSignalReceiver,
    mem_flag: Arc<AtomicBool>,
    finished: &AtomicBool,
    timed_out: &AtomicBool,
) -> Result<String, String> {
    let mut settings = rustpython_vm::Settings::default();
    settings.install_signal_handlers = false;
    let interp = stdlib::register(Interpreter::builder(settings))
        .init_hook(move |vm| {
            vm.set_user_signal_channel(sig_rx);
            vm.recursion_limit.set(RECURSION_LIMIT);
        })
        .build();
    // RustPython wraps the process's fds 0, 1 and 2 in file objects that close
    // them when dropped. Keep one reference forever so neither the sandbox
    // scrub nor tearing the interpreter down closes the host's stdio.
    interp.enter(|vm| {
        for name in [
            "stdin",
            "stdout",
            "stderr",
            "__stdin__",
            "__stdout__",
            "__stderr__",
        ] {
            if let Ok(obj) = vm.sys_module.get_attr(name, vm) {
                std::mem::forget(obj);
            }
        }
    });
    // Heap growth is measured from here: the interpreter itself is not charged.
    let _guard = alloc::Guard::new(limits.memory_bytes, mem_flag);
    let sends = Rc::new(Cell::new(0usize));
    let max_sends = limits.max_sends;
    let timeout = limits.timeout;
    interp.enter(|vm| -> Result<String, String> {
        let setup = |vm: &VirtualMachine| -> PyResult<PyObjectRef> {
            let globals = vm.ctx.new_dict();
            let host_fn = vm.new_function(
                "_host",
                move |op: PyStrRef, arg: PyObjectRef, vm: &VirtualMachine| -> PyResult {
                    let arg = convert::to_json(vm, &arg)?;
                    let remaining = timeout.saturating_sub(base.elapsed());
                    let reply = host_call(
                        host.as_deref(),
                        &sends,
                        max_sends,
                        remaining,
                        &op.to_string_lossy(),
                        &arg.to_string(),
                    );
                    let v: serde_json::Value = serde_json::from_str(&reply)
                        .map_err(|e| vm.new_runtime_error(e.to_string()))?;
                    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
                        return Err(vm.new_runtime_error(err.to_owned()));
                    }
                    Ok(convert::from_json(
                        vm,
                        v.get("ok").unwrap_or(&serde_json::Value::Null),
                    ))
                },
            );
            globals.set_item("_host", host_fn.into(), vm)?;
            let loads = vm.new_function("_loads", |s: PyStrRef, vm: &VirtualMachine| -> PyResult {
                let v: serde_json::Value = serde_json::from_str(&s.to_string_lossy())
                    .map_err(|e| vm.new_value_error(format!("invalid JSON: {e}")))?;
                Ok(convert::from_json(vm, &v))
            });
            globals.set_item("_loads", loads.into(), vm)?;
            let dumps = vm.new_function(
                "_dumps",
                |o: PyObjectRef, pretty: OptionalArg<bool>, vm: &VirtualMachine| -> PyResult {
                    let v = convert::to_json(vm, &o)?;
                    let s = if pretty.unwrap_or(false) {
                        serde_json::to_string_pretty(&v)
                    } else {
                        serde_json::to_string(&v)
                    };
                    let s = s.map_err(|e| vm.new_value_error(e.to_string()))?;
                    Ok(vm.ctx.new_str(s).into())
                },
            );
            globals.set_item("_dumps", dumps.into(), vm)?;
            let now = vm.new_function("_now_ms", |vm: &VirtualMachine| -> PyResult {
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                Ok(vm.ctx.new_int(ms).into())
            });
            globals.set_item("_now_ms", now.into(), vm)?;
            globals.set_item("_input_json", vm.ctx.new_str(input_json).into(), vm)?;
            globals.set_item("_source", vm.ctx.new_str(code).into(), vm)?;
            let names = |list: &[&str]| -> PyObjectRef {
                vm.ctx
                    .new_tuple(list.iter().map(|n| vm.ctx.new_str(*n).into()).collect())
                    .into()
            };
            globals.set_item("_std_time", stdlib::time_stand_in(vm)?, vm)?;
            globals.set_item("_std_names", names(stdlib::ALLOWED), vm)?;
            globals.set_item("_std_internal", names(&stdlib::internal()), vm)?;
            let scope = Scope::with_builtins(None, globals.clone(), vm);
            let prelude = vm.ctx.new_code(prelude_code(vm)?);
            vm.run_code_obj(prelude, scope)?;
            globals.get_item("_exports", vm)
        };
        let exports =
            setup(vm).map_err(|e| format!("python prelude failed: {}", fmt_exc(vm, &e)))?;
        let get = |name: &str| -> Result<PyObjectRef, String> {
            exports
                .get_item(name, vm)
                .map_err(|e| format!("prelude export {name}: {}", fmt_exc(vm, &e)))
        };
        let user_globals = get("user_globals")?
            .downcast::<PyDict>()
            .map_err(|_| "user globals is not a dict".to_string())?;
        let finish = get("finish")?;
        let describe = get("describe_uncaught")?;
        let user_scope = Scope::with_builtins(None, user_globals, vm);

        let outcome = match vm.compile(code, Mode::Exec, SCRIPT_FILE.to_owned()) {
            Ok(obj) => vm.run_code_obj(obj, user_scope),
            Err(e) => Err(e.into_pyexception(vm, Some(code))),
        };
        // Stop interrupting before results are collected.
        finished.store(true, Ordering::Relaxed);
        let mut error = None;
        if let Err(exc) = outcome {
            error = Some(
                describe
                    .call((exc.clone(),), vm)
                    .ok()
                    .and_then(|o| o.str(vm).ok().map(|s| s.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| fmt_exc(vm, &exc)),
            );
        }
        if timed_out.load(Ordering::Relaxed) {
            error = Some(format!(
                "script timed out after {} ms",
                limits.timeout.as_millis()
            ));
        }
        let out = finish
            .call((error,), vm)
            .map_err(|e| format!("python finish failed: {}", fmt_exc(vm, &e)))?;
        let s = out.str(vm).map_err(|e| fmt_exc(vm, &e))?;
        Ok(s.to_string_lossy().into_owned())
    })
}
