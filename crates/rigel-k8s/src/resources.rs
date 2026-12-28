//! Listing, describing and changing cluster resources. Every string in these results has been
//! cleaned of terminal control sequences. Secret objects are never read.

use std::collections::BTreeMap;
use std::fmt::Debug;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{
    Container, ContainerState, ContainerStatus, Event, Namespace, Pod, Service,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::Timestamp;
use kube::api::{Api, DeleteParams, ListParams, Patch, PatchParams};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{Error, Result};
use crate::sanitize::{clean, clean_message};
use crate::session::Session;

/// Most items a listing returns; more sets [`Listing::truncated`].
pub const MAX_ITEMS: usize = 5000;
const PAGE: u32 = 500;

/// Where to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The session's namespace.
    Namespace,
    /// Every namespace.
    All,
}

/// A bounded list.
#[derive(Debug, Clone, Serialize)]
pub struct Listing<T> {
    /// The rows.
    pub items: Vec<T>,
    /// There were more than [`MAX_ITEMS`].
    pub truncated: bool,
}

/// A namespace.
#[derive(Debug, Clone, Serialize)]
pub struct NamespaceRow {
    /// Name.
    pub name: String,
    /// `Active` or `Terminating`.
    pub status: String,
    /// Seconds since creation.
    pub age_seconds: Option<i64>,
    /// The session's namespace.
    pub current: bool,
}

/// A pod, as `kubectl get pods -o wide` shows it.
#[derive(Debug, Clone, Serialize)]
pub struct PodRow {
    /// Namespace.
    pub namespace: String,
    /// Name.
    pub name: String,
    /// Ready containers.
    pub ready: usize,
    /// Containers.
    pub containers: usize,
    /// `Running`, `CrashLoopBackOff`, `Terminating`, ...
    pub status: String,
    /// Restarts over all containers.
    pub restarts: i64,
    /// Seconds since creation.
    pub age_seconds: Option<i64>,
    /// Node it runs on.
    pub node: Option<String>,
}

/// A deployment.
#[derive(Debug, Clone, Serialize)]
pub struct DeploymentRow {
    /// Namespace.
    pub namespace: String,
    /// Name.
    pub name: String,
    /// Ready replicas.
    pub ready: i32,
    /// Wanted replicas.
    pub desired: i32,
    /// Replicas of the current template.
    pub up_to_date: i32,
    /// Available replicas.
    pub available: i32,
    /// Seconds since creation.
    pub age_seconds: Option<i64>,
    /// Container images.
    pub images: Vec<String>,
}

/// A service.
#[derive(Debug, Clone, Serialize)]
pub struct ServiceRow {
    /// Namespace.
    pub namespace: String,
    /// Name.
    pub name: String,
    /// `ClusterIP`, `NodePort`, `LoadBalancer`, ...
    pub kind: String,
    /// Cluster IP.
    pub cluster_ip: Option<String>,
    /// External addresses.
    pub external: Vec<String>,
    /// `port[:nodePort]/protocol`.
    pub ports: Vec<String>,
    /// Seconds since creation.
    pub age_seconds: Option<i64>,
}

/// An event.
#[derive(Debug, Clone, Serialize)]
pub struct EventRow {
    /// Namespace.
    pub namespace: String,
    /// Seconds since it was last seen.
    pub last_seen_seconds: Option<i64>,
    /// `Normal` or `Warning`.
    pub kind: String,
    /// Reason.
    pub reason: String,
    /// `Kind/name` it is about.
    pub object: String,
    /// Times seen.
    pub count: i32,
    /// Message.
    pub message: String,
}

/// One container of a described pod. Literal environment values and command lines are left
/// out: they often hold credentials.
#[derive(Debug, Clone, Serialize)]
pub struct ContainerDetail {
    /// Name.
    pub name: String,
    /// Image.
    pub image: String,
    /// An init container.
    pub init: bool,
    /// `Running`, `Waiting: reason`, `Terminated: reason (exit n)`.
    pub state: String,
    /// Ready.
    pub ready: bool,
    /// Restarts.
    pub restarts: i32,
    /// `port/protocol`.
    pub ports: Vec<String>,
    /// Variable names and where their values come from (never the values).
    pub env: Vec<String>,
    /// Resource requests.
    pub requests: Vec<String>,
    /// Resource limits.
    pub limits: Vec<String>,
}

/// A described pod.
#[derive(Debug, Clone, Serialize)]
pub struct PodDetail {
    /// The list row.
    #[serde(flatten)]
    pub pod: PodRow,
    /// Pod IP.
    pub ip: Option<String>,
    /// Service account.
    pub service_account: Option<String>,
    /// `Kind/name` that owns it.
    pub owner: Option<String>,
    /// Labels.
    pub labels: BTreeMap<String, String>,
    /// Annotations (the last applied configuration is left out).
    pub annotations: BTreeMap<String, String>,
    /// `Type=Status` with the reason when false.
    pub conditions: Vec<String>,
    /// Containers.
    pub details: Vec<ContainerDetail>,
    /// `name: source`.
    pub volumes: Vec<String>,
    /// Events about this pod.
    pub events: Vec<EventRow>,
    /// Why the events could not be read.
    pub events_error: Option<String>,
}

/// Names go into request paths: allow only what Kubernetes allows.
pub(crate) fn check_resource_name(what: &str, name: &str) -> Result<()> {
    let edge = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let ok = name.len() <= 253
        && name.starts_with(edge)
        && name.ends_with(edge)
        && name.chars().all(|c| edge(c) || c == '-' || c == '.');
    if ok {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "not a valid {what} name: {:?}",
            clean_message(name, 80)
        )))
    }
}

/// `45s`, `12m`, `5h`, `3d`, as kubectl rounds them.
pub fn format_age(seconds: Option<i64>) -> String {
    match seconds {
        None => "-".into(),
        Some(s) => match s.max(0) {
            s @ 0..120 => format!("{s}s"),
            s @ 120..7200 => format!("{}m", s / 60),
            s @ 7200..172_800 => format!("{}h", s / 3600),
            s => format!("{}d", s / 86_400),
        },
    }
}

fn age(t: Option<&Time>) -> Option<i64> {
    t.map(|t| Timestamp::now().as_second() - t.0.as_second())
}

fn text(s: Option<&String>) -> Option<String> {
    s.map(|s| clean(s))
}

fn state_text(state: Option<&ContainerState>) -> String {
    let Some(s) = state else {
        return "Unknown".into();
    };
    if s.running.is_some() {
        "Running".into()
    } else if let Some(t) = &s.terminated {
        format!(
            "Terminated: {} (exit {})",
            clean(t.reason.as_deref().unwrap_or("-")),
            t.exit_code
        )
    } else if let Some(w) = &s.waiting {
        format!("Waiting: {}", clean(w.reason.as_deref().unwrap_or("-")))
    } else {
        "Unknown".into()
    }
}

/// The status column of `kubectl get pods`.
fn pod_status(pod: &Pod) -> String {
    let status = pod.status.as_ref();
    let spec = pod.spec.as_ref();
    let mut reason = status
        .and_then(|s| s.reason.clone().or_else(|| s.phase.clone()))
        .unwrap_or_else(|| "Unknown".into());
    let empty = Vec::new();
    let init = status
        .and_then(|s| s.init_container_statuses.as_ref())
        .unwrap_or(&empty);
    let init_specs: &[Container] = spec
        .and_then(|s| s.init_containers.as_deref())
        .unwrap_or_default();
    let mut initializing = false;
    for (i, c) in init.iter().enumerate() {
        let sidecar = init_specs
            .iter()
            .any(|s| s.name == c.name && s.restart_policy.as_deref() == Some("Always"));
        if sidecar && c.started == Some(true) {
            continue;
        }
        let state = c.state.as_ref();
        if let Some(t) = state.and_then(|s| s.terminated.as_ref()) {
            if t.exit_code == 0 {
                continue;
            }
            let why = t
                .reason
                .clone()
                .unwrap_or_else(|| format!("ExitCode:{}", t.exit_code));
            reason = format!("Init:{why}");
        } else if let Some(why) = state
            .and_then(|s| s.waiting.as_ref())
            .and_then(|w| w.reason.as_deref())
            .filter(|r| *r != "PodInitializing")
        {
            reason = format!("Init:{why}");
        } else {
            reason = format!("Init:{i}/{}", init_specs.len());
        }
        initializing = true;
        break;
    }
    if !initializing {
        for c in status
            .and_then(|s| s.container_statuses.as_ref())
            .unwrap_or(&empty)
            .iter()
            .rev()
        {
            let state = c.state.as_ref();
            if let Some(why) = state
                .and_then(|s| s.waiting.as_ref())
                .and_then(|w| w.reason.clone())
            {
                reason = why;
            } else if let Some(t) = state.and_then(|s| s.terminated.as_ref()) {
                reason = t
                    .reason
                    .clone()
                    .unwrap_or_else(|| format!("ExitCode:{}", t.exit_code));
            }
        }
    }
    if pod.metadata.deletion_timestamp.is_some() {
        reason = "Terminating".into();
    }
    clean(&reason)
}

fn statuses(pod: &Pod) -> impl Iterator<Item = &ContainerStatus> {
    let s = pod.status.as_ref();
    s.and_then(|s| s.init_container_statuses.as_ref())
        .into_iter()
        .chain(s.and_then(|s| s.container_statuses.as_ref()))
        .flatten()
}

pub(crate) fn pod_row(pod: &Pod) -> PodRow {
    let m = &pod.metadata;
    let spec = pod.spec.as_ref();
    PodRow {
        namespace: text(m.namespace.as_ref()).unwrap_or_default(),
        name: text(m.name.as_ref()).unwrap_or_default(),
        ready: pod
            .status
            .as_ref()
            .and_then(|s| s.container_statuses.as_ref())
            .map_or(0, |c| c.iter().filter(|c| c.ready).count()),
        containers: spec.map_or(0, |s| s.containers.len()),
        status: pod_status(pod),
        restarts: statuses(pod).map(|c| i64::from(c.restart_count)).sum(),
        age_seconds: age(m.creation_timestamp.as_ref()),
        node: spec.and_then(|s| text(s.node_name.as_ref())),
    }
}

fn event_row(e: &Event) -> EventRow {
    let seen = e
        .series
        .as_ref()
        .and_then(|s| s.last_observed_time.as_ref())
        .map(|t| t.0)
        .or_else(|| e.last_timestamp.as_ref().map(|t| t.0))
        .or_else(|| e.event_time.as_ref().map(|t| t.0))
        .or_else(|| e.metadata.creation_timestamp.as_ref().map(|t| t.0));
    let o = &e.involved_object;
    EventRow {
        namespace: text(e.metadata.namespace.as_ref()).unwrap_or_default(),
        last_seen_seconds: seen.map(|t| Timestamp::now().as_second() - t.as_second()),
        kind: text(e.type_.as_ref()).unwrap_or_default(),
        reason: text(e.reason.as_ref()).unwrap_or_default(),
        object: clean(&format!(
            "{}/{}",
            o.kind.as_deref().unwrap_or("?"),
            o.name.as_deref().unwrap_or("?")
        )),
        count: e
            .series
            .as_ref()
            .and_then(|s| s.count)
            .or(e.count)
            .unwrap_or(1),
        message: clean_message(e.message.as_deref().unwrap_or_default(), 2000),
    }
}

fn env_names(c: &Container) -> Vec<String> {
    let mut out: Vec<String> = c
        .env
        .iter()
        .flatten()
        .map(|e| {
            let from = match &e.value_from {
                None => "set in the pod spec (hidden)".to_owned(),
                Some(v) => {
                    if let Some(s) = &v.secret_key_ref {
                        format!("secret {} key {} (hidden)", s.name, s.key)
                    } else if let Some(m) = &v.config_map_key_ref {
                        format!("configmap {} key {}", m.name, m.key)
                    } else if let Some(f) = &v.field_ref {
                        format!("field {}", f.field_path)
                    } else {
                        "another source".to_owned()
                    }
                }
            };
            clean(&format!("{}: {from}", e.name))
        })
        .collect();
    for f in c.env_from.iter().flatten() {
        if let Some(s) = &f.secret_ref {
            out.push(clean(&format!("all keys of secret {} (hidden)", s.name)));
        }
        if let Some(m) = &f.config_map_ref {
            out.push(clean(&format!("all keys of configmap {}", m.name)));
        }
    }
    out
}

fn container_detail(
    c: &Container,
    init: bool,
    status: Option<&ContainerStatus>,
) -> ContainerDetail {
    let quantities =
        |m: Option<&BTreeMap<String, k8s_openapi::apimachinery::pkg::api::resource::Quantity>>| {
            m.into_iter()
                .flatten()
                .map(|(k, v)| clean(&format!("{k}={}", v.0)))
                .collect()
        };
    let r = c.resources.as_ref();
    ContainerDetail {
        name: clean(&c.name),
        image: clean(c.image.as_deref().unwrap_or_default()),
        init,
        state: state_text(status.and_then(|s| s.state.as_ref())),
        ready: status.is_some_and(|s| s.ready),
        restarts: status.map_or(0, |s| s.restart_count),
        ports: c
            .ports
            .iter()
            .flatten()
            .map(|p| {
                clean(&format!(
                    "{}/{}",
                    p.container_port,
                    p.protocol.as_deref().unwrap_or("TCP")
                ))
            })
            .collect(),
        env: env_names(c),
        requests: quantities(r.and_then(|r| r.requests.as_ref())),
        limits: quantities(r.and_then(|r| r.limits.as_ref())),
    }
}

fn map(m: Option<&BTreeMap<String, String>>) -> BTreeMap<String, String> {
    m.into_iter()
        .flatten()
        .filter(|(k, _)| *k != "kubectl.kubernetes.io/last-applied-configuration")
        .map(|(k, v)| (clean(k), clean_message(v, 500)))
        .collect()
}

fn pod_detail(pod: &Pod) -> PodDetail {
    let spec = pod.spec.clone().unwrap_or_default();
    let status = pod.status.clone().unwrap_or_default();
    let find = |name: &str| statuses(pod).find(|s| s.name == name);
    let details = spec
        .init_containers
        .iter()
        .flatten()
        .map(|c| container_detail(c, true, find(&c.name)))
        .chain(
            spec.containers
                .iter()
                .map(|c| container_detail(c, false, find(&c.name))),
        )
        .collect();
    let volumes = spec
        .volumes
        .iter()
        .flatten()
        .map(|v| {
            let source = if let Some(s) = &v.secret {
                format!("secret {}", s.secret_name.as_deref().unwrap_or("?"))
            } else if let Some(c) = &v.config_map {
                format!("configmap {}", c.name)
            } else if let Some(p) = &v.persistent_volume_claim {
                format!("claim {}", p.claim_name)
            } else if v.empty_dir.is_some() {
                "empty dir".into()
            } else if let Some(h) = &v.host_path {
                format!("host path {}", h.path)
            } else if v.projected.is_some() {
                "projected".into()
            } else {
                "other".into()
            };
            clean(&format!("{}: {source}", v.name))
        })
        .collect();
    PodDetail {
        pod: pod_row(pod),
        ip: text(status.pod_ip.as_ref()),
        service_account: text(spec.service_account_name.as_ref()),
        owner: pod
            .metadata
            .owner_references
            .iter()
            .flatten()
            .next()
            .map(|o| clean(&format!("{}/{}", o.kind, o.name))),
        labels: map(pod.metadata.labels.as_ref()),
        annotations: map(pod.metadata.annotations.as_ref()),
        conditions: status
            .conditions
            .iter()
            .flatten()
            .map(|c| {
                let why = c
                    .reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                clean(&format!("{}={}{why}", c.type_, c.status))
            })
            .collect(),
        details,
        volumes,
        events: Vec::new(),
        events_error: None,
    }
}

impl Session {
    pub(crate) fn namespaced<K>(&self) -> Api<K>
    where
        K: kube::Resource<Scope = k8s_openapi::NamespaceResourceScope>,
        K::DynamicType: Default,
    {
        Api::namespaced(self.client.clone(), self.namespace())
    }

    fn scoped<K>(&self, scope: Scope) -> Api<K>
    where
        K: kube::Resource<Scope = k8s_openapi::NamespaceResourceScope>,
        K::DynamicType: Default,
    {
        match scope {
            Scope::Namespace => self.namespaced(),
            Scope::All => Api::all(self.client.clone()),
        }
    }

    /// Page through a list, keeping at most [`MAX_ITEMS`] rows.
    async fn list<K, T>(
        &self,
        api: Api<K>,
        mut params: ListParams,
        row: impl Fn(&K) -> T,
    ) -> Result<Listing<T>>
    where
        K: Clone + DeserializeOwned + Debug,
    {
        params.limit = Some(PAGE);
        let mut items = Vec::new();
        loop {
            let page = self.call(api.list(&params)).await?;
            let next = page.metadata.continue_.filter(|c| !c.is_empty());
            let room = MAX_ITEMS - items.len();
            let over = page.items.len() > room;
            items.extend(page.items.iter().take(room).map(&row));
            match next {
                _ if over => {
                    break Ok(Listing {
                        items,
                        truncated: true,
                    });
                }
                Some(_) if items.len() >= MAX_ITEMS => {
                    break Ok(Listing {
                        items,
                        truncated: true,
                    });
                }
                Some(token) => params.continue_token = Some(token),
                None => {
                    break Ok(Listing {
                        items,
                        truncated: false,
                    });
                }
            }
        }
    }

    /// Namespaces of the cluster. Needs cluster-wide list permission.
    pub async fn namespaces(&self) -> Result<Listing<NamespaceRow>> {
        let api: Api<Namespace> = Api::all(self.client.clone());
        self.list(api, ListParams::default(), |n| {
            let name = n.metadata.name.clone().unwrap_or_default();
            NamespaceRow {
                current: name == self.namespace(),
                name: clean(&name),
                status: n
                    .status
                    .as_ref()
                    .and_then(|s| text(s.phase.as_ref()))
                    .unwrap_or_default(),
                age_seconds: age(n.metadata.creation_timestamp.as_ref()),
            }
        })
        .await
    }

    /// Pods, optionally matching a label selector.
    pub async fn pods(&self, scope: Scope, selector: Option<&str>) -> Result<Listing<PodRow>> {
        self.list(self.scoped::<Pod>(scope), labelled(selector), pod_row)
            .await
    }

    /// Deployments.
    pub async fn deployments(
        &self,
        scope: Scope,
        selector: Option<&str>,
    ) -> Result<Listing<DeploymentRow>> {
        self.list(self.scoped::<Deployment>(scope), labelled(selector), |d| {
            let status = d.status.clone().unwrap_or_default();
            DeploymentRow {
                namespace: text(d.metadata.namespace.as_ref()).unwrap_or_default(),
                name: text(d.metadata.name.as_ref()).unwrap_or_default(),
                ready: status.ready_replicas.unwrap_or(0),
                desired: d.spec.as_ref().and_then(|s| s.replicas).unwrap_or(0),
                up_to_date: status.updated_replicas.unwrap_or(0),
                available: status.available_replicas.unwrap_or(0),
                age_seconds: age(d.metadata.creation_timestamp.as_ref()),
                images: d
                    .spec
                    .as_ref()
                    .and_then(|s| s.template.spec.as_ref())
                    .into_iter()
                    .flat_map(|s| &s.containers)
                    .filter_map(|c| text(c.image.as_ref()))
                    .collect(),
            }
        })
        .await
    }

    /// Services.
    pub async fn services(
        &self,
        scope: Scope,
        selector: Option<&str>,
    ) -> Result<Listing<ServiceRow>> {
        self.list(self.scoped::<Service>(scope), labelled(selector), |s| {
            let spec = s.spec.clone().unwrap_or_default();
            let balancer = s
                .status
                .as_ref()
                .and_then(|s| s.load_balancer.as_ref())
                .and_then(|l| l.ingress.as_ref());
            ServiceRow {
                namespace: text(s.metadata.namespace.as_ref()).unwrap_or_default(),
                name: text(s.metadata.name.as_ref()).unwrap_or_default(),
                kind: clean(spec.type_.as_deref().unwrap_or("ClusterIP")),
                cluster_ip: text(spec.cluster_ip.as_ref()),
                external: balancer
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i.ip.as_ref().or(i.hostname.as_ref()))
                    .chain(spec.external_ips.iter().flatten())
                    .chain(spec.external_name.iter())
                    .map(|a| clean(a))
                    .collect(),
                ports: spec
                    .ports
                    .iter()
                    .flatten()
                    .map(|p| {
                        let node = p.node_port.map(|n| format!(":{n}")).unwrap_or_default();
                        let protocol = p.protocol.as_deref().unwrap_or("TCP");
                        clean(&format!("{}{node}/{protocol}", p.port))
                    })
                    .collect(),
                age_seconds: age(s.metadata.creation_timestamp.as_ref()),
            }
        })
        .await
    }

    /// Events, oldest first; `pod` limits them to one pod of the session's namespace.
    pub async fn events(&self, scope: Scope, pod: Option<&str>) -> Result<Listing<EventRow>> {
        let mut params = ListParams::default();
        if let Some(pod) = pod {
            check_resource_name("pod", pod)?;
            params = params.fields(&format!(
                "involvedObject.kind=Pod,involvedObject.name={pod}"
            ));
        }
        let mut out = self
            .list(self.scoped::<Event>(scope), params, event_row)
            .await?;
        out.items
            .sort_by_key(|e| std::cmp::Reverse(e.last_seen_seconds));
        Ok(out)
    }

    pub(crate) async fn get_pod(&self, name: &str) -> Result<Pod> {
        check_resource_name("pod", name)?;
        self.call(self.namespaced::<Pod>().get(name)).await
    }

    /// One pod with its events.
    pub async fn describe_pod(&self, name: &str) -> Result<PodDetail> {
        let pod = self.get_pod(name).await?;
        let mut detail = pod_detail(&pod);
        match self.events(Scope::Namespace, Some(name)).await {
            Ok(events) => detail.events = events.items,
            Err(e) => detail.events_error = Some(e.to_string()),
        }
        Ok(detail)
    }

    /// `kubectl rollout restart deployment/<name>`. Needs write permission; ask the user first.
    pub async fn restart_deployment(&self, name: &str) -> Result<()> {
        self.need_write()?;
        check_resource_name("deployment", name)?;
        self.call(self.namespaced::<Deployment>().restart(name))
            .await?;
        Ok(())
    }

    /// Set a deployment's replicas. Needs write permission; ask the user first.
    pub async fn scale_deployment(&self, name: &str, replicas: u32) -> Result<()> {
        self.need_write()?;
        check_resource_name("deployment", name)?;
        let patch = Patch::Merge(serde_json::json!({"spec": {"replicas": replicas}}));
        self.call(self.namespaced::<Deployment>().patch_scale(
            name,
            &PatchParams::default(),
            &patch,
        ))
        .await?;
        Ok(())
    }

    /// Delete a pod. Needs write permission; ask the user first.
    pub async fn delete_pod(&self, name: &str) -> Result<()> {
        self.need_write()?;
        check_resource_name("pod", name)?;
        self.call(
            self.namespaced::<Pod>()
                .delete(name, &DeleteParams::default()),
        )
        .await?;
        Ok(())
    }
}

fn labelled(selector: Option<&str>) -> ListParams {
    match selector {
        Some(s) => ListParams::default().labels(s),
        None => ListParams::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod(json: serde_json::Value) -> Pod {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn statuses_read_like_kubectl() {
        let waiting = pod(serde_json::json!({
            "metadata": {"name": "a\u{1b}[31mb"},
            "spec": {"containers": [{"name": "x"}, {"name": "y"}]},
            "status": {"phase": "Running", "containerStatuses": [
                {"name": "x", "ready": true, "restartCount": 1, "image": "i", "imageID": "",
                 "state": {"running": {}}},
                {"name": "y", "ready": false, "restartCount": 4, "image": "i", "imageID": "",
                 "state": {"waiting": {"reason": "CrashLoopBackOff"}}}]}
        }));
        let row = pod_row(&waiting);
        assert_eq!(row.name, "ab");
        assert_eq!((row.ready, row.containers, row.restarts), (1, 2, 5));
        assert_eq!(row.status, "CrashLoopBackOff");

        let init = pod(serde_json::json!({
            "spec": {"containers": [{"name": "x"}], "initContainers": [{"name": "i"}]},
            "status": {"phase": "Pending", "initContainerStatuses": [
                {"name": "i", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                 "state": {"waiting": {"reason": "ImagePullBackOff"}}}]}
        }));
        assert_eq!(pod_row(&init).status, "Init:ImagePullBackOff");

        let going = pod(serde_json::json!({
            "metadata": {"deletionTimestamp": "2026-01-01T00:00:00Z"},
            "status": {"phase": "Running"}
        }));
        assert_eq!(pod_row(&going).status, "Terminating");
    }

    #[test]
    fn details_never_carry_environment_values() {
        let p = pod(serde_json::json!({
            "metadata": {"annotations": {"kubectl.kubernetes.io/last-applied-configuration": "sekret"}},
            "spec": {"containers": [{"name": "x", "command": ["run", "--token=sekret"], "env": [
                {"name": "DB", "value": "postgres://u:sekret@db"},
                {"name": "PW", "valueFrom": {"secretKeyRef": {"name": "db", "key": "pw"}}}]}]}
        }));
        let d = serde_json::to_string(&pod_detail(&p)).unwrap();
        assert!(!d.contains("sekret"), "{d}");
        assert!(d.contains("secret db key pw (hidden)"), "{d}");
    }

    #[test]
    fn names_and_ages() {
        for bad in ["", "..", "a/b", "A", "-a", "a?x=1"] {
            assert!(check_resource_name("pod", bad).is_err(), "{bad}");
        }
        assert!(check_resource_name("pod", "web-7f9.a").is_ok());
        assert_eq!(format_age(Some(90)), "90s");
        assert_eq!(format_age(Some(3600)), "60m");
        assert_eq!(format_age(Some(90_000)), "25h");
        assert_eq!(format_age(Some(200_000)), "2d");
        assert_eq!(format_age(None), "-");
    }
}
