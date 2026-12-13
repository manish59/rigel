// Run-level hook: `rigel run --after-all scripts/after-all.js`.
// Runs once at the very end, even when requests failed.
rigel.sendRequest({
  method: "POST",
  url: rigel.environment.get("base") + "/events",
  header: { "Content-Type": "application/json" },
  body: { mode: "raw", raw: JSON.stringify({ event: "after-all", run: rigel.run.id }) },
});
