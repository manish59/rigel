//! Local fixture servers for Rigel's end-to-end tests. Every server binds
//! `127.0.0.1:0`, runs on its own small runtime thread (so tests may be plain
//! `#[test]` functions, `#[tokio::test]` or gpui tests) and is stopped when its
//! handle is dropped. Nothing here touches the network.

#![allow(clippy::type_complexity, clippy::explicit_counter_loop)]

pub mod fixture;
pub mod grpc;
pub mod http;
pub mod nats;
pub mod proxy;
pub mod resp;
pub mod tls;
pub mod ws;

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::runtime::{Builder, Runtime};

/// A running background server. Dropping it stops the server.
pub struct Serve {
    /// Where the server listens.
    pub addr: SocketAddr,
    rt: Option<Runtime>,
}

impl Serve {
    /// Port the server listens on.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }
    /// `127.0.0.1:port`.
    pub fn hostport(&self) -> String {
        self.addr.to_string()
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

/// Bind a loopback listener and run `f(listener)` on a private runtime.
pub fn spawn_listener<F, Fut>(f: F) -> Serve
where
    F: FnOnce(TcpListener) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let rt = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("rigel-testkit")
        .build()
        .expect("runtime");
    let std_l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    std_l.set_nonblocking(true).expect("nonblocking");
    let addr = std_l.local_addr().expect("addr");
    let _g = rt.enter();
    let listener = TcpListener::from_std(std_l).expect("listener");
    rt.spawn(f(listener));
    Serve { addr, rt: Some(rt) }
}

/// Accept connections forever, running `handle(stream)` for each.
pub fn spawn_accept<F, Fut>(handle: F) -> Serve
where
    F: Fn(tokio::net::TcpStream) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let handle = Arc::new(handle);
    spawn_listener(move |l| async move {
        while let Ok((s, _)) = l.accept().await {
            let h = handle.clone();
            tokio::spawn(async move { h(s).await });
        }
    })
}
