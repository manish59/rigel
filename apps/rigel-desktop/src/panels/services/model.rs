//! Test services view-model: ports, switches, addresses and the `.env` block.
//! Pure logic, no gpui, unit tested.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use rigel_capture::services::{Addrs, Service, ServicesConfig, oidc_key_file};

/// Where the project's identity-provider signing key lives (per-user config, never the project).
pub fn key_file(scope: &str) -> PathBuf {
    oidc_key_file(&crate::paths::config_dir(), scope)
}

/// Parse the port boxes (mail, HTTP, OIDC, mock) into `cfg`. Ports must be 1-65535
/// and the enabled services need different ports.
pub fn apply_ports(cfg: &mut ServicesConfig, boxes: [&str; 4]) -> Result<(), String> {
    let names = ["Mail", "SMS / webhooks", "OAuth / OIDC", "Mock"];
    let mut ports = [0u16; 4];
    for (i, b) in boxes.iter().enumerate() {
        ports[i] = match b.trim().parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => {
                return Err(format!(
                    "{} port: {:?} is not a port (1-65535)",
                    names[i],
                    b.trim()
                ));
            }
        };
    }
    let on = [
        cfg.mail.enabled,
        cfg.sms.enabled || cfg.webhooks.enabled,
        cfg.oidc.enabled,
        cfg.mock.enabled,
    ];
    for i in 0..4 {
        for j in i + 1..4 {
            if on[i] && on[j] && ports[i] == ports[j] {
                return Err(format!(
                    "{} and {} need different ports",
                    names[i], names[j]
                ));
            }
        }
    }
    cfg.mail.port = ports[0];
    cfg.http.port = ports[1];
    cfg.oidc.port = ports[2];
    cfg.mock.port = ports[3];
    Ok(())
}

/// Flip `s` and save the file under `root`.
pub fn toggle(cfg: &mut ServicesConfig, s: Service, root: &Path) -> Result<bool, String> {
    let on = !cfg.enabled(s);
    cfg.set_enabled(s, on);
    cfg.save(root)?;
    Ok(on)
}

/// What is (or would be) listening: the running addresses when anything runs,
/// else the configured ones.
pub fn addrs(
    cfg: &ServicesConfig,
    capture: (Option<SocketAddr>, Option<SocketAddr>, Option<SocketAddr>),
    mock: Option<SocketAddr>,
) -> Addrs {
    let running =
        capture.0.is_some() || capture.1.is_some() || capture.2.is_some() || mock.is_some();
    if !running {
        return cfg.planned();
    }
    Addrs {
        smtp: capture.0,
        http: capture.1,
        oidc: capture.2,
        mock,
    }
}

/// The status line of a service row.
pub fn status(cfg: &ServicesConfig, s: Service, running: &Addrs, any_running: bool) -> String {
    let addr = match s {
        Service::Mail => running.smtp,
        Service::Sms | Service::Webhooks => running.http,
        Service::Oidc => running.oidc,
        Service::Mock => running.mock,
    };
    match (cfg.enabled(s), any_running, addr) {
        (true, true, Some(a)) => format!("Running on {a}"),
        (true, true, None) => "On, not running (restart to apply)".into(),
        (true, false, _) => format!("On, port {} (stopped)", cfg.port(s)),
        (false, true, Some(a)) => format!("Off (still on {a} until restart)"),
        (false, _, _) => "Off".into(),
    }
}

/// `collection` relative to `root` with `/` separators (for `[mock] collection`).
pub fn relative(root: &Path, collection: &Path) -> String {
    collection
        .strip_prefix(root)
        .unwrap_or(collection)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_capture::oidc::OidcConfig;

    #[test]
    fn ports_are_checked() {
        let mut c = ServicesConfig::default();
        apply_ports(&mut c, ["2525", "9025", "4031", "4011"]).unwrap();
        assert_eq!(
            (c.mail.port, c.http.port, c.oidc.port, c.mock.port),
            (2525, 9025, 4031, 4011)
        );
        assert!(apply_ports(&mut c, ["0", "1", "2", "3"]).is_err());
        assert!(apply_ports(&mut c, ["9025", "9025", "1", "2"]).is_err());
        // A disabled service may share a port.
        c.oidc.enabled = false;
        apply_ports(&mut c, ["1025", "8025", "8025", "4010"]).unwrap();
    }

    #[test]
    fn switches_save_and_the_env_block_follows() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = ServicesConfig::default();
        assert!(toggle(&mut c, Service::Oidc, dir.path()).unwrap());
        assert!(!toggle(&mut c, Service::Mail, dir.path()).unwrap());
        let saved = ServicesConfig::load(dir.path()).unwrap();
        assert!(saved.oidc.enabled && !saved.mail.enabled);
        let a = addrs(&saved, (None, None, None), None);
        let block = saved.env_block(&a, Some(&OidcConfig::dev_default()));
        assert!(
            block.contains("OIDC_ISSUER=http://127.0.0.1:4030/google"),
            "{block}"
        );
        assert!(block.contains("TWILIO_API_BASE=http://127.0.0.1:8025"));
        assert!(!block.contains("SMTP_HOST"));
        // Running addresses win over configured ones.
        let live: SocketAddr = "127.0.0.1:41000".parse().unwrap();
        let a = addrs(&saved, (None, None, Some(live)), None);
        assert!(
            saved
                .env_block(&a, None)
                .contains("OIDC_ISSUER=http://127.0.0.1:41000/google")
        );
        assert_eq!(
            status(&saved, Service::Oidc, &a, true),
            "Running on 127.0.0.1:41000"
        );
        assert_eq!(status(&saved, Service::Mail, &a, true), "Off");
    }

    #[test]
    fn relative_paths() {
        let root = Path::new("/p/shop");
        assert_eq!(
            relative(root, Path::new("/p/shop/collections/orders")),
            "collections/orders"
        );
    }
}
