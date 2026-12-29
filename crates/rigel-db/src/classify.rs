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

/// The first word of `sql`, upper-cased, read by the classifier's own lexer (so comments
/// are skipped exactly as it skips them); empty when the first token is not a word.
pub(crate) fn first_word(sql: &str, dialect: Dialect) -> String {
    match lex(sql, dialect).as_deref() {
        Some([Tok::Word(w), ..]) => w.to_ascii_uppercase(),
        _ => String::new(),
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
    // SQL Server statements that write or change state; T-SQL needs no `;` between
    // statements, so `SELECT 1 DENY ...` is two statements.
    "DENY",
    "DBCC",
    "DISABLE",
    "ENABLE",
    "UPDATETEXT",
    "WRITETEXT",
    "RECEIVE",
    "SEND",
    "BULK",
    "RECONFIGURE",
    "CHECKPOINT",
    "SETUSER",
    "REVERT",
    "OPENQUERY",
    "OPENROWSET",
    "OPENDATASOURCE",
];

/// Functions with side effects that a `SELECT` can call: changing session settings
/// (Postgres `set_config` can switch the read-only session off), ending other sessions,
/// writing through another connection, files, sequences or replication state. Matched
/// as bare or quoted names, and `xp_` / `sp_` procedures (SQL Server) by prefix.
const WRITE_FUNCTIONS: &[&str] = &[
    "SET_CONFIG",
    "PG_TERMINATE_BACKEND",
    "PG_CANCEL_BACKEND",
    "PG_RELOAD_CONF",
    "PG_ROTATE_LOGFILE",
    "PG_SWITCH_WAL",
    "PG_PROMOTE",
    "PG_CREATE_RESTORE_POINT",
    "PG_FILE_WRITE",
    "PG_FILE_RENAME",
    "PG_FILE_UNLINK",
    "PG_LOGICAL_EMIT_MESSAGE",
    "PG_NOTIFY",
    "PG_CREATE_LOGICAL_REPLICATION_SLOT",
    "PG_CREATE_PHYSICAL_REPLICATION_SLOT",
    "PG_DROP_REPLICATION_SLOT",
    "DBLINK",
    "DBLINK_EXEC",
    "DBLINK_CONNECT",
    "DBLINK_SEND_QUERY",
    "LO_IMPORT",
    "LO_EXPORT",
    "LO_UNLINK",
    "LO_CREATE",
    "LO_PUT",
    "LO_FROM_BYTEA",
    "NEXTVAL",
    "SETVAL",
];

fn is_write_function(name: &str) -> bool {
    WRITE_FUNCTIONS.contains(&name) || name.starts_with("XP_") || name.starts_with("SP_")
}
const READ_STARTERS: &[&str] = &[
    "SELECT", "WITH", "SHOW", "EXPLAIN", "DESCRIBE", "DESC", "VALUES", "TABLE", "PRAGMA",
];

#[derive(Debug)]
enum Tok {
    Word(String),
    /// A quoted identifier (`"x"`, `` `x` ``, `[x]`), uppercased: checked against
    /// [`WRITE_FUNCTIONS`] only, so quoting a function name cannot hide it.
    Quoted(String),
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
        } else if (ch == '-'
            && next == Some('-')
            // MySQL/MariaDB start a comment only at `--` followed by an ASCII space or
            // control character, or the end: `a--1` is `a - -1` and `--\u{3000}x` is not a
            // comment either (RIGEL-AUDIT-063). `Generic` is classified both ways.
            && (!my || c.get(i + 2).is_none_or(|n| n.is_ascii_whitespace() || n.is_ascii_control())))
            || (ch == '#' && my)
        {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/'
            && next == Some('*')
            && matches!(d, Dialect::MySql | Dialect::Generic)
            && matches!(
                (c.get(i + 2), c.get(i + 3)),
                (Some('!'), _) | (Some('M'), Some('!'))
            )
        {
            // MySQL/MariaDB executable comment `/*! ... */` / `/*M! ... */`: the server runs
            // its contents, so lex them as code (the closing `*/` becomes punctuation).
            i += if c[i + 2] == '!' { 3 } else { 4 };
            while i < c.len() && c[i].is_ascii_digit() {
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
            let start = i;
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
            // Identifiers only: `'..'` is always a string, and so is `".."` in MySQL.
            if q == '`' || (q == '"' && !my) {
                let name: String = c[start..i - 1].iter().collect();
                out.push(Tok::Quoted(name.to_uppercase()));
            }
        } else if ch == '[' && ms {
            // [quoted identifier] (MSSQL/SQLite); `]]` escapes.
            i += 1;
            let start = i;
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
            let name: String = c[start..i - 1].iter().collect();
            out.push(Tok::Quoted(name.to_uppercase()));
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

/// Classify `sql` for `dialect`. The unknown dialect takes the stricter of its own reading
/// and MySQL's, since the two disagree on where a `--` comment starts.
pub fn classify(sql: &str, dialect: Dialect) -> SqlClass {
    if dialect == Dialect::Generic {
        let generic = classify_as(sql, Dialect::Generic);
        return match generic {
            SqlClass::ReadOnly => classify_as(sql, Dialect::MySql),
            w => w,
        };
    }
    classify_as(sql, dialect)
}

fn classify_as(sql: &str, dialect: Dialect) -> SqlClass {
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
        match t {
            Tok::Word(w) if WRITE_WORDS.contains(&w.as_str()) => {
                return SqlClass::Write(format!("contains `{}`", w.to_lowercase()));
            }
            Tok::Word(w) | Tok::Quoted(w) if is_write_function(w) => {
                return SqlClass::Write(format!("calls `{}`", w.to_lowercase()));
            }
            _ => {}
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

    /// Write paths found by the 2026-12-04 audit (SEC/DB read-only bypasses).
    #[test]
    fn audit_bypasses_are_writes() {
        let ms = [
            "SELECT 1 DENY SELECT ON t TO public",
            "SELECT 1 DBCC FREEPROCCACHE",
            "SELECT 1 DISABLE TRIGGER ALL ON t",
            "SELECT * FROM OPENQUERY(srv, 'DELETE FROM t')",
            "SELECT * FROM OPENROWSET('SQLNCLI', 'x', 'DELETE FROM t')",
            "SELECT 1 RECONFIGURE",
            "SELECT [xp_cmdshell]",
            "SELECT 1 FROM t WHERE dbo.sp_x(1) = 1",
        ];
        for sql in ms {
            assert!(!ro(sql, Dialect::MsSql), "{sql}");
            assert!(!ro(sql, Dialect::Generic), "{sql}");
        }
        let pg = [
            "SELECT set_config('default_transaction_read_only', 'off', false)",
            "SELECT pg_catalog.set_config('transaction_read_only', 'off', true)",
            "SELECT \"set_config\"('default_transaction_read_only', 'off', false)",
            "SELECT pg_terminate_backend(123)",
            "SELECT dblink_exec('host=x', 'DELETE FROM t')",
            "SELECT lo_export(1, '/tmp/x')",
            "SELECT nextval('s')",
        ];
        for sql in pg {
            assert!(!ro(sql, Dialect::Postgres), "{sql}");
        }
        for sql in [
            "SELECT 1 /*! ; DELETE FROM t */",
            "SELECT /*!50000 1, (DELETE FROM t) */ 2",
            "SELECT 1 /*M! , SLEEP(0) */ INTO OUTFILE '/tmp/x'",
        ] {
            assert!(!ro(sql, Dialect::MySql), "{sql}");
        }
        // Ordinary comments and quoted column names stay readable.
        assert!(ro(
            "SELECT /* note: delete later */ \"name\" FROM t",
            Dialect::Postgres
        ));
        assert!(ro("SELECT [name] FROM t", Dialect::MsSql));
        assert!(ro("SELECT `name` FROM t /* plain */", Dialect::MySql));
        assert!(ro(
            "SELECT id FROM t WHERE tag = \"sp_report\"",
            Dialect::MySql
        ));
        assert!(!ro("SELECT `xp_cmdshell`", Dialect::MySql));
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
    fn mysql_double_dash_needs_whitespace_to_start_a_comment() {
        // RIGEL-AUDIT-063: `a--1` is arithmetic in MySQL, so what follows is code.
        assert!(classify("SELECT a--1 INTO OUTFILE '/tmp/x' FROM t", Dialect::MySql).is_write());
        assert!(classify("SELECT a--1 INTO OUTFILE '/tmp/x' FROM t", Dialect::Generic).is_write());
        assert_eq!(
            classify("SELECT 1-- note\n", Dialect::MySql),
            SqlClass::ReadOnly
        );
        assert_eq!(
            classify("SELECT 1 --\n", Dialect::MySql),
            SqlClass::ReadOnly
        );
        assert_eq!(classify("SELECT 1 --", Dialect::MySql), SqlClass::ReadOnly);
        // Unicode spaces do not start a MySQL comment.
        for sp in ['\u{3000}', '\u{a0}', '\u{85}'] {
            let q = format!("SELECT 1 FROM t WHERE 1--{sp}x INTO OUTFILE '/tmp/x'");
            assert!(classify(&q, Dialect::MySql).is_write(), "{q:?}");
        }
        // The unknown dialect stays the stricter reading: both comment rules.
        let q = "SELECT 1 --'\n; DELETE FROM t; SELECT 1 --'";
        assert!(classify(q, Dialect::Generic).is_write());
        assert!(classify(q, Dialect::Postgres).is_write());
        // Postgres keeps `--x` as a comment.
        assert_eq!(
            classify("SELECT 1 --x DELETE\n", Dialect::Postgres),
            SqlClass::ReadOnly
        );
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
