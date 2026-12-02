//! Background work of the gRPC screen: opening the channel, loading the
//! schema and running one call. Everything runs on the shared tokio runtime.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rigel_grpc::tonic::transport::Channel;
use rigel_grpc::{CallOptions, ConnectOptions, Schema};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::AbortHandle;

use super::model::{Item, Plan, pairs_text, status_text};
use crate::exec::runtime;
use crate::panels::protocols::model::{ConnState, Dir, Ev, Line};

/// A connected channel with its schema.
#[derive(Clone)]
pub struct Loaded {
    /// The channel.
    pub channel: Channel,
    /// The schema.
    pub schema: Arc<Schema>,
}

async fn read(p: &Option<PathBuf>) -> Result<Option<Vec<u8>>, String> {
    match p {
        Some(p) => tokio::fs::read(p)
            .await
            .map(Some)
            .map_err(|e| format!("{}: {e}", p.display())),
        None => Ok(None),
    }
}

/// Connect and load the schema (reflection or `.proto` files).
pub async fn load(plan: Plan) -> Result<Loaded, String> {
    let opts = ConnectOptions {
        insecure: plan.insecure,
        plaintext: plan.plaintext,
        ca_pem: read(&plan.ca).await?,
        client_cert_pem: read(&plan.cert).await?,
        client_key_pem: read(&plan.key).await?,
        domain: plan.domain.clone(),
        connect_timeout: Some(Duration::from_secs(10)),
    };
    let channel = rigel_grpc::connect(&plan.addr, &opts)
        .await
        .map_err(|e| e.to_string())?;
    let schema = if plan.protos.is_empty() {
        Schema::from_reflection(&channel)
            .await
            .map_err(|e| e.to_string())?
    } else {
        let (files, inc): (Vec<PathBuf>, Vec<PathBuf>) = (plan.protos, plan.includes);
        tokio::task::spawn_blocking(move || Schema::from_proto_files(&files, &inc))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?
    };
    Ok(Loaded {
        channel,
        schema: Arc::new(schema),
    })
}

/// Run `load` on the runtime.
pub fn spawn_load(plan: Plan) -> tokio::task::JoinHandle<Result<Loaded, String>> {
    runtime().spawn(load(plan))
}

/// Start a call; events arrive on `ev`. Aborting the handle cancels it.
pub fn start_call(
    loaded: Loaded,
    item: Item,
    requests: Vec<Value>,
    metadata: Vec<(String, String)>,
    timeout: Option<Duration>,
    ev: UnboundedSender<Ev>,
) -> AbortHandle {
    runtime()
        .spawn(async move {
            let _ = ev.send(Ev::State(ConnState::Connected));
            let label = item.spec.clone();
            for r in &requests {
                let _ = ev.send(Ev::Line(Line::new(Dir::Sent, label.clone(), r.to_string())));
            }
            let method = match loaded.schema.find_method(&item.spec) {
                Ok(m) => m,
                Err(e) => {
                    let _ = ev.send(Ev::State(ConnState::Failed(e.to_string())));
                    return;
                }
            };
            let opts = CallOptions { metadata, timeout };
            let mut n = 0usize;
            let ev2 = ev.clone();
            let res = rigel_grpc::call_with(
                &loaded.channel,
                &loaded.schema,
                &method,
                requests,
                &opts,
                |v| {
                    n += 1;
                    let _ = ev2.send(Ev::Line(Line::new(
                        Dir::Received,
                        format!("message {n}"),
                        v.to_string(),
                    )));
                },
            )
            .await;
            match res {
                Ok(out) => {
                    if !out.headers.is_empty() {
                        let _ = ev.send(Ev::Line(Line::new(
                            Dir::Info,
                            "headers",
                            pairs_text(&out.headers),
                        )));
                    }
                    if !out.trailers.is_empty() {
                        let _ = ev.send(Ev::Line(Line::new(
                            Dir::Info,
                            "trailers",
                            pairs_text(&out.trailers),
                        )));
                    }
                    let dir = if out.status.is_ok() {
                        Dir::Info
                    } else {
                        Dir::Error
                    };
                    let _ = ev.send(Ev::Line(Line::new(dir, "status", status_text(&out.status))));
                    let _ = ev.send(Ev::State(ConnState::Closed(out.status.code_name.clone())));
                }
                Err(e) => {
                    let _ = ev.send(Ev::State(ConnState::Failed(e.to_string())));
                }
            }
        })
        .abort_handle()
}
