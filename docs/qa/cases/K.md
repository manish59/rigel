# QA cases K — WebSocket, SSE, Socket.IO, GraphQL, gRPC, SOAP

Tests live in `apps/rigel-desktop/src/e2e_tests/qa_protocols.rs` and drive the standalone
Realtime and gRPC views. Every server is in-process on loopback (from `rigel-testkit`), so these
tests always run.

Screenshots will go in `docs/qa/screenshots/K/` (pending the `--qa` harness).

| ID | Preconditions | Steps | Expected | Screenshots |
|---|---|---|---|---|
| K1.1–K1.5 | WebSocket echo server | Pick WebSocket, type the URL and an auth header, click Connect; send text; switch to JSON and send; save the message and load it back from the list; click Disconnect | Connected with the header; echoes appear in the log; the saved message reloads; the connection closes | `K1.1-connect`, `K1.2-echo`, `K1.4-saved` |
| K1.6 | Closed port | Click Connect | Fails with a reason | `K1.6-refused` |
| K1.7 | — | Type a header line without `:`, click Connect | Refused before connecting | `K1.7-bad-header` |
| K2.1 | SSE server | Pick SSE, click Connect | Events appear in the log | `K2.1-sse` |
| K2.2 | SSE endpoint that answers 500 | Click Connect | Fails with the status | `K2.2-sse-500` |
| K2.3 | Socket.IO server | Click Connect; emit an event | A welcome event arrives; the emitted event is echoed back | `K2.3-socketio` |
| K3.1 | graphql-ws server | Subscribe with variables | The `next` messages arrive, then `complete` | `K3.1-subscription` |
| K3.2 | The server rejects the subscription | Subscribe | The server's error is shown | `K3.2-error` |
| K3.3 | GraphQL HTTP endpoint | Introspect the schema; use autocomplete in the query editor | Manual | `K3.3-introspection` |
| K4.1–K4.2 | gRPC server with reflection | Type the address, click Load (reflection), pick a method, click Call | Methods are listed; the unary call answers | `K4.1-methods`, `K4.2-call` |
| K4.3–K4.4 | `.proto` files | Pick the Proto files source, click Load; call a method that returns an error | Methods load from the files; the error status and its text are shown | `K4.4-status` |
| K5.1 | SOAP / WSDL | Import a WSDL and send an envelope | Manual. Covered by `rigel-script/tests/soap.rs` and `rigel-import/tests/spec_imports.rs` | `K5.1-soap` |
