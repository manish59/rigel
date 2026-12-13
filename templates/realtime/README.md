# Realtime

Streams and long-lived connections, tested like any request: Rigel connects, sends the saved
messages, collects what comes back for a few seconds, and the test script reads it from
`rigel.response.messages`.

| Request | Shows | Needs |
|---|---|---|
| `01 Server-Sent Events` | collect events, check each one's JSON | nothing: runs on the mock |
| `02 WebSocket` | send a JSON message, check the reply | your WebSocket server |
| `03 gRPC: health check` | a unary call with a bundled `.proto` | your gRPC server |

## Run it

```sh
rigel mock --from api.yaml --port 4010     # terminal 1: serves the SSE stream
rigel run .                                # terminal 2
```

`01` passes offline. `02` and `03` fail at once with `connect your WebSocket server` /
`connect your gRPC server` until you set `ws_url` and `grpc_target` (in
`environments/my-app.toml`, then `rigel run . -e my-app`).

## Make it yours

- WebSocket: change the messages (text, JSON, base64 or hex), add handshake headers, or use
  `kind = "socketio"` / `"graphql-ws"` for Socket.IO and GraphQL subscriptions (same
  `[websocket]` section). `expect_messages` stops collecting early; `collect_secs` bounds
  the wait.
- gRPC: put your `.proto` files in `protos/` and set `service`, `method` and `message`; or
  remove `proto` and set `reflection = true`. Metadata goes in `[[grpc.metadata]]`.
- In the desktop app each of these opens in its own tab, with a live message log.
