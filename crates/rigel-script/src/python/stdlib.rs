//! The pure-computation standard modules scripts may import (ADR 0046).
//!
//! Native modules come from `rustpython-stdlib`, filtered to [`NATIVE`]; pure-Python ones are
//! frozen into the binary by `build.rs`. The prelude imports [`ALLOWED`] at startup, while the
//! import machinery is still open, then closes it and hands the module objects out by name.
//! Everything else in either crate stays unregistered, so no script can load it.

use rustpython_vm::builtins::PyModuleDef;
use rustpython_vm::frozen::{FrozenCodeObject, FrozenModule};
use rustpython_vm::function::FuncArgs;
use rustpython_vm::{Context, InterpreterBuilder, PyObjectRef, PyResult, VirtualMachine};

/// Standard modules a script may `import`, in the order the prelude loads them (the list lives
/// in `rigel-model` so `rigel validate` checks scripts against the same one).
pub const ALLOWED: &[&str] = rigel_model::PYTHON_STD_MODULES;

/// Native (`rustpython-stdlib`) modules registered with the interpreter: the allowed ones and
/// the accelerators the allowed pure-Python modules import. Audited: none reaches the OS.
const NATIVE: &[&str] = &[
    "math",
    "binascii",
    "unicodedata",
    "_hashlib",
    "_md5",
    "_sha1",
    "_sha256",
    "_sha512",
    "_sha3",
    "_blake2",
    "_csv",
    "_datetime",
    "_statistics",
    "_bisect",
    "_heapq",
    "_struct",
    "_contextvars",
];

/// Modules built into RustPython itself that the allowed modules keep references to. Audited:
/// they compute only (`_sre` is the regex engine, `_collections` the deque, ...).
const VM_INTERNAL: &[&str] = &[
    "_sre",
    "_collections",
    "_functools",
    "itertools",
    "_operator",
    "_string",
    "_abc",
    "_types",
    "_weakref",
    "copyreg",
    "builtins",
    // `collections` registers `_collections_abc` under this name too.
    "collections.abc",
];

/// Loaded modules whose globals may stay as they are and that stay in `sys.modules` after the
/// prelude closes the import machinery: the frozen and native ones above and [`VM_INTERNAL`],
/// minus `io` (its module has `open`; scripts get a stand-in with only `StringIO`/`BytesIO`).
pub fn internal() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = frozen().into_iter().map(|(n, _, _)| n).collect();
    names.extend_from_slice(NATIVE);
    names.extend_from_slice(VM_INTERNAL);
    names.retain(|n| *n != "io");
    names
}

/// `(module, package, bytecode)` for every frozen pure-Python module (see `build.rs`).
fn frozen() -> Vec<(&'static str, bool, FrozenCodeObject<&'static [u8]>)> {
    include!(concat!(env!("OUT_DIR"), "/frozen_stdlib.rs"))
}

/// Registers the audited native and frozen modules with an interpreter being built.
pub fn register(builder: InterpreterBuilder) -> InterpreterBuilder {
    let defs = native_defs(&builder.ctx);
    builder.add_native_modules(&defs).add_frozen_modules(
        frozen()
            .into_iter()
            .map(|(name, package, code)| (name, FrozenModule { code, package })),
    )
}

fn native_defs(ctx: &Context) -> Vec<&'static PyModuleDef> {
    rustpython_stdlib::stdlib_module_defs(ctx)
        .into_iter()
        .filter(|d| NATIVE.contains(&d.name.as_str()))
        .collect()
}

/// The `time` that `_datetime` sees (`strftime`, `localtime`, `today()`): a dict of clock reads
/// and formatting, without `sleep`. The real functions are wrapped in host functions, because a
/// native module function's `__self__` is its module and would hand a script `time.sleep`.
pub fn time_stand_in(vm: &VirtualMachine) -> PyResult<PyObjectRef> {
    let time = vm.import("time", 0)?;
    let dict = vm.ctx.new_dict();
    dict.set_item("struct_time", time.get_attr("struct_time", vm)?, vm)?;
    for name in ["strftime", "time", "localtime", "gmtime"] {
        let real = time.get_attr(name, vm)?;
        let wrapper = vm.new_function(name, move |args: FuncArgs, vm: &VirtualMachine| {
            real.call(args, vm)
        });
        dict.set_item(name, wrapper.into(), vm)?;
    }
    Ok(dict.into())
}
