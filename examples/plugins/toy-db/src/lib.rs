//! Toy in-memory database driver (`kind = "toydb"`).
//!
//! Statements: `SELECT <n>` streams `n` rows of `(id, label)`; `SELECT version`
//! returns one row; `INSERT ...` counts as one affected row. Any other
//! statement is an error. Shows the whole `db-driver` contract in ~100 lines.
wit_bindgen::generate!({ path: "../../../crates/rigel-plugin/wit", world: "database-driver" });

use exports::rigel::plugin::db_driver::Guest;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;

struct Cursor {
    columns: Value,
    rows: Vec<Value>,
    pos: usize,
}

#[derive(Default)]
struct State {
    next: u32,
    conns: HashMap<u32, String>,
    cursors: HashMap<u32, Cursor>,
}

thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

struct Toy;

fn int(i: i64) -> Value {
    json!({"type": "int", "value": i})
}
fn text(s: &str) -> Value {
    json!({"type": "text", "value": s})
}

impl Guest for Toy {
    fn kind() -> String {
        "toydb".into()
    }

    fn connect(spec: String) -> Result<u32, String> {
        let spec: Value = serde_json::from_str(&spec).map_err(|e| e.to_string())?;
        let db = spec["database"].as_str().unwrap_or("main").to_owned();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.next += 1;
            let id = s.next;
            s.conns.insert(id, db);
            Ok(id)
        })
    }

    fn query(conn: u32, sql: String, _params: String, max_rows: u32) -> Result<u32, String> {
        let arg = sql
            .trim()
            .strip_prefix("SELECT ")
            .ok_or("only SELECT is supported")?
            .trim();
        let (columns, rows) = if arg == "version" {
            (
                json!([{"name": "version", "type_name": "TEXT"}]),
                vec![json!([text("toydb 0.1")])],
            )
        } else {
            let n: u32 = arg.parse().map_err(|_| format!("bad row count `{arg}`"))?;
            (
                json!([{"name": "id", "type_name": "INT"}, {"name": "label", "type_name": "TEXT"}]),
                (0..n.min(max_rows))
                    .map(|i| json!([int(i64::from(i)), text(&format!("row-{i}"))]))
                    .collect(),
            )
        };
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if !s.conns.contains_key(&conn) {
                return Err("no such connection".to_string());
            }
            s.next += 1;
            let id = s.next;
            s.cursors.insert(id, Cursor { columns, rows, pos: 0 });
            Ok(id)
        })
    }

    fn columns(cursor: u32) -> Result<String, String> {
        STATE.with(|s| {
            s.borrow()
                .cursors
                .get(&cursor)
                .map(|c| c.columns.to_string())
                .ok_or("no such cursor".into())
        })
    }

    fn next_batch(cursor: u32, max: u32) -> Result<String, String> {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let c = s.cursors.get_mut(&cursor).ok_or("no such cursor")?;
            let end = (c.pos + max as usize).min(c.rows.len());
            let batch = c.rows[c.pos..end].to_vec();
            c.pos = end;
            Ok(Value::Array(batch).to_string())
        })
    }

    fn execute(_conn: u32, sql: String, _params: String) -> Result<u64, String> {
        if sql.trim().starts_with("INSERT") {
            Ok(1)
        } else {
            Err("only INSERT is supported".into())
        }
    }

    fn schema(conn: u32) -> Result<String, String> {
        let db = STATE
            .with(|s| s.borrow().conns.get(&conn).cloned())
            .ok_or("no such connection")?;
        Ok(json!({
            "databases": [db],
            "schemas": [{"name": "main", "tables": [{
                "name": "numbers", "kind": "table",
                "columns": [
                    {"name": "id", "data_type": "INT", "nullable": false, "primary_key": true, "default": null},
                    {"name": "label", "data_type": "TEXT", "nullable": false, "primary_key": false, "default": null}
                ],
                "indexes": []
            }]}]
        })
        .to_string())
    }

    fn cancel(_conn: u32) -> Result<(), String> {
        Ok(())
    }

    fn ping(conn: u32) -> Result<(), String> {
        STATE.with(|s| {
            s.borrow()
                .conns
                .contains_key(&conn)
                .then_some(())
                .ok_or("no such connection".into())
        })
    }

    fn close(conn: u32) -> Result<(), String> {
        STATE.with(|s| s.borrow_mut().conns.remove(&conn));
        Ok(())
    }
}

export!(Toy);
