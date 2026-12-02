//! Conservative SQL write classifier.
//!
//! A statement is `ReadOnly` only if it is a single statement, starts with a read keyword,
//! and no write keyword appears anywhere outside comments, strings and quoted identifiers
//! (so `WITH x AS (DELETE ... RETURNING *) SELECT ...` is a write). Anything the scanner
//! cannot make sense of (unterminated strings or comments) is treated as a write.
//!
//! This is a safety net, not a security boundary: Postgres and MySQL sessions are also
//! opened in read-only mode and SQLite files are opened read-only when writes are off.

/// SQL dialect, which decides lexical details (escapes, comment styles, dollar quoting).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// PostgreSQL.
    Postgres,
    /// MySQL / MariaDB.
    MySql,
    /// SQLite.
    Sqlite,
    /// Microsoft SQL Server.
    MsSql,
    /// Unknown: the union of every dialect's quirks, as conservatively as possible.
    Generic,
}

impl Dialect {
    /// Dialect for a connection `kind`.
    pub fn for_kind(kind: &str) -> Self {
        match kind {
            "postgres" | "postgresql" => Dialect::Postgres,
            "mysql" | "mariadb" => Dialect::MySql,
            "sqlite" => Dialect::Sqlite,
            "mssql" | "sqlserver" => Dialect::MsSql,
            _ => Dialect::Generic,
        }
    }
}

/// Result of classifying a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlClass {
    /// Only reads.
    ReadOnly,
    /// May write; the string says why.
    Write(String),
}

impl SqlClass {
    /// True for [`SqlClass::Write`].
    pub fn is_write(&self) -> bool {
        matches!(self, SqlClass::Write(_))
    }
}

const WRITE_WORDS: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "UPSERT",
    "REPLACE",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "GRANT",
    "REVOKE",
    "COPY",
    "CALL",
    "DO",
    "EXEC",
    "EXECUTE",
    "INTO",
    "RENAME",
    "VACUUM",
    "REINDEX",
    "CLUSTER",
    "REFRESH",
    "ATTACH",
    "DETACH",
    "LOCK",
    "LOAD",
    "IMPORT",
    "COMMENT",
    "SECURITY",
    "OPTIMIZE",
    "ANALYZE",
    "SET",
    "RESET",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "START",
    "SAVEPOINT",
    "RELEASE",
    "PREPARE",
    "DEALLOCATE",
    "LISTEN",
    "NOTIFY",
    "UNLISTEN",
    "KILL",
    "SHUTDOWN",
    "BACKUP",
    "RESTORE",
    "USE",
];
const READ_STARTERS: &[&str] = &[
    "SELECT", "WITH", "SHOW", "EXPLAIN", "DESCRIBE", "DESC", "VALUES", "TABLE", "PRAGMA",
];

#[derive(Debug)]
enum Tok {
    Word(String),
    Semi,
    Other(char),
}

/// Lex `sql` into top-level tokens. `None` if a string or comment is unterminated.
fn lex(sql: &str, d: Dialect) -> Option<Vec<Tok>> {
    let c: Vec<char> = sql.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    // `Generic` enables none of the dialect quirks that hide text, so it errs towards
    // seeing more code (and therefore refusing more).
    let pg = d == Dialect::Postgres;
    let my = d == Dialect::MySql;
    let ms = matches!(d, Dialect::MsSql | Dialect::Sqlite);
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if ch.is_whitespace() {
            i += 1;
        } else if (ch == '-' && next == Some('-')) || (ch == '#' && my) {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && next == Some('*') {
            // Postgres and MSSQL nest block comments; the others end at the first `*/`.
            let nest = matches!(d, Dialect::Postgres | Dialect::MsSql);
            let mut depth = 1;
            i += 2;
            while depth > 0 {
                if i + 1 >= c.len() {
                    return None;
                }
                if c[i] == '*' && c[i + 1] == '/' {
                    depth -= 1;
                    i += 2;
                } else if nest && c[i] == '/' && c[i + 1] == '*' {
                    depth += 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else if ch == '\'' || ch == '"' || ch == '`' {
            // `E'..'` (Postgres), and MySQL strings, honour backslash escapes.
            let prev_is_e = i > 0
                && matches!(c[i - 1], 'e' | 'E')
                && (i < 2 || !(c[i - 2].is_alphanumeric() || c[i - 2] == '_'));
            let backslash = (my && ch != '`') || (pg && ch == '\'' && prev_is_e);
            let q = ch;
            i += 1;
            loop {
                if i >= c.len() {
                    return None;
                }
                if backslash && c[i] == '\\' {
                    i += 2;
                } else if c[i] == q {
                    if c.get(i + 1) == Some(&q) {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if ch == '[' && ms {
            // [quoted identifier] (MSSQL/SQLite); `]]` escapes.
            i += 1;
            loop {
                if i >= c.len() {
                    return None;
                }
                if c[i] == ']' {
                    if c.get(i + 1) == Some(&']') {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if ch == '$' && pg {
            // $tag$ ... $tag$ dollar quoting
            let mut j = i + 1;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') {
                j += 1;
            }
            if j < c.len() && c[j] == '$' && !(j > i + 1 && c[i + 1].is_ascii_digit()) {
                let tag: String = c[i..=j].iter().collect();
                let mut k = j + 1;
                let mut found = false;
                while k < c.len() {
                    if c[k] == '$' {
                        let end = (k + tag.chars().count()).min(c.len());
                        let cand: String = c[k..end].iter().collect();
                        if cand == tag {
                            i = end;
                            found = true;
                            break;
                        }
                    }
                    k += 1;
                }
                if !found {
                    return None;
                }
            } else {
                // `$1` parameter or stray `$`
                i += 1;
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
            }
        } else if ch == ';' {
            out.push(Tok::Semi);
            i += 1;
        } else if ch.is_alphabetic() || ch == '_' {
            let s = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_' || c[i] == '$') {
                i += 1;
            }
            out.push(Tok::Word(c[s..i].iter().collect::<String>().to_uppercase()));
        } else {
            out.push(Tok::Other(ch));
            i += 1;
        }
    }
    Some(out)
}

/// Classify `sql` for `dialect`.
pub fn classify(sql: &str, dialect: Dialect) -> SqlClass {
    let Some(tokens) = lex(sql, dialect) else {
        return SqlClass::Write("unterminated string or comment".into());
    };
    // split into statements on top-level `;`
    let mut statements: Vec<&[Tok]> = Vec::new();
    let mut start = 0;
    for (i, t) in tokens.iter().enumerate() {
        if matches!(t, Tok::Semi) {
            if i > start {
                statements.push(&tokens[start..i]);
            }
            start = i + 1;
        }
    }
    if start < tokens.len() {
        statements.push(&tokens[start..]);
    }
    if statements.is_empty() {
        return SqlClass::Write("empty statement".into());
    }
    if statements.len() > 1 {
        return SqlClass::Write("multiple statements".into());
    }
    let stmt = statements[0];
    let first = stmt.iter().find_map(|t| match t {
        Tok::Word(w) => Some(w.as_str()),
        _ => None,
    });
    // a leading `(` is fine: `(SELECT 1) UNION ...`
    let starts_read = match stmt.first() {
        Some(Tok::Other('(')) => true,
        _ => first.is_some_and(|w| READ_STARTERS.contains(&w)),
    };
    if !starts_read {
        return SqlClass::Write(format!(
            "statement starts with `{}`",
            first.unwrap_or("?").to_lowercase()
        ));
    }
    for t in stmt {
        if let Tok::Word(w) = t
            && WRITE_WORDS.contains(&w.as_str())
        {
            return SqlClass::Write(format!("contains `{}`", w.to_lowercase()));
        }
    }
    // `PRAGMA name = value` writes.
    if first == Some("PRAGMA") && stmt.iter().any(|t| matches!(t, Tok::Other('='))) {
        return SqlClass::Write("PRAGMA assignment".into());
    }
    SqlClass::ReadOnly
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ro(sql: &str, d: Dialect) -> bool {
        !classify(sql, d).is_write()
    }

    #[test]
    fn plain_reads() {
        for sql in [
            "SELECT 1",
            "select * from users where id = $1;",
            "  \n SELECT a FROM t -- trailing",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "(SELECT 1) UNION (SELECT 2)",
            "SHOW TABLES",
            "EXPLAIN SELECT * FROM t",
            "VALUES (1),(2)",
            "PRAGMA table_info(users)",
            "SELECT created_at, updated_at FROM t",
        ] {
            assert!(ro(sql, Dialect::Generic), "{sql}");
        }
    }

    #[test]
    fn plain_writes() {
        for sql in [
            "INSERT INTO t VALUES (1)",
            "update t set a = 1",
            "DELETE FROM t",
            "MERGE INTO t USING s ON 1=1 WHEN MATCHED THEN DELETE",
            "CREATE TABLE t (a int)",
            "ALTER TABLE t ADD c int",
            "DROP TABLE t",
            "TRUNCATE t",
            "GRANT ALL ON t TO u",
            "REVOKE ALL ON t FROM u",
            "COPY t FROM '/tmp/x'",
            "CALL proc()",
            "DO $$ BEGIN END $$",
            "EXEC sp_who",
            "REPLACE INTO t VALUES (1)",
            "SET default_transaction_read_only = off",
            "BEGIN",
            "SELECT * INTO newt FROM t",
            "EXPLAIN ANALYZE DELETE FROM t",
            "PRAGMA journal_mode = WAL",
            "",
            "   ;  ",
        ] {
            assert!(classify(sql, Dialect::Generic).is_write(), "{sql}");
        }
    }

    #[test]
    fn cte_with_write_is_a_write() {
        assert!(
            classify(
                "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
                Dialect::Postgres
            )
            .is_write()
        );
        assert!(
            classify(
                "with i as (insert into t values (1) returning id) select * from i",
                Dialect::Postgres
            )
            .is_write()
        );
    }

    #[test]
    fn multi_statement_is_refused() {
        assert!(classify("SELECT 1; SELECT 2", Dialect::Generic).is_write());
        assert!(classify("SELECT 1; DROP TABLE t", Dialect::Generic).is_write());
        assert!(ro("SELECT 1;", Dialect::Generic));
        assert!(ro("SELECT 1;;  ", Dialect::Generic));
    }

    #[test]
    fn keywords_in_strings_comments_and_identifiers_are_ignored() {
        assert!(ro("SELECT 'DROP TABLE t; DELETE'", Dialect::Postgres));
        assert!(ro("SELECT 'it''s; DELETE'", Dialect::Postgres));
        assert!(ro("SELECT \"delete\" FROM t", Dialect::Postgres));
        assert!(ro("SELECT `drop` FROM t", Dialect::MySql));
        assert!(ro("SELECT [update] FROM t", Dialect::MsSql));
        assert!(ro("SELECT 1 /* DROP TABLE t */", Dialect::Generic));
        assert!(ro(
            "SELECT 1 /* a /* nested */ DELETE */",
            Dialect::Postgres
        ));
        assert!(ro("SELECT 1 -- ; DROP TABLE t", Dialect::Generic));
        assert!(ro("SELECT $$; DROP TABLE t$$", Dialect::Postgres));
        assert!(ro("SELECT $tag$ DELETE $tag$", Dialect::Postgres));
        assert!(ro("SELECT 1 # DROP", Dialect::MySql));
    }

    #[test]
    fn comments_cannot_hide_a_write() {
        assert!(classify("SELECT 1 /* x */; /* y */ DROP TABLE t", Dialect::Generic).is_write());
        assert!(classify("/* c */ DELETE FROM t", Dialect::Generic).is_write());
        assert!(classify("-- c\nDELETE FROM t", Dialect::Generic).is_write());
        assert!(classify("SELECT 1 /* unterminated DROP", Dialect::Generic).is_write());
        // `#` is not a comment outside MySQL
        assert!(classify("SELECT 1 # x\n; DROP TABLE t", Dialect::Postgres).is_write());
    }

    #[test]
    fn escapes_follow_the_dialect() {
        // MySQL: backslash escapes the quote, so the string runs to the end.
        assert!(ro(r"SELECT 'a\'; DROP TABLE t; --'", Dialect::MySql));
        // Postgres: the same text closes the string at `\'`, exposing DROP.
        assert!(classify(r"SELECT 'a\'; DROP TABLE t; --'", Dialect::Postgres).is_write());
        // Postgres E'' strings do honour backslash.
        assert!(ro(r"SELECT E'a\'; DROP TABLE t; --'", Dialect::Postgres));
        // Unknown dialect: the exposed reading wins.
        assert!(classify(r"SELECT 'a\'; DROP TABLE t; --'", Dialect::Generic).is_write());
    }

    #[test]
    fn unterminated_things_are_writes() {
        assert!(classify("SELECT 'abc", Dialect::Generic).is_write());
        assert!(classify("SELECT $$ abc", Dialect::Postgres).is_write());
    }

    #[test]
    fn select_for_update_and_locking_are_refused() {
        assert!(classify("SELECT * FROM t FOR UPDATE", Dialect::Postgres).is_write());
        assert!(classify("LOCK TABLE t", Dialect::Postgres).is_write());
    }
}
