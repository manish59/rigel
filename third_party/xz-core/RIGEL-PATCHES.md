# Local patch to xz-core 0.1.0-rc.0

Vendored from crates.io (MIT OR Apache-2.0) and wired in through `[patch.crates-io]` in the
root `Cargo.toml`. It is pulled in only at build time: `rustpython-doc`'s build script (the
Python engine's docstrings) compresses its data with `xz`, which uses this crate. Drop this
copy once upstream ships the fix.

1. `src/common/string_conversion.rs`: the static initializer `run_static_initializers` (it
   fills `lzma12_optmap`) was registered on Windows in `.CRT$XIB`. The MSVC C runtime calls
   the `.CRT$XI*` entries through `_initterm_e` as `int (*)(void)` and aborts start-up when
   one returns non-zero, but this function returns nothing. On x64 the return register
   happened to hold 0; on Windows on ARM64 it did not, so every program linking `xz` exited
   with code 255 before `main`, without a message. `rustpython-doc`'s build script was such a
   program: it wrote nothing, and the build failed with "couldn't find file ...\out\index.rs".
   The initializer is now in `.CRT$XCU`, the table for `void (*)(void)` initializers (called
   through `_initterm`, like C++ static constructors).
