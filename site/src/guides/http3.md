# HTTP/3

HTTP/3 runs over QUIC, which uses UDP. Rigel can send a request over it.

## In the app

Set the request's **HTTP version** (in the request's Settings) to one of:

- **HTTP/3**: force QUIC. There is no fallback to TCP. If UDP is blocked or the server does not
  speak h3, you get a plain error.
- **Auto**: Rigel upgrades to HTTP/3 for servers that announce it with `Alt-Svc`, only when the
  request uses no proxy, and falls back to TCP if QUIC fails.

## In the CLI

```sh
rigel run . --http3
```

## Good to know

- HTTP/3 needs UDP to reach the server. Some corporate networks block it; use the default version
  there.
- A request that uses a proxy does not use HTTP/3 in Auto mode.
