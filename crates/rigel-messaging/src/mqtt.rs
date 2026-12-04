//! MQTT 3.1.1 client over `rumqttc` (TCP or TLS).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rumqttc::{
    AsyncClient, ConnectReturnCode, Event, EventLoop, Incoming, LastWill, MqttOptions, QoS,
    TlsConfiguration, Transport,
};
use tokio::sync::{Notify, watch};
use tokio::time::timeout;

use crate::buffer::MessageBuffer;
use crate::payload::Received;
use crate::tls::TlsOptions;
use crate::{MessagingError, Result, secret, transport};

/// Last will and testament published by the broker if the client vanishes.
#[derive(Clone, PartialEq, Eq)]
pub struct MqttWill {
    /// Topic.
    pub topic: String,
    /// Payload.
    pub payload: Vec<u8>,
    /// QoS 0, 1 or 2.
    pub qos: u8,
    /// Retain flag.
    pub retain: bool,
}

impl std::fmt::Debug for MqttWill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MqttWill")
            .field("topic", &self.topic)
            .field("payload_len", &self.payload.len())
            .field("qos", &self.qos)
            .field("retain", &self.retain)
            .finish()
    }
}

/// MQTT connection settings.
#[derive(Clone)]
pub struct MqttConfig {
    /// Broker host.
    pub host: String,
    /// Broker port (1883 plain, 8883 TLS).
    pub port: u16,
    /// Client id; random when `None`.
    pub client_id: Option<String>,
    /// Start a clean session.
    pub clean_session: bool,
    /// Keep-alive in seconds.
    pub keep_alive_secs: u16,
    /// Username.
    pub username: Option<String>,
    /// Password.
    pub password: Option<String>,
    /// TLS / mTLS.
    pub tls: TlsOptions,
    /// Last will.
    pub will: Option<MqttWill>,
    /// Maximum buffered incoming messages.
    pub buffer_size: usize,
    /// Connect timeout.
    pub connect_timeout: Duration,
}

impl Default for MqttConfig {
    fn default() -> Self {
        Self {
            host: "localhost".into(),
            port: 1883,
            client_id: None,
            clean_session: true,
            keep_alive_secs: 30,
            username: None,
            password: None,
            tls: TlsOptions::default(),
            will: None,
            buffer_size: 1000,
            connect_timeout: Duration::from_secs(10),
        }
    }
}

impl std::fmt::Debug for MqttConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MqttConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("client_id", &self.client_id)
            .field("clean_session", &self.clean_session)
            .field("keep_alive_secs", &self.keep_alive_secs)
            .field("username", &self.username)
            .field("password", &secret(&self.password))
            .field("tls", &self.tls)
            .field("will", &self.will)
            .finish()
    }
}

/// Map 0/1/2 to a QoS level.
pub fn qos(n: u8) -> Result<QoS> {
    match n {
        0 => Ok(QoS::AtMostOnce),
        1 => Ok(QoS::AtLeastOnce),
        2 => Ok(QoS::ExactlyOnce),
        _ => Err(MessagingError::Config(format!("invalid QoS {n} (0, 1, 2)"))),
    }
}

fn qos_num(q: QoS) -> u8 {
    match q {
        QoS::AtMostOnce => 0,
        QoS::AtLeastOnce => 1,
        QoS::ExactlyOnce => 2,
    }
}

/// Build the `rumqttc` options for `cfg` (TLS material already loaded when needed).
pub fn build_options(
    cfg: &MqttConfig,
    tls: Option<&crate::tls::TlsMaterial>,
) -> Result<MqttOptions> {
    if cfg.host.trim().is_empty() {
        return Err(MessagingError::Config("MQTT host is empty".into()));
    }
    let id = cfg
        .client_id
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("rigel-{:08x}", rand_suffix()));
    let mut o = MqttOptions::new(id, cfg.host.clone(), cfg.port);
    o.set_keep_alive(Duration::from_secs(u64::from(cfg.keep_alive_secs.max(5))));
    o.set_clean_session(cfg.clean_session);
    if let Some(u) = &cfg.username {
        o.set_credentials(u.clone(), cfg.password.clone().unwrap_or_default());
    }
    if let Some(w) = &cfg.will {
        o.set_last_will(LastWill::new(
            w.topic.clone(),
            w.payload.clone(),
            qos(w.qos)?,
            w.retain,
        ));
    }
    if let Some(m) = tls {
        let conf = m.client_config()?;
        o.set_transport(Transport::tls_with_config(TlsConfiguration::Rustls(
            Arc::new(conf),
        )));
    }
    Ok(o)
}

fn rand_suffix() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    n ^ std::process::id().rotate_left(16)
}

struct Shared {
    buf: Mutex<MessageBuffer<Received>>,
    notify: Notify,
    closed: Mutex<Option<String>>,
    acks: watch::Sender<u64>,
}

/// A connected MQTT client. Incoming messages are buffered in a bounded queue.
pub struct MqttClient {
    client: AsyncClient,
    shared: Arc<Shared>,
    acks: watch::Receiver<u64>,
    /// The event loop; `None` once [`MqttClient::disconnect`] has taken it.
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for MqttClient {
    /// A client dropped without `disconnect` (an aborted task) must not leave its
    /// event loop, and with it the broker session, running.
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

impl std::fmt::Debug for MqttClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MqttClient").finish_non_exhaustive()
    }
}

impl MqttClient {
    /// Connect and wait for the broker's CONNACK.
    pub async fn connect(cfg: &MqttConfig) -> Result<Self> {
        let material = if cfg.tls.enabled {
            Some(cfg.tls.load().await?)
        } else {
            None
        };
        let opts = build_options(cfg, material.as_ref())?;
        let (client, mut eventloop) = AsyncClient::new(opts, 64);
        timeout(cfg.connect_timeout, wait_connack(&mut eventloop))
            .await
            .map_err(|_| MessagingError::Timeout("MQTT connect"))??;
        let (acks_tx, acks) = watch::channel(0u64);
        let shared = Arc::new(Shared {
            buf: Mutex::new(MessageBuffer::new(cfg.buffer_size)),
            notify: Notify::new(),
            closed: Mutex::new(None),
            acks: acks_tx,
        });
        let task = tokio::spawn(pump(eventloop, shared.clone()));
        Ok(Self {
            client,
            shared,
            acks,
            task: Some(task),
        })
    }

    async fn wait_ack(&self, before: u64, what: &'static str) -> Result<()> {
        let mut rx = self.acks.clone();
        let wait = rx.wait_for(|n| *n > before);
        match timeout(Duration::from_secs(10), wait).await {
            Ok(Ok(_)) if self.shared.closed.lock().ok().is_some_and(|g| g.is_some()) => {
                Err(self.closed_error())
            }
            Ok(Ok(_)) => Ok(()),
            Ok(Err(_)) => Err(self.closed_error()),
            Err(_) => Err(MessagingError::Timeout(what)),
        }
    }

    fn closed_error(&self) -> MessagingError {
        let reason = self
            .shared
            .closed
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| "connection closed".into());
        MessagingError::Transport(reason)
    }

    /// Publish; for QoS 1 and 2 waits for the broker's acknowledgement.
    pub async fn publish(
        &self,
        topic: &str,
        payload: Vec<u8>,
        level: u8,
        retain: bool,
    ) -> Result<()> {
        let q = qos(level)?;
        if topic.is_empty() || topic.contains(['+', '#']) {
            return Err(MessagingError::Config(
                "publish topic must be non-empty and have no wildcards".into(),
            ));
        }
        let before = *self.acks.borrow();
        self.client
            .publish(topic, q, retain, payload)
            .await
            .map_err(transport)?;
        if q != QoS::AtMostOnce {
            self.wait_ack(before, "publish acknowledgement").await?;
        }
        Ok(())
    }

    /// Subscribe to a topic filter (`+` and `#` wildcards) and wait for the SUBACK.
    pub async fn subscribe(&self, filter: &str, level: u8) -> Result<()> {
        let q = qos(level)?;
        let before = *self.acks.borrow();
        self.client.subscribe(filter, q).await.map_err(transport)?;
        self.wait_ack(before, "subscribe acknowledgement").await
    }

    /// Unsubscribe from a topic filter.
    pub async fn unsubscribe(&self, filter: &str) -> Result<()> {
        let before = *self.acks.borrow();
        self.client.unsubscribe(filter).await.map_err(transport)?;
        self.wait_ack(before, "unsubscribe acknowledgement").await
    }

    /// Next buffered message; `Ok(None)` when `wait` elapses first.
    pub async fn recv(&self, wait: Duration) -> Result<Option<Received>> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.shared.notify.notified();
            tokio::pin!(notified);
            // Register interest before checking so a push in between is not lost.
            notified.as_mut().enable();
            if let Some(m) = self.shared.buf.lock().ok().and_then(|mut b| b.pop()) {
                return Ok(Some(m));
            }
            if self.shared.closed.lock().ok().is_some_and(|g| g.is_some()) {
                return Err(self.closed_error());
            }
            if timeout(
                deadline.saturating_duration_since(tokio::time::Instant::now()),
                notified,
            )
            .await
            .is_err()
            {
                return Ok(None);
            }
        }
    }

    /// Messages dropped because the buffer was full.
    pub fn dropped(&self) -> u64 {
        self.shared.buf.lock().map_or(0, |b| b.dropped())
    }

    /// Send DISCONNECT and stop the background task.
    pub async fn disconnect(mut self) {
        let _ = self.client.disconnect().await;
        // Give the event loop a moment to flush DISCONNECT.
        if let Some(t) = self.task.take() {
            let _ = timeout(Duration::from_millis(500), t).await;
        }
    }
}

async fn wait_connack(el: &mut EventLoop) -> Result<()> {
    loop {
        match el.poll().await.map_err(transport)? {
            Event::Incoming(Incoming::ConnAck(a)) => {
                return if a.code == ConnectReturnCode::Success {
                    Ok(())
                } else {
                    Err(MessagingError::Transport(format!(
                        "broker refused the connection: {:?}",
                        a.code
                    )))
                };
            }
            _ => continue,
        }
    }
}

async fn pump(mut el: EventLoop, shared: Arc<Shared>) {
    loop {
        match el.poll().await {
            Ok(Event::Incoming(Incoming::Publish(p))) => {
                let msg = Received {
                    destination: p.topic.clone(),
                    payload: p.payload.to_vec(),
                    headers: vec![],
                    reply_to: None,
                    info: vec![
                        ("qos".into(), qos_num(p.qos).to_string()),
                        ("retain".into(), p.retain.to_string()),
                        ("dup".into(), p.dup.to_string()),
                    ],
                };
                if let Ok(mut b) = shared.buf.lock() {
                    b.push(msg);
                }
                shared.notify.notify_waiters();
            }
            Ok(Event::Incoming(
                Incoming::PubAck(_)
                | Incoming::PubComp(_)
                | Incoming::SubAck(_)
                | Incoming::UnsubAck(_),
            )) => {
                shared.acks.send_modify(|n| *n += 1);
            }
            Ok(Event::Incoming(Incoming::Disconnect)) => {
                close(&shared, "broker sent DISCONNECT".into());
                return;
            }
            Ok(Event::Outgoing(rumqttc::Outgoing::Disconnect)) => {
                close(&shared, "disconnected".into());
                return;
            }
            Ok(_) => {}
            Err(e) => {
                close(&shared, e.to_string());
                return;
            }
        }
    }
}

fn close(shared: &Shared, reason: String) {
    if let Ok(mut c) = shared.closed.lock() {
        *c = Some(reason);
    }
    shared.notify.notify_waiters();
    // Wake ack waiters: dropping is not possible through a shared sender, so bump the counter.
    shared.acks.send_modify(|n| *n += 1);
}

/// True when `topic` matches the MQTT `filter` (wildcards `+` and `#`).
pub fn topic_matches(topic: &str, filter: &str) -> bool {
    rumqttc::matches(topic, filter)
}

#[cfg(test)]
mod tests;
