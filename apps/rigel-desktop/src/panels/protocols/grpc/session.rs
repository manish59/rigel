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
    // The policy's host and address rules on the address `connect` dials (RIGEL-AUDIT-095).
    let url = if plan.addr.starts_with("http://") || plan.addr.starts_with("https://") {
        plan.addr.clone()
    } else if plan.plaintext {
        format!("http://{}", plan.addr)
    } else {
        format!("https://{}", plan.addr)
    };
    crate::panels::safety::connect::check_url("grpc", &url, !plan.insecure).await?;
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

#[cfg(test)]
mod policy_tests {
    use super::*;
    use crate::panels::safety::connect::tests::{DENY_LOCAL_CIDRS, address_rules};

    async fn load_addr(addr: &str) -> Result<Loaded, String> {
        let form = super::super::model::Form {
            addr: addr.into(),
            ..Default::default()
        };
        tokio::time::timeout(Duration::from_secs(30), load(form.plan().unwrap()))
            .await
            .expect("load ended")
    }

    /// RIGEL-AUDIT-095: the gRPC window asks the policy's host rules before it opens the
    /// channel, for every address form. Port 1 on this machine: nothing outside it is dialed.
    #[tokio::test(flavor = "multi_thread")]
    async fn grpc_channels_follow_the_host_rules() {
        let _ws = address_rules("deny_hosts = [\"127.0.0.1\"]\n");
        for addr in ["127.0.0.1:1", "http://127.0.0.1:1", "https://127.0.0.1:1"] {
            let e = match load_addr(addr).await {
                Err(e) => e,
                Ok(_) => panic!("{addr}: connected"),
            };
            assert!(
                e.contains("refused by policy") && e.contains("127.0.0.1:1"),
                "{addr}: {e}"
            );
        }
    }

    /// RIGEL-AUDIT-098: TLS without certificate checks is refused by `forbid_insecure_tls`
    /// before the channel opens; verified TLS is not refused by that rule.
    #[tokio::test(flavor = "multi_thread")]
    async fn insecure_grpc_channels_follow_forbid_insecure_tls() {
        use super::super::model::{Form, Security};
        let _ws = address_rules("forbid_insecure_tls = true\n");
        let load_with = |security| {
            let form = Form {
                addr: "127.0.0.1:1".into(),
                security,
                ..Default::default()
            };
            tokio::time::timeout(Duration::from_secs(30), load(form.plan().unwrap()))
        };
        let e = match load_with(Security::TlsInsecure).await.expect("load ended") {
            Err(e) => e,
            Ok(_) => panic!("connected"),
        };
        assert!(
            e.contains("refused by policy") && e.contains("verify_tls = false"),
            "{e}"
        );
        if let Err(e) = load_with(Security::Tls).await.expect("load ended") {
            assert!(!e.contains("refused by policy"), "verified TLS: {e}");
        }
    }

    /// RIGEL-AUDIT-095: the address rules judge the address dialed (no `[hosts]` aliases
    /// apply here): `localhost` passes a `deny_cidrs` rule by name but resolves to loopback.
    #[tokio::test(flavor = "multi_thread")]
    async fn grpc_channels_follow_the_address_rules() {
        let _ws = address_rules(DENY_LOCAL_CIDRS);
        for addr in ["localhost:1", "http://localhost:1"] {
            let e = match load_addr(addr).await {
                Err(e) => e,
                Ok(_) => panic!("{addr}: connected"),
            };
            assert!(e.contains("refused by policy"), "{addr}: {e}");
        }
    }

    /// No policy: nothing is refused, the channel dials as before (and fails to connect).
    #[tokio::test(flavor = "multi_thread")]
    async fn grpc_channels_without_a_policy_are_unchanged() {
        let d = tempfile::tempdir().unwrap();
        crate::panels::safety::connect::TEST_ACTIVE
            .with(|t| *t.borrow_mut() = Some((d.path().to_owned(), true)));
        if let Err(e) = load_addr("127.0.0.1:1").await {
            assert!(!e.contains("policy"), "{e}");
        }
    }
}
