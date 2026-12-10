//! Dialect-aware splitting of a SQL script into single statements.
//!
//! Respects quoted strings and identifiers, comments, Postgres dollar quoting and
//! `CREATE TRIGGER ... BEGIN ... END` bodies, the MySQL client's `DELIMITER` directive and
//! SQL Server `GO` batch separators. Statements that hold only comments or whitespace are
//! dropped. The terminator is not included.

use crate::classify::Dialect;

/// Split `sql` into statements for `dialect`.
pub fn split_statements(sql: &str, dialect: Dialect) -> Vec<String> {
    let c: Vec<char> = sql.chars().collect();
    let pg = matches!(dialect, Dialect::Postgres | Dialect::Generic);
    let my = matches!(dialect, Dialect::MySql);
    let bracket = matches!(dialect, Dialect::MsSql | Dialect::Sqlite);
    // A SQL Server script with `GO` lines runs batch by batch (procedures hold `;`).
    let go_batches = matches!(dialect, Dialect::MsSql)
        && sql.lines().any(|l| l.trim().eq_ignore_ascii_case("go"));
    // The MySQL client's `DELIMITER` directive sets the current terminator.
    let mut delim: Vec<char> = vec![';'];
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut has_content = false;
    // First words of the current statement, and BEGIN/CASE ... END depth inside a trigger.
    let mut words: Vec<String> = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;

    while i < c.len() {
        let ch = c[i];
        // Client directives on a line of their own: `DELIMITER x` (MySQL), `GO` (SQL Server).
        if (my || go_batches) && (i == 0 || c[i - 1] == '\n') {
            let (word, rest) = line_word(&c, i);
            let eol = c[i..]
                .iter()
                .position(|&x| x == '\n')
                .map_or(c.len(), |p| i + p);
            let tail: String = c[rest.min(eol)..eol].iter().collect();
            let tail = tail.trim();
            let new_delim = (my && word.eq_ignore_ascii_case("delimiter") && !tail.is_empty())
                .then(|| tail.chars().collect::<Vec<char>>());
            let go = go_batches && word.eq_ignore_ascii_case("go") && tail.is_empty();
            if new_delim.is_some() || go {
                if has_content {
                    out.push(cur.trim().to_owned());
                }
                cur.clear();
                has_content = false;
                words.clear();
                depth = 0;
                if let Some(d) = new_delim {
                    delim = d;
                }
                i = eol;
                continue;
            }
        }
        if delim != [';'] && c[i..].starts_with(&delim) {
            i += delim.len();
            if has_content {
                out.push(cur.trim().to_owned());
            }
            cur.clear();
            has_content = false;
            words.clear();
            depth = 0;
            continue;
        }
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
            if depth > 0 || go_batches || delim != [';'] {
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
            while i < c.len()
                && (c[i].is_alphanumeric() || c[i] == '_' || c[i] == '$')
                && (delim == [';'] || !c[i..].starts_with(&delim))
            {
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

/// The letters-only word starting at `i` (after spaces), and where the text after it begins.
/// Empty when the word runs into something other than whitespace.
fn line_word(c: &[char], i: usize) -> (String, usize) {
    let mut j = i;
    while j < c.len() && (c[j] == ' ' || c[j] == '\t') {
        j += 1;
    }
    let s = j;
    while j < c.len() && c[j].is_ascii_alphabetic() {
        j += 1;
    }
    if j < c.len() && !c[j].is_whitespace() {
        return (String::new(), j);
    }
    (c[s..j].iter().collect(), j)
}

/// One statement of a script and the 1-based line it starts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptStatement {
    /// Statement text, without its terminator.
    pub sql: String,
    /// 1-based line of its first character in the script.
    pub line: usize,
}

/// Split `sql` like [`split_statements`] and note where each statement starts.
pub fn split_script(sql: &str, dialect: Dialect) -> Vec<ScriptStatement> {
    let mut pos = 0usize;
    let mut line = 1usize;
    split_statements(sql, dialect)
        .into_iter()
        .map(|s| {
            // Statements are exact, in-order slices of the script.
            let at = sql[pos..].find(&s).map_or(pos, |o| pos + o);
            line += sql[pos..at].matches('\n').count();
            let end = (at + s.len()).min(sql.len());
            // Point at the code, not at comments in front of it.
            let lead = s.len() - crate::script::strip_leading_comments(&s).len();
            let here = line + s[..lead].matches('\n').count();
            line += sql[at..end].matches('\n').count();
            pos = end;
            ScriptStatement { sql: s, line: here }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_delimiter_directive() {
        let sql = "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END$$\nDELIMITER ;\nSELECT 3;\n";
        let v = split_statements(sql, Dialect::MySql);
        assert_eq!(
            v,
            vec![
                "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
                "SELECT 3"
            ]
        );
        // Not a directive inside a statement: a column named delimiter is plain SQL.
        let v = split_statements("SELECT delimiter FROM t; SELECT 1", Dialect::MySql);
        assert_eq!(v.len(), 2, "{v:?}");
    }

    #[test]
    fn mssql_go_batches() {
        let sql = "CREATE PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END\nGO\nSELECT 3\ngo\n";
        let v = split_statements(sql, Dialect::MsSql);
        assert_eq!(
            v,
            vec![
                "CREATE PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END",
                "SELECT 3"
            ]
        );
        // Without GO lines, `;` separates as usual.
        assert_eq!(
            split_statements("SELECT 1; SELECT 2", Dialect::MsSql).len(),
            2
        );
    }

    #[test]
    fn dollar_quotes_hide_semicolons_and_comment_markers() {
        let sql = "DO $$ BEGIN RAISE NOTICE 'a;b -- c'; END $$;\n-- note; here\nSELECT $tag$ ; /* x */ $tag$;";
        let v = split_statements(sql, Dialect::Postgres);
        assert_eq!(v.len(), 2, "{v:?}");
        assert!(v[0].starts_with("DO $$") && v[0].ends_with("END $$"));
    }

    #[test]
    fn script_statements_know_their_line() {
        let sql =
            "-- seed\nCREATE TABLE t(x);\n\nINSERT INTO t VALUES (1),\n  (2);\nSELECT * FROM t;";
        let v = split_script(sql, Dialect::Sqlite);
        let lines: Vec<usize> = v.iter().map(|s| s.line).collect();
        assert_eq!(lines, vec![2, 4, 6]);
        assert!(v[0].sql.ends_with("CREATE TABLE t(x)"));
    }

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
