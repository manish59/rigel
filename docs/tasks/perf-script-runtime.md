# Task: make scripts ~10× cheaper (reuse QuickJS runtime, precompile prelude)

## Problem (measured)
1,000 requests to localhost take **0.16 s** without scripts and **2.08 s** with
one tiny test script each. That is ~1.9 ms per script, almost all of it spent
creating a QuickJS runtime and context and parsing `prelude.js` on every run.
The budget is 1,000 scripted requests in < 2 s, and our target is ≤ 0.6 s.

## You own
- `crates/rigel-script/src/js.rs`
- `crates/rigel-script/src/prelude.js` (only if needed for the change below)
- New tests or benches under `crates/rigel-script/` (e.g. `tests/perf.rs`, `benches/`)

Do not edit any other file. Keep `ScriptEngine`, `ScriptInput`,
`ScriptOutput` and `Limits` unchanged. No new dependencies except
dev-dependencies for benchmarking, which you may add to `crates/rigel-script/Cargo.toml`.

## Requirements
1. **Reuse** an expensive part across runs. One option is a thread-local
   QuickJS `Runtime` (scripts run on tokio's blocking pool, so threads are
   reused), with a **fresh `Context` per run** so globals never leak between
   scripts. Another is precompiling the prelude to bytecode once per runtime
   or process, so it isn't re-parsed. Pick what measures fastest and stays
   safe, and explain your choice.
2. **Isolation must hold:** a global set in one run (`globalThis.x = 1`,
   modifying `Array.prototype`, etc.) is invisible to the next run.
3. **Limits must hold per run:** the memory limit (watch out for memory
   accumulating in a shared runtime; run GC between runs if needed, and the
   limit applies per run) and the timeout (reset the deadline per run; an
   interrupted run must not poison the next).
4. A runaway script (timeout or OOM) must leave the engine usable. If a
   shared runtime is left in a bad state, discard and recreate it.
5. All existing tests in `crates/rigel-script` pass unchanged.

## Required tests
- Isolation: a global set in run A is absent in run B, on the same thread.
- After a timeout run, the next run on the same thread succeeds and its timeout still works.
- After an OOM run, the next run succeeds.
- A micro-benchmark (`#[ignore]` test or bench) that runs a typical test
  script 2,000 times and prints the per-run time. Report the before/after
  numbers. Measure "before" with `git stash` or on the base commit.

## Done when
The quality gates in `/CLAUDE.md` pass. Report the per-script time before and
after, the approach you chose, and any trade-offs.
