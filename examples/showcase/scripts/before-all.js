// Run-level hook: `rigel run --before-all scripts/before-all.js`.
// Runs once, before the collection setup and the first request.
rigel.sendRequest({
  method: "POST",
  url: rigel.environment.get("base") + "/events",
  header: { "Content-Type": "application/json" },
  body: { mode: "raw", raw: JSON.stringify({ event: "before-all", run: rigel.run.id }) },
});
