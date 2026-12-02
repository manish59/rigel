//! A small in-memory Redis speaking RESP2: strings, lists, counters, pub/sub
//! (channels and patterns) and streams (`XADD`, `XREAD` with `BLOCK`). Every
//! command received is recorded.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::broadcast;

use crate::Serve;

#[derive(Default)]
struct Db {
    strings: HashMap<String, Vec<u8>>,
    lists: HashMap<String, Vec<Vec<u8>>>,
    streams: HashMap<String, Vec<(String, Vec<(String, Vec<u8>)>)>>,
    seq: u64,
}

/// A running fake Redis.
pub struct FakeRedis {
    server: Serve,
    log: Arc<Mutex<Vec<Vec<String>>>>,
}

impl FakeRedis {
    /// Start on a free port.
    pub fn start() -> Self {
        let db: Arc<Mutex<Db>> = Arc::default();
        let log: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let (bus, _) = broadcast::channel::<(String, Vec<u8>)>(256);
        let (d2, l2) = (db, log.clone());
        let server = crate::spawn_accept(move |sock| {
            let (db, log, bus) = (d2.clone(), l2.clone(), bus.clone());
            async move {
                let _ = conn(sock, db, log, bus).await;
            }
        });
        Self { server, log }
    }
    /// `redis://127.0.0.1:port`.
    pub fn url(&self) -> String {
        format!("redis://{}", self.server.addr)
    }
    /// Every command received (`["SET","k","v"]`, ...).
    pub fn commands(&self) -> Vec<Vec<String>> {
        self.log.lock().unwrap().clone()
    }
}

async fn read_cmd<R: AsyncBufReadExt + AsyncReadExt + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<Vec<Vec<u8>>>> {
    let mut line = String::new();
    if r.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let line = line.trim_end();
    let Some(n) = line.strip_prefix('*').and_then(|n| n.parse::<usize>().ok()) else {
        // Inline command.
        return Ok(Some(
            line.split_whitespace()
                .map(|s| s.as_bytes().to_vec())
                .collect(),
        ));
    };
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mut l = String::new();
        r.read_line(&mut l).await?;
        let len: usize = l.trim_end().trim_start_matches('$').parse().unwrap_or(0);
        let mut buf = vec![0u8; len + 2];
        r.read_exact(&mut buf).await?;
        buf.truncate(len);
        out.push(buf);
    }
    Ok(Some(out))
}

fn bulk(b: &[u8]) -> Vec<u8> {
    let mut v = format!("${}\r\n", b.len()).into_bytes();
    v.extend_from_slice(b);
    v.extend_from_slice(b"\r\n");
    v
}

fn array(items: Vec<Vec<u8>>) -> Vec<u8> {
    let mut v = format!("*{}\r\n", items.len()).into_bytes();
    for i in items {
        v.extend(i);
    }
    v
}

fn glob(pattern: &str, s: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == s,
        Some((a, b)) => s.starts_with(a) && s.ends_with(b) && s.len() >= a.len() + b.len(),
    }
}

async fn conn(
    sock: tokio::net::TcpStream,
    db: Arc<Mutex<Db>>,
    log: Arc<Mutex<Vec<Vec<String>>>>,
    bus: broadcast::Sender<(String, Vec<u8>)>,
) -> std::io::Result<()> {
    let (rd, mut wr) = sock.into_split();
    let mut rd = BufReader::new(rd);
    let mut chans: Vec<String> = Vec::new();
    let mut pats: Vec<String> = Vec::new();
    let mut rx = bus.subscribe();
    loop {
        tokio::select! {
            cmd = read_cmd(&mut rd) => {
                let Some(cmd) = cmd? else { return Ok(()) };
                let words: Vec<String> = cmd.iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect();
                log.lock().unwrap().push(words.clone());
                let name = words.first().map(|w| w.to_ascii_uppercase()).unwrap_or_default();
                let reply: Vec<u8> = match name.as_str() {
                    "PING" => b"+PONG\r\n".to_vec(),
                    "ECHO" => bulk(&cmd[1]),
                    "SET" => { db.lock().unwrap().strings.insert(words[1].clone(), cmd[2].clone()); b"+OK\r\n".to_vec() }
                    "GET" => match db.lock().unwrap().strings.get(&words[1]) { Some(v) => bulk(v), None => b"$-1\r\n".to_vec() },
                    "DEL" => { let mut d = db.lock().unwrap(); let n = words[1..].iter().filter(|k| d.strings.remove(*k).is_some() || d.lists.remove(*k).is_some()).count(); format!(":{n}\r\n").into_bytes() }
                    "EXISTS" => { let d = db.lock().unwrap(); format!(":{}\r\n", words[1..].iter().filter(|k| d.strings.contains_key(*k) || d.lists.contains_key(*k)).count()).into_bytes() }
                    "INCR" => {
                        let mut d = db.lock().unwrap();
                        let cur: i64 = d.strings.get(&words[1]).and_then(|v| String::from_utf8_lossy(v).parse().ok()).unwrap_or(0);
                        d.strings.insert(words[1].clone(), (cur + 1).to_string().into_bytes());
                        format!(":{}\r\n", cur + 1).into_bytes()
                    }
                    "LPUSH" | "RPUSH" => {
                        let mut d = db.lock().unwrap();
                        let l = d.lists.entry(words[1].clone()).or_default();
                        for v in &cmd[2..] { if name == "LPUSH" { l.insert(0, v.clone()) } else { l.push(v.clone()) } }
                        format!(":{}\r\n", l.len()).into_bytes()
                    }
                    "LLEN" => format!(":{}\r\n", db.lock().unwrap().lists.get(&words[1]).map_or(0, Vec::len)).into_bytes(),
                    "LRANGE" => { let d = db.lock().unwrap(); array(d.lists.get(&words[1]).map(|l| l.iter().map(|v| bulk(v)).collect()).unwrap_or_default()) }
                    "PUBLISH" => {
                        let n = bus.send((words[1].clone(), cmd[2].clone())).unwrap_or(0);
                        format!(":{n}\r\n").into_bytes()
                    }
                    "SUBSCRIBE" | "PSUBSCRIBE" => {
                        let mut out = Vec::new();
                        for w in &words[1..] {
                            if name == "SUBSCRIBE" { chans.push(w.clone()) } else { pats.push(w.clone()) }
                            out.extend(array(vec![bulk(name.to_ascii_lowercase().as_bytes()), bulk(w.as_bytes()), format!(":{}\r\n", chans.len() + pats.len()).into_bytes()]));
                        }
                        out
                    }
                    "UNSUBSCRIBE" | "PUNSUBSCRIBE" => { chans.clear(); pats.clear(); array(vec![bulk(name.to_ascii_lowercase().as_bytes()), b"$-1\r\n".to_vec(), b":0\r\n".to_vec()]) }
                    "XADD" => {
                        let mut d = db.lock().unwrap();
                        d.seq += 1;
                        let id = if words[2] == "*" { format!("{}-0", d.seq) } else { words[2].clone() };
                        let fields = words[3..].chunks(2).filter(|c| c.len() == 2).zip(cmd[3..].chunks(2)).map(|(c, raw)| (c[0].clone(), raw[1].clone())).collect();
                        d.streams.entry(words[1].clone()).or_default().push((id.clone(), fields));
                        bulk(id.as_bytes())
                    }
                    "XGROUP" | "XACK" | "SELECT" | "AUTH" | "CLIENT" | "HELLO" | "CONFIG" => if name == "XACK" { b":1\r\n".to_vec() } else { b"+OK\r\n".to_vec() },
                    "XREAD" => {
                        // XREAD [COUNT n] [BLOCK ms] STREAMS key id
                        let up: Vec<String> = words.iter().map(|w| w.to_ascii_uppercase()).collect();
                        let block: u64 = up.iter().position(|w| w == "BLOCK").and_then(|i| words.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(0);
                        let si = up.iter().position(|w| w == "STREAMS").unwrap_or(0);
                        let (key, from) = (words.get(si + 1).cloned().unwrap_or_default(), words.get(si + 2).cloned().unwrap_or_default());
                        let deadline = Instant::now() + Duration::from_millis(block.min(5000));
                        let num = |id: &str| id.split('-').next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
                        let after: u64 = if from == "$" { db.lock().unwrap().streams.get(&key).and_then(|s| s.last()).map_or(0, |(id, _)| num(id)) } else { num(&from) };
                        loop {
                            let found: Vec<(String, Vec<(String, Vec<u8>)>)> = {
                                let d = db.lock().unwrap();
                                d.streams.get(&key).map(|all| all.iter().filter(|(id, _)| num(id) > after).cloned().collect()).unwrap_or_default()
                            };
                            if !found.is_empty() {
                                let entries = found.iter().map(|(id, fields)| {
                                    let kv: Vec<Vec<u8>> = fields.iter().flat_map(|(k, v)| [bulk(k.as_bytes()), bulk(v)]).collect();
                                    array(vec![bulk(id.as_bytes()), array(kv)])
                                }).collect();
                                break array(vec![array(vec![bulk(key.as_bytes()), array(entries)])]);
                            }
                            if Instant::now() >= deadline { break b"*-1\r\n".to_vec(); }
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    }
                    other => format!("-ERR unknown command '{other}'\r\n").into_bytes(),
                };
                wr.write_all(&reply).await?;
            }
            msg = rx.recv(), if !chans.is_empty() || !pats.is_empty() => {
                let Ok((ch, payload)) = msg else { continue };
                if chans.contains(&ch) {
                    wr.write_all(&array(vec![bulk(b"message"), bulk(ch.as_bytes()), bulk(&payload)])).await?;
                }
                for p in pats.iter().filter(|p| glob(p, &ch)) {
                    wr.write_all(&array(vec![bulk(b"pmessage"), bulk(p.as_bytes()), bulk(ch.as_bytes()), bulk(&payload)])).await?;
                }
            }
        }
    }
}
