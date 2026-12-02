//! Token benchmark: what an agent ingests for the same task via raw
//! `curl -i` vs via Rigel's MCP tools. Run with
//! `cargo test -p rigel-mcp --test benchmark -- --nocapture` to see the table.
//!
//! "Bytes" counts everything that enters the model's context: the command or
//! tool call it wrote, plus the output it read. Tokens are approximated as
//! bytes / 4.

mod common;

use common::{Fixture, SECRET, TestClient};
use rigel_model::fs::save_request;
use rigel_model::{Auth, Request};
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

struct Row {
    task: &'static str,
    curl_bytes: usize,
    rigel_bytes: usize,
    curl_secret: bool,
    rigel_secret: bool,
}

/// What `curl -si URL` prints: status line, headers, blank line, body.
async fn curl_i(cmd: &str, url: &str, bearer: Option<&str>) -> usize {
    let c = reqwest::Client::new();
    let mut r = c.get(url);
    if let Some(t) = bearer {
        r = r.bearer_auth(t);
    }
    let resp = r.send().await.unwrap();
    let mut out = format!(
        "HTTP/1.1 {} {}\r\n",
        resp.status().as_u16(),
        resp.status().canonical_reason().unwrap_or("")
    );
    for (k, v) in resp.headers() {
        out.push_str(&format!("{}: {}\r\n", k, v.to_str().unwrap_or("")));
    }
    out.push_str("\r\n");
    let body = resp.text().await.unwrap();
    cmd.len() + out.len() + body.len()
}

async fn rigel(s: &mut common::Session, tool: &'static str, args: Value) -> (String, usize) {
    let (text, err) = s.call(tool, args.clone()).await;
    assert!(!err, "{text}");
    (
        text.clone(),
        tool.len() + args.to_string().len() + text.len(),
    )
}

#[tokio::test]
async fn token_benchmark() {
    let f = Fixture::new().await;
    let base = f.api.uri();

    // ---- fixtures for the five tasks
    // 1. ~2 MB JSON list
    let big: Vec<Value> = (0..8000)
        .map(|i| {
            json!({
                "id": i, "email": format!("user{i}@example.com"),
                "name": format!("User Number {i}"), "active": i % 3 == 0,
                "bio": "Lorem ipsum dolor sit amet, consectetur adipiscing elit sed do.",
                "address": {"street": format!("{i} Main St"), "city": "Springfield", "zip": "12345"},
                "tags": ["alpha", "beta", "gamma"], "score": f64::from(i) / 7.0,
            })
        })
        .collect();
    let big_body = json!({"items": big, "total": 8000}).to_string();
    assert!(big_body.len() > 2_000_000, "{}", big_body.len());
    Mock::given(method("GET"))
        .and(path("/big"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(big_body, "application/json"))
        .mount(&f.api)
        .await;
    // 2. paginated API: 5 pages of 100 records, `Link` header and `next` field
    for n in 1..=5u32 {
        let items: Vec<Value> = (0..100)
            .map(|i| {
                let id = (n - 1) * 100 + i;
                json!({"id": id, "title": format!("Order {id}"), "amount": f64::from(id) * 1.25,
                       "status": "shipped", "customer": {"id": id % 17, "name": "Alice Example"}})
            })
            .collect();
        let next = if n < 5 { json!(n + 1) } else { Value::Null };
        Mock::given(method("GET"))
            .and(path("/page"))
            .and(query_param("n", n.to_string()))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("link", format!("</page?n={}>; rel=\"next\"", n + 1))
                    .set_body_raw(
                        json!({"items": items, "next_page": next}).to_string(),
                        "application/json",
                    ),
            )
            .mount(&f.api)
            .await;
    }
    let mut page = Request::new("Page", "GET", "{{base_url}}/page?n={{page}}");
    page.seq = 1;
    save_request(&f.root.join("bench/page.req.toml"), &page).unwrap();
    // 3. auth'd API (small response)
    Mock::given(method("GET"))
        .and(path("/profile"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            json!({"id": 7, "name": "Ada Lovelace", "plan": "pro", "quota": {"used": 41, "limit": 100},
                   "email": "ada@example.com", "created": "2024-01-02T03:04:05Z"})
            .to_string(),
            "application/json",
        ))
        .mount(&f.api)
        .await;
    let mut prof = Request::new("Profile", "GET", "{{base_url}}/profile");
    prof.auth = Auth::Bearer {
        token: "{{api_token}}".into(),
    };
    save_request(&f.root.join("bench/profile.req.toml"), &prof).unwrap();
    // 4. HTML page (~150 KB)
    let mut html =
        String::from("<html><head><title>Help Center</title><style>body{}</style></head><body>");
    for i in 0..1500 {
        html.push_str(&format!(
            "<div class=\"article\"><h2>Article {i}</h2><p>General information about topic {i} and how it works in practice.</p></div>\n"
        ));
        if i == 1100 {
            html.push_str("<div class=\"article\"><h2>Refund policy</h2><p>Refunds are issued within 14 days.</p></div>\n");
        }
    }
    html.push_str("</body></html>");
    assert!(html.len() > 140_000);
    Mock::given(method("GET"))
        .and(path("/help"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(html, "text/html; charset=utf-8"))
        .mount(&f.api)
        .await;
    save_request(
        &f.root.join("bench/help.req.toml"),
        &Request::new("Help", "GET", "{{base_url}}/help"),
    )
    .unwrap();
    // 5. error debugging
    Mock::given(method("GET"))
        .and(path("/orders/9"))
        .respond_with(ResponseTemplate::new(500).set_body_raw(
            json!({"error": "internal_error", "message": "relation \"orders\" does not exist",
                   "request_id": "req_8f2c1", "trace": ["db.query (db.js:88)", "orders.get (orders.js:41)", "router (app.js:12)"]})
            .to_string(),
            "application/json",
        ))
        .mount(&f.api)
        .await;
    save_request(
        &f.root.join("bench/order.req.toml"),
        &Request::new("Get order", "GET", "{{base_url}}/orders/9"),
    )
    .unwrap();

    let mut s = f.connect(TestClient { elicit: None }).await;
    let mut rows = vec![];

    // ---- task 1: email of user 4242 in a 2 MB list
    let curl = curl_i(
        &format!("curl -si {base}/big"),
        &format!("{base}/big"),
        None,
    )
    .await;
    save_request(
        &f.root.join("bench/big.req.toml"),
        &Request::new("Big list", "GET", "{{base_url}}/big"),
    )
    .unwrap();
    let (t, mut rg) = rigel(&mut s, "run_request", json!({"path": "bench/big.req.toml"})).await;
    let id = serde_json::from_str::<Value>(&t).unwrap()["response_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (t, b2) = rigel(
        &mut s,
        "get_response",
        json!({"response_id": id, "jsonpath": "$.items[4242].email"}),
    )
    .await;
    assert!(t.contains("user4242@example.com"));
    rg += b2;
    rows.push(Row {
        task: "1. Find one field in a 2 MB JSON list",
        curl_bytes: curl,
        rigel_bytes: rg,
        curl_secret: false,
        rigel_secret: false,
    });

    // ---- task 2: walk 5 pages, report how many records
    let mut curl = 0;
    let mut rg = 0;
    for n in 1..=5 {
        curl += curl_i(
            &format!("curl -si '{base}/page?n={n}'"),
            &format!("{base}/page?n={n}"),
            None,
        )
        .await;
        let (t, b) = rigel(
            &mut s,
            "run_request",
            json!({"path": "bench/page.req.toml", "vars": {"page": n.to_string()}}),
        )
        .await;
        let v: Value = serde_json::from_str(&t).unwrap();
        assert_eq!(v["shape"]["items"]["[]"], 100);
        assert!(v["headers"]["link"].is_string());
        rg += b;
    }
    rows.push(Row {
        task: "2. Walk a 5-page paginated API",
        curl_bytes: curl,
        rigel_bytes: rg,
        curl_secret: false,
        rigel_secret: false,
    });

    // ---- task 3: authenticated call, small response
    let curl_cmd = format!("curl -si -H 'Authorization: Bearer {SECRET}' {base}/profile");
    let curl = curl_i(&curl_cmd, &format!("{base}/profile"), Some(SECRET)).await;
    let (t, rg) = rigel(
        &mut s,
        "run_request",
        json!({"path": "bench/profile.req.toml", "env": "dev"}),
    )
    .await;
    assert!(t.contains("Ada Lovelace"));
    rows.push(Row {
        task: "3. Authenticated call, small JSON",
        curl_bytes: curl,
        rigel_bytes: rg,
        curl_secret: curl_cmd.contains(SECRET),
        rigel_secret: s.outputs.iter().any(|o| o.contains(SECRET)),
    });

    // ---- task 4: HTML page, find the refund policy
    let curl = curl_i(
        &format!("curl -si {base}/help"),
        &format!("{base}/help"),
        None,
    )
    .await;
    let (t, b1) = rigel(
        &mut s,
        "run_request",
        json!({"path": "bench/help.req.toml"}),
    )
    .await;
    let id = serde_json::from_str::<Value>(&t).unwrap()["response_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (t, b2) = rigel(
        &mut s,
        "get_response",
        json!({"response_id": id, "grep": "Refund policy"}),
    )
    .await;
    assert!(t.contains("14 days"));
    rows.push(Row {
        task: "4. Find one passage in a 150 KB HTML page",
        curl_bytes: curl,
        rigel_bytes: b1 + b2,
        curl_secret: false,
        rigel_secret: false,
    });

    // ---- task 5: error debugging
    let curl = curl_i(
        &format!("curl -si {base}/orders/9"),
        &format!("{base}/orders/9"),
        None,
    )
    .await;
    let (t, rg) = rigel(
        &mut s,
        "run_request",
        json!({"path": "bench/order.req.toml"}),
    )
    .await;
    assert!(t.contains("does not exist"));
    rows.push(Row {
        task: "5. Debug a 500 error (small body)",
        curl_bytes: curl,
        rigel_bytes: rg,
        curl_secret: false,
        rigel_secret: false,
    });

    // One-time cost of the tool definitions in the system prompt.
    let defs = serde_json::to_string(&s.client.list_tools(Default::default()).await.unwrap().tools)
        .unwrap()
        .len();

    let tok = |b: usize| b.div_ceil(4);
    println!(
        "\n| Task | curl -i bytes | curl tokens | Rigel bytes | Rigel tokens | Saved | Secret in context (curl / Rigel) |"
    );
    println!("|---|---:|---:|---:|---:|---:|---|");
    for r in &rows {
        let saved = 100.0 - 100.0 * r.rigel_bytes as f64 / r.curl_bytes as f64;
        println!(
            "| {} | {} | {} | {} | {} | {:.1}% | {} / {} |",
            r.task,
            r.curl_bytes,
            tok(r.curl_bytes),
            r.rigel_bytes,
            tok(r.rigel_bytes),
            saved,
            if r.curl_secret { "yes" } else { "no" },
            if r.rigel_secret { "yes" } else { "no" },
        );
    }
    println!(
        "\nOne-time tool definitions: {defs} bytes (~{} tokens)",
        tok(defs)
    );

    // Large responses must shrink by at least 95%; the secret never reaches the model.
    for r in &rows[..2] {
        assert!(r.rigel_bytes * 20 < r.curl_bytes, "{}", r.task);
    }
    assert!(rows[3].rigel_bytes * 20 < rows[3].curl_bytes);
    assert!(rows[2].curl_secret && !rows[2].rigel_secret);
}
