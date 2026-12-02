# 0003. Scripting: QuickJS with a Postman-compatible `pm.*` API

- **Status:** accepted (2026-12-02)
- **Sources:** `ARCHITECTURE.md` ("Scripting"), `crates/rigel-script/src/{lib.rs,js.rs}`,
  `docs/tasks/perf-script-runtime.md`

## Context

Postman compatibility means running existing `pm.*` pre-request and test scripts unchanged.
Scripts come from collections, and collections may come from untrusted repositories, so
scripts must be sandboxed. The options were:
- V8 or `deno_core`: a fast JIT, but tens of MB and a large attack surface;
- Boa: pure Rust, but less complete at the time;
- QuickJS: small, embeddable, with modern ECMAScript support.

## Decision

Embed **QuickJS through `rquickjs`**. Every engine implements a language-neutral JSON
contract (`ScriptInput` in, `ScriptOutput` out). The `pm.*` API, Chai-style `pm.expect` and
the legacy `postman.*`/`tests[]` API are a JavaScript prelude on top of that contract.

Each script runs with:
- a memory cap (64 MB) and a timeout (5 s, enforced by an interrupt handler);
- no file, process or network access;
- a bounded number of host sends (`pm.sendRequest`, default 20; `Limits` in `lib.rs`);
- `require()` that resolves only bundled libraries.

Python comes later, through CPython on WASI or `rustpython`, behind the same contract.

## Consequences

- The binary stays small and a runtime starts in under 1 ms (`ARCHITECTURE.md`). There is no
  JIT, so CPU-heavy scripts run slower than in Postman's Node sandbox.
- The host boundary is the security boundary: `ScriptHost::send`,
  `pm.mail/webhook/sms.waitFor`, and the future `pm.db`. It must enforce limits and call the
  engine's `SendGuard` policy hook.
- Bundled `require` libraries add binary size (cheerio alone is about 159 KB, per the
  handoff).
- Fidelity gaps remain: `script.expect` is partial (a Chai BDD subset), and so is
  `script.visualizer`.
