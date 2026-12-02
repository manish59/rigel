//! Toy auth scheme: signs `METHOD URL` with a shared secret (FNV-1a, a stand-in for a real MAC).
wit_bindgen::generate!({ path: "../../../crates/rigel-plugin/wit", world: "auth" });

use exports::rigel::plugin::auth_scheme::Guest;
use serde_json::Value;

struct Toy;

fn fnv(data: &str) -> u64 {
    data.bytes()
        .fold(0xcbf29ce484222325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
}

impl Guest for Toy {
    fn id() -> String {
        "toy-auth".into()
    }

    fn sign(request: String) -> Result<Vec<(String, String)>, String> {
        let v: Value = serde_json::from_str(&request).map_err(|e| e.to_string())?;
        let method = v["method"].as_str().unwrap_or_default();
        let url = v["url"].as_str().unwrap_or_default();
        let secret_name = v["config"]["secret"].as_str().unwrap_or("TOY_AUTH_SECRET");
        let secret = rigel::plugin::host::secret(secret_name)?;
        let ts = rigel::plugin::host::now_ms()?;
        let sig = fnv(&format!("{secret}\n{method}\n{url}\n{ts}"));
        Ok(vec![
            ("X-Toy-Timestamp".into(), ts.to_string()),
            ("X-Toy-Signature".into(), format!("{sig:016x}")),
        ])
    }
}

export!(Toy);
