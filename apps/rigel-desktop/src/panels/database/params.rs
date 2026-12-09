//! Params of a query item (BUG-003): the driver's placeholder style, the `{{variables}}`
//! written into SQL text, and "Turn into a parameter", which rewrites such a variable to a
//! placeholder and adds its Params row. Pure logic, unit-tested.

/// How a driver writes positional placeholders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// `$1`, `$2` (PostgreSQL).
    Dollar,
    /// `@P1`, `@P2` (SQL Server).
    AtP,
    /// `?` in order (MySQL, SQLite).
    Question,
}

/// The placeholder style of connection kind `kind`; `None` for document stores (MongoDB,
/// Redis, DynamoDB), whose statements take `{{variables}}` escaped as JSON instead.
pub fn style(kind: &str) -> Option<Style> {
    match kind {
        "postgres" | "postgresql" | "cockroach" | "cockroachdb" => Some(Style::Dollar),
        "mssql" | "sqlserver" => Some(Style::AtP),
        "mysql" | "mariadb" | "sqlite" => Some(Style::Question),
        // No connection chosen yet: the generic `?` reading.
        "" => Some(Style::Question),
        _ => None,
    }
}

/// The placeholder of the `n`-th param (1-based).
pub fn placeholder(style: Style, n: usize) -> String {
    match style {
        Style::Dollar => format!("${n}"),
        Style::AtP => format!("@P{n}"),
        Style::Question => "?".into(),
    }
}

/// The label of Params row `n` (1-based): its placeholder, `? 1` for positional `?`.
pub fn row_label(style: Style, n: usize) -> String {
    match style {
        Style::Question => format!("? {n}"),
        s => placeholder(s, n),
    }
}

/// Byte spans of the `{{name}}` tokens of `sql` with their trimmed names, in order.
fn tokens(sql: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = sql[from..].find("{{") {
        let start = from + i;
        let Some(len) = sql[start + 2..].find("}}") else {
            break;
        };
        let end = start + 2 + len + 2;
        let name = sql[start + 2..start + 2 + len].trim();
        if !name.is_empty() && !name.contains(['{', '}']) {
            out.push((start..end, name.to_owned()));
        }
        from = end;
    }
    out
}

/// Names of the `{{variables}}` written in `sql`, first occurrence order, no repeats.
pub fn sql_variables(sql: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, n) in tokens(sql) {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// Positional `?` placeholders in `sql` before byte `at`, outside quotes and comments.
fn questions_before(sql: &str, at: usize) -> usize {
    let b = sql.as_bytes();
    let (mut i, mut n) = (0, 0);
    while i < at.min(b.len()) {
        match b[i] {
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'?' => n += 1,
            _ => {}
        }
        i += 1;
    }
    n
}

/// "Turn into a parameter": replace every `{{name}}` in `sql` (with the quotes around it,
/// `'{{name}}'` being a literal) by the driver's placeholder and add its Params row(s)
/// to `params` (`{{name}}`, resolved at run time). `$n` / `@Pn` share one row (an existing
/// `{{name}}` row is reused); each `?` gets its own row at its position. Returns the new
/// SQL, or `None` when `sql` has no such variable.
pub fn to_parameter(
    sql: &str,
    name: &str,
    style: Style,
    params: &mut Vec<String>,
) -> Option<String> {
    let value = format!("{{{{{name}}}}}");
    let mut out = sql.to_owned();
    let mut changed = false;
    while let Some((span, _)) = tokens(&out).into_iter().find(|(_, n)| n == name) {
        let b = out.as_bytes();
        let quoted =
            span.start > 0 && b[span.start - 1] == b'\'' && b.get(span.end) == Some(&b'\'');
        let span = if quoted {
            span.start - 1..span.end + 1
        } else {
            span
        };
        let ph = match style {
            Style::Question => {
                let at = questions_before(&out, span.start).min(params.len());
                params.insert(at, value.clone());
                "?".to_owned()
            }
            s => {
                let n = match params.iter().position(|p| *p == value) {
                    Some(i) => i + 1,
                    None => {
                        params.push(value.clone());
                        params.len()
                    }
                };
                placeholder(s, n)
            }
        };
        out.replace_range(span, &ph);
        changed = true;
    }
    changed.then_some(out)
}

/// The statement has a positional placeholder of `style` (outside quotes), so the Params
/// are bound to it.
pub fn has_placeholder(sql: &str, style: Style) -> bool {
    match style {
        Style::Question => questions_before(sql, sql.len()) > 0,
        Style::Dollar => has_numbered(sql, "$"),
        Style::AtP => has_numbered(sql, "@P") || has_numbered(sql, "@p"),
    }
}

fn has_numbered(sql: &str, prefix: &str) -> bool {
    sql.match_indices(prefix).any(|(i, _)| {
        sql[i + prefix.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_follow_the_driver() {
        assert_eq!(style("postgres"), Some(Style::Dollar));
        assert_eq!(style("mssql"), Some(Style::AtP));
        assert_eq!(style("sqlite"), Some(Style::Question));
        assert_eq!(style("mongodb"), None);
        assert_eq!(row_label(Style::Dollar, 2), "$2");
        assert_eq!(row_label(Style::AtP, 1), "@P1");
        assert_eq!(row_label(Style::Question, 3), "? 3");
    }

    #[test]
    fn variables_in_sql_are_listed_once() {
        let sql = "SELECT * FROM u WHERE email = {{email}} OR alt = {{ email }} AND id = {{id}}";
        assert_eq!(sql_variables(sql), ["email", "id"]);
        assert!(sql_variables("SELECT 1").is_empty());
    }

    #[test]
    fn dollar_params_share_one_row_and_quotes_go() {
        let mut p = vec!["{{tenant}}".to_owned()];
        let sql = "SELECT * FROM u WHERE t = $1 AND email = '{{email}}' OR alt = {{email}}";
        let out = to_parameter(sql, "email", Style::Dollar, &mut p).unwrap();
        assert_eq!(
            out,
            "SELECT * FROM u WHERE t = $1 AND email = $2 OR alt = $2"
        );
        assert_eq!(p, ["{{tenant}}", "{{email}}"]);
        assert!(to_parameter(&out, "email", Style::Dollar, &mut p).is_none());
    }

    #[test]
    fn question_params_get_a_row_each_in_position() {
        let mut p = vec!["{{id}}".to_owned()];
        let sql = "SELECT * FROM u WHERE email = {{email}} AND id = ?";
        let out = to_parameter(sql, "email", Style::Question, &mut p).unwrap();
        assert_eq!(out, "SELECT * FROM u WHERE email = ? AND id = ?");
        assert_eq!(p, ["{{email}}", "{{id}}"]);
        assert!(has_placeholder(&out, Style::Question));
        assert!(!has_placeholder("SELECT '?'", Style::Question));
    }

    #[test]
    fn sql_server_uses_at_p() {
        let mut p = Vec::new();
        let out = to_parameter("WHERE a = {{a}}", "a", Style::AtP, &mut p).unwrap();
        assert_eq!(out, "WHERE a = @P1");
        assert!(has_placeholder(&out, Style::AtP));
        assert!(has_placeholder("WHERE a = $1", Style::Dollar));
        assert!(!has_placeholder("SELECT '$'", Style::Dollar));
    }
}
