//! Importer for `rigel-csv` text: a first line `rigel-csv` then `METHOD,URL,name` lines.
wit_bindgen::generate!({ path: "../../../crates/rigel-plugin/wit", world: "import-format" });

use exports::rigel::plugin::importer::Guest;
use serde_json::json;

struct Csv;

impl Guest for Csv {
    fn id() -> String {
        "csv-requests".into()
    }

    fn detect(input: String) -> bool {
        input.trim_start().starts_with("rigel-csv")
    }

    fn convert(input: String) -> Result<String, String> {
        let mut requests = vec![];
        let mut warnings = vec![];
        for (n, line) in input.lines().enumerate().skip(1) {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.splitn(3, ',').collect();
            if parts.len() < 2 {
                warnings.push(format!("line {}: expected METHOD,URL[,name]", n + 1));
                continue;
            }
            let name = parts.get(2).copied().unwrap_or(parts[1]).trim();
            requests.push(json!({"name": name, "method": parts[0].trim(), "url": parts[1].trim()}));
        }
        if requests.is_empty() {
            return Err("no requests found".into());
        }
        Ok(json!({"name": "Imported CSV", "requests": requests, "warnings": warnings}).to_string())
    }
}

export!(Csv);
