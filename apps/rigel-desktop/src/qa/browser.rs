//! The "system browser" of a QA run: instead of opening the user's browser, an OAuth sign-in
//! link is fetched here, following redirects, the way a browser that is already signed in
//! and approves would. Only loopback URLs are fetched (the local test API and Rigel's own
//! redirect listener); anything else is refused, so a QA run never reaches the network.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// Install as the OAuth browser opener (QA runs only).
pub fn install() {
    rigel_engine::auth::oauth2::oauth2_flow::set_browser_opener(Some(std::sync::Arc::new(
        |u: &str| {
            let url = url::Url::parse(u).map_err(|e| e.to_string())?;
            if !is_loopback(&url) {
                return Err(format!("QA browser: refusing a non-local URL {u}"));
            }
            std::thread::spawn(move || {
                if let Err(e) = follow(url) {
                    eprintln!("qa browser: {e}");
                }
            });
            Ok(())
        },
    )));
}

fn is_loopback(u: &url::Url) -> bool {
    matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        && matches!(u.scheme(), "http")
}

/// GET `url`, following up to 8 redirects between loopback URLs.
fn follow(mut url: url::Url) -> Result<(), String> {
    for _ in 0..8 {
        let (status, location) = get(&url)?;
        match location {
            Some(loc) if (300..400).contains(&status) => {
                let next = url.join(&loc).map_err(|e| e.to_string())?;
                if !is_loopback(&next) {
                    return Err(format!("redirect to a non-local URL {next}"));
                }
                url = next;
            }
            _ => return Ok(()),
        }
    }
    Err("too many redirects".into())
}

fn get(url: &url::Url) -> Result<(u16, Option<String>), String> {
    let host = url.host_str().unwrap_or("127.0.0.1");
    let port = url.port_or_known_default().unwrap_or(80);
    let mut s =
        TcpStream::connect((host.trim_matches(['[', ']']), port)).map_err(|e| e.to_string())?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let path = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: rigel-qa-browser\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let location = lines.take_while(|l| !l.is_empty()).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case("location")
            .then(|| v.trim().to_owned())
    });
    Ok((status, location))
}
