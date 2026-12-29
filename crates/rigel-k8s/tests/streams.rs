//! exec, shell and port-forward against a fake API server that speaks the Kubernetes
//! websocket channels on 127.0.0.1.

mod common;

use common::{pod, session};
use futures_util::{SinkExt as _, StreamExt as _};
use rigel_k8s::{ExecEvent, ExecSession};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

type Socket = WebSocketStream<TcpStream>;

fn frame(channel: u8, data: &[u8]) -> Message {
    let mut bytes = vec![channel];
    bytes.extend_from_slice(data);
    Message::binary(bytes)
}

/// Answer pod reads with a pod, and hand websocket upgrades to `stream`.
async fn serve<F, Fut>(stream: F) -> String
where
    F: Fn(String, Socket) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let stream = std::sync::Arc::new(stream);
    tokio::spawn(async move {
        loop {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let stream = stream.clone();
            tokio::spawn(async move {
                let mut head = vec![0; 8192];
                let head = loop {
                    let n = tcp.peek(&mut head).await.unwrap();
                    let text = String::from_utf8_lossy(&head[..n]).to_ascii_lowercase();
                    if text.contains("\r\n\r\n") {
                        break text;
                    }
                    tokio::task::yield_now().await;
                };
                if head.contains("upgrade: websocket") {
                    let mut uri = String::new();
                    #[allow(clippy::result_large_err)] // the callback's signature is fixed
                    let upgrade = |request: &Request, mut response: Response| {
                        uri = request.uri().to_string();
                        response.headers_mut().insert(
                            "sec-websocket-protocol",
                            "v4.channel.k8s.io".parse().unwrap(),
                        );
                        Ok(response)
                    };
                    let socket = tokio_tungstenite::accept_hdr_async(tcp, upgrade)
                        .await
                        .unwrap();
                    stream(uri, socket).await;
                } else {
                    let mut request = vec![0; head.len()];
                    tcp.read_exact(&mut request).await.unwrap();
                    let body = pod("web-1").to_string();
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    tcp.write_all(reply.as_bytes()).await.unwrap();
                }
            });
        }
    });
    url
}

async fn finish(mut socket: Socket, status: &str) {
    socket.send(frame(3, status.as_bytes())).await.unwrap();
    let _ = socket.close(None).await;
    while socket.next().await.is_some() {}
}

async fn collect(mut process: ExecSession) -> (String, String, Option<i32>) {
    let (mut out, mut err, mut code) = (Vec::new(), Vec::new(), None);
    while let Some(event) = process.next().await {
        match event {
            ExecEvent::Stdout(b) => out.extend(b),
            ExecEvent::Stderr(b) => err.extend(b),
            ExecEvent::Exit(c) => code = Some(c),
            ExecEvent::Failed(e) => panic!("{e}"),
        }
    }
    (
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
        code,
    )
}

#[tokio::test]
async fn exec_streams_output_and_the_exit_code() {
    let url = serve(|uri, mut socket| async move {
        assert!(uri.contains("/pods/web-1/exec?"), "{uri}");
        assert!(uri.contains("container=app"), "{uri}");
        assert!(uri.contains("command=ls&command=%2Fnope"), "{uri}");
        socket.send(frame(1, b"out")).await.unwrap();
        socket.send(frame(2, b"err")).await.unwrap();
        finish(
            socket,
            r#"{"status":"Failure","reason":"NonZeroExitCode",
                "details":{"causes":[{"reason":"ExitCode","message":"3"}]}}"#,
        )
        .await;
    })
    .await;
    let s = session(&url, true, false).await;
    let process = s
        .exec("web-1", None, vec!["ls".into(), "/nope".into()])
        .await
        .unwrap();
    assert_eq!(
        collect(process).await,
        ("out".into(), "err".into(), Some(3))
    );
}

#[tokio::test]
async fn shell_sends_keys_and_sizes() {
    let url = serve(|uri, mut socket| async move {
        assert!(uri.contains("tty=true"), "{uri}");
        assert!(uri.contains("exec+bash"), "{uri}");
        let (mut typed, mut sized) = (false, false);
        while !(typed && sized) {
            let data = socket.next().await.unwrap().unwrap().into_data();
            match data.first() {
                Some(0) => {
                    typed = true;
                    socket.send(frame(1, &data[1..])).await.unwrap();
                }
                Some(4) => {
                    sized = true;
                    let size: serde_json::Value = serde_json::from_slice(&data[1..]).unwrap();
                    assert_eq!(size, serde_json::json!({"Width": 80, "Height": 24}));
                }
                _ => {}
            }
        }
        finish(socket, r#"{"status":"Success"}"#).await;
    })
    .await;
    let s = session(&url, true, false).await;
    let (process, mut handle) = s.shell("web-1", None).await.unwrap();
    handle.resize(80, 24);
    handle.input.write_all(b"hi").await.unwrap();
    assert_eq!(
        collect(process).await,
        ("hi".into(), String::new(), Some(0))
    );
}

#[tokio::test]
async fn port_forward_listens_on_localhost_only_and_copies_both_ways() {
    let url = serve(|uri, mut socket| async move {
        assert!(
            uri.contains("portforward?") && uri.contains("ports=80"),
            "{uri}"
        );
        socket.send(frame(0, &80u16.to_le_bytes())).await.unwrap();
        socket.send(frame(1, &80u16.to_le_bytes())).await.unwrap();
        while let Some(Ok(message)) = socket.next().await {
            let data = message.into_data();
            if data.first() == Some(&0) && data.len() > 1 {
                socket.send(frame(0, b"pong")).await.unwrap();
            }
        }
    })
    .await;
    let s = session(&url, true, false).await;
    let forward = s
        .port_forward("web-1", ":80".parse().unwrap())
        .await
        .unwrap();
    assert!(forward.local_addr().ip().is_loopback());
    let mut client = TcpStream::connect(forward.local_addr()).await.unwrap();
    client.write_all(b"ping").await.unwrap();
    let mut reply = [0; 4];
    client.read_exact(&mut reply).await.unwrap();
    assert_eq!(&reply, b"pong");
}
