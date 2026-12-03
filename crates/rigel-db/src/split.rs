//! Dialect-aware splitting of a SQL script into single statements.
//!
//! Respects quoted strings and identifiers, comments, Postgres dollar quoting and
//! `CREATE TRIGGER ... BEGIN ... END` bodies. Statements that hold only comments or
//! whitespace are dropped. The terminating `;` is not included.

use crate::classify::Dialect;

/// Split `sql` into statements for `dialect`.
pub fn split_statements(sql: &str, dialect: Dialect) -> Vec<String> {
    let c: Vec<char> = sql.chars().collect();
    let pg = matches!(dialect, Dialect::Postgres | Dialect::Generic);
    let my = matches!(dialect, Dialect::MySql);
    let bracket = matches!(dialect, Dialect::MsSql | Dialect::Sqlite);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut has_content = false;
    // First words of the current statement, and BEGIN/CASE ... END depth inside a trigger.
    let mut words: Vec<String> = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;

    while i < c.len() {
        let ch = c[i];
        if (ch == '-' && c.get(i + 1) == Some(&'-')) || (ch == '#' && my) {
            while i < c.len() && c[i] != '\n' {
                cur.push(c[i]);
                i += 1;
            }
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            let mut nest = 0;
            while i < c.len() {
                if c[i] == '/' && c.get(i + 1) == Some(&'*') {
                    nest += 1;
                    cur.push_str("/*");
                    i += 2;
                } else if c[i] == '*' && c.get(i + 1) == Some(&'/') {
                    nest -= 1;
                    cur.push_str("*/");
                    i += 2;
                    if nest == 0 || !pg {
                        break;
                    }
                } else {
                    cur.push(c[i]);
                    i += 1;
                }
            }
        } else if ch == '\'' || ch == '"' || ch == '`' {
            has_content = true;
            let prev_is_e = i > 0 && matches!(c[i - 1], 'e' | 'E') && pg && ch == '\'';
            let backslash = (my && ch != '`') || prev_is_e;
            cur.push(ch);
            i += 1;
            while i < c.len() {
                if backslash && c[i] == '\\' && i + 1 < c.len() {
                    cur.push(c[i]);
                    cur.push(c[i + 1]);
                    i += 2;
                } else if c[i] == ch {
                    cur.push(ch);
                    i += 1;
                    if c.get(i) == Some(&ch) {
                        cur.push(ch);
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    cur.push(c[i]);
                    i += 1;
                }
            }
        } else if ch == '[' && bracket {
            has_content = true;
            while i < c.len() {
                cur.push(c[i]);
                i += 1;
                if c[i - 1] == ']' {
                    if c.get(i) == Some(&']') {
                        cur.push(']');
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
        } else if ch == '$' && pg {
            has_content = true;
            let mut j = i + 1;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') {
                j += 1;
            }
            let is_tag = j < c.len() && c[j] == '$' && !(j > i + 1 && c[i + 1].is_ascii_digit());
            if is_tag {
                let tag = &c[i..=j];
                let mut end = c.len();
                let mut k = j + 1;
                while k + tag.len() <= c.len() {
                    if c[k..k + tag.len()] == *tag {
                        end = k + tag.len();
                        break;
                    }
                    k += 1;
                }
                cur.extend(&c[i..end]);
                i = end;
            } else {
                cur.push(ch);
                i += 1;
            }
        } else if ch == ';' {
            i += 1;
            if depth > 0 {
                // Inside a trigger body.
                cur.push(ch);
            } else {
                if has_content {
                    out.push(cur.trim().to_owned());
                }
                cur.clear();
                has_content = false;
                words.clear();
            }
        } else if ch.is_alphabetic() || ch == '_' {
            has_content = true;
            let s = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_' || c[i] == '$') {
                i += 1;
            }
            let w: String = c[s..i].iter().collect::<String>().to_lowercase();
            cur.extend(&c[s..i]);
            if words.len() < 8 {
                words.push(w.clone());
            }
            let trigger = words.first().is_some_and(|f| f == "create")
                && words.iter().any(|x| x == "trigger");
            if trigger {
                match w.as_str() {
                    "begin" => depth += 1,
                    "case" if depth > 0 => depth += 1,
                    "end" if depth > 0 => depth -= 1,
                    _ => {}
                }
            }
        } else {
            if !ch.is_whitespace() {
                has_content = true;
            }
            cur.push(ch);
            i += 1;
        }
    }
    if has_content {
        out.push(cur.trim().to_owned());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_plain_statements_and_drops_empties() {
        let v = split_statements("SELECT 1;; select 2 ;  -- tail\n", Dialect::Sqlite);
        assert_eq!(v, vec!["SELECT 1", "select 2"]);
    }

    #[test]
    fn respects_quotes_and_comments() {
        let sql = "INSERT INTO t VALUES ('a;b', \"c;d\"); -- x;y\nSELECT /* ; */ 1;";
        let v = split_statements(sql, Dialect::Sqlite);
        assert_eq!(v.len(), 2, "{v:?}");
        assert!(v[0].contains("'a;b'"));
        assert!(v[1].contains("/* ; */"));
    }

    #[test]
    fn doubled_quotes_do_not_end_a_string() {
        let v = split_statements("SELECT 'it''s; ok'; SELECT 2", Dialect::Sqlite);
        assert_eq!(v, vec!["SELECT 'it''s; ok'", "SELECT 2"]);
    }

    #[test]
    fn postgres_dollar_quoting() {
        let sql = "CREATE FUNCTION f() RETURNS int AS $body$ BEGIN RETURN 1; END; $body$ LANGUAGE plpgsql; SELECT f();";
        let v = split_statements(sql, Dialect::Postgres);
        assert_eq!(v.len(), 2, "{v:?}");
        assert!(v[0].ends_with("plpgsql"));
        assert_eq!(v[1], "SELECT f()");
        assert_eq!(
            split_statements("SELECT $1; SELECT $2", Dialect::Postgres).len(),
            2
        );
    }

    #[test]
    fn sqlite_trigger_body_stays_whole() {
        let sql = "CREATE TABLE a(x); \
            CREATE TRIGGER trg AFTER INSERT ON a BEGIN \
              UPDATE a SET x = CASE WHEN x > 1 THEN 1 ELSE 2 END; \
              INSERT INTO log VALUES (1); \
            END; \
            INSERT INTO a VALUES (5);";
        let v = split_statements(sql, Dialect::Sqlite);
        assert_eq!(v.len(), 3, "{v:?}");
        assert!(v[1].starts_with("CREATE TRIGGER") && v[1].ends_with("END"));
        assert_eq!(v[2], "INSERT INTO a VALUES (5)");
    }

    #[test]
    fn mysql_backslash_escape() {
        let v = split_statements(r"SELECT 'a\'; b'; SELECT 2", Dialect::MySql);
        assert_eq!(v.len(), 2, "{v:?}");
    }

    #[test]
    fn comment_only_script_is_empty() {
        assert!(split_statements("-- nothing\n/* x */ ;", Dialect::Sqlite).is_empty());
    }
}
