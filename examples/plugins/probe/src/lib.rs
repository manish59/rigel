//! Test probe: script functions that exercise capabilities and resource limits.
wit_bindgen::generate!({ path: "../../../crates/rigel-plugin/wit", world: "script-functions" });

use exports::rigel::plugin::script_library::Guest;
use rigel::plugin::host;
use serde_json::{Value, json};

struct Probe;

impl Guest for Probe {
    fn functions() -> Vec<String> {
        [
            "echo", "http_get", "read_file", "env", "now", "random", "spin", "alloc", "trap",
        ]
        .map(String::from)
        .to_vec()
    }

    fn call(name: String, args: String) -> Result<String, String> {
        let a: Value = serde_json::from_str(&args).map_err(|e| e.to_string())?;
        match name.as_str() {
            "echo" => Ok(a.to_string()),
            "http_get" => {
                let url = a["url"].as_str().ok_or("url required")?;
                let r = host::http(&host::HttpRequest {
                    method: "GET".into(),
                    url: url.into(),
                    headers: vec![],
                    body: vec![],
                })?;
                Ok(json!({"status": r.status, "body": String::from_utf8_lossy(&r.body)}).to_string())
            }
            "read_file" => {
                let path = a["path"].as_str().ok_or("path required")?;
                std::fs::read_to_string(path)
                    .map(|s| json!(s).to_string())
                    .map_err(|e| e.to_string())
            }
            "env" => {
                let k = a["name"].as_str().ok_or("name required")?;
                Ok(json!(std::env::var(k).ok()).to_string())
            }
            "now" => Ok(json!(host::now_ms()?).to_string()),
            "random" => Ok(json!(host::random_bytes(8)?).to_string()),
            "spin" => {
                let mut x = 0u64;
                loop {
                    x = std::hint::black_box(x.wrapping_add(1));
                }
            }
            "alloc" => {
                let mb = a["mb"].as_u64().unwrap_or(1) as usize;
                let v = vec![1u8; mb * 1024 * 1024];
                Ok(json!(std::hint::black_box(v).len()).to_string())
            }
            "trap" => panic!("probe trap"),
            other => Err(format!("unknown function `{other}`")),
        }
    }
}

export!(Probe);
