//! `{{` autocomplete for template fields: where the caret is relative to the
//! braces, the candidate list (variables of every scope, `$dynamic` values,
//! filters after `|`), fuzzy ranking and the edit that inserts a pick.
//!
//! The candidate list is built once when the popup opens ([`variable_items`];
//! the dynamic and filter lists are built once per process), so each keystroke
//! only re-ranks ([`rank`]): a few microseconds for a thousand variables.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::OnceLock;

use super::variables::{DYNAMIC_VARS, MASK, VarContext, VarScope};

/// Longest value preview, in characters (an ellipsis marks a cut).
pub const PREVIEW_CHARS: usize = 40;

/// What the caret is completing inside `{{ … }}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryKind {
    /// A variable or `$dynamic` name.
    Name,
    /// A filter name after `|`.
    Filter,
}

/// The caret sits inside an open `{{`: what it completes and what a pick replaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BraceCtx {
    /// Byte offset of the `{{`.
    pub open: usize,
    /// Name or filter.
    pub kind: QueryKind,
    /// Byte range of the word under the caret; a pick replaces it.
    pub token: Range<usize>,
    /// The part of the word before the caret: the filter query.
    pub query: String,
    /// End of a `}}` that already follows the word (only spaces between).
    pub close_end: Option<usize>,
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '$')
}

fn is_filter_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where `caret` (a byte offset) sits relative to `{{ … }}` in `text`.
///
/// `Some` when the caret is after an unclosed `{{` and everything typed since
/// is a (partial) name, or a filter after `|`. A `}}` before the caret, braces
/// or an expression (`1 + `) in between mean `None`. The innermost `{{` wins
/// (`{{a {{b` completes `b`). Like the engine, a backslash does not escape.
pub fn brace_context(text: &str, caret: usize) -> Option<BraceCtx> {
    if caret > text.len() || !text.is_char_boundary(caret) {
        return None;
    }
    let before = &text[..caret];
    let open = before.rfind("{{")?;
    let inner = &before[open + 2..];
    if inner.contains(['{', '}']) {
        return None;
    }
    let (kind, word, allowed): (_, &str, fn(char) -> bool) = match inner.rfind('|') {
        Some(bar) => {
            let head = inner[..bar].trim();
            if head.is_empty() {
                return None;
            }
            (
                QueryKind::Filter,
                inner[bar + 1..].trim_start(),
                is_filter_char,
            )
        }
        None => (QueryKind::Name, inner.trim_start(), is_name_char),
    };
    if !word.chars().all(allowed) {
        return None;
    }
    let start = caret - word.len();
    let end = caret
        + text[caret..]
            .char_indices()
            .find(|(_, c)| !allowed(*c))
            .map_or(text.len() - caret, |(i, _)| i);
    let rest = &text[end..];
    let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    let close_end = rest[spaces..].starts_with("}}").then_some(end + spaces + 2);
    Some(BraceCtx {
        open,
        kind,
        token: start..end,
        query: word.to_owned(),
        close_end,
    })
}

/// True when the text just before `caret` is a `{{` that opens a completion:
/// the moment the user finishes typing `{{`.
pub fn just_opened(text: &str, caret: usize) -> bool {
    text.get(..caret).is_some_and(|b| b.ends_with("{{"))
        && brace_context(text, caret).is_some_and(|c| c.query.is_empty())
}

/// What a candidate is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemKind {
    /// A variable. `scope` wins; `shadowed` are lower scopes that define it too.
    Variable {
        /// The scope whose value is used.
        scope: VarScope,
        /// Other scopes defining the same name (overridden).
        shadowed: Vec<VarScope>,
        /// The winning value is a secret (the preview is masked).
        secret: bool,
    },
    /// A `$dynamic` variable.
    Dynamic {
        /// One-line description.
        description: String,
    },
    /// A filter (`|name`).
    Filter {
        /// One-line description.
        description: &'static str,
        /// Takes arguments: insert `name()` with the caret inside.
        args: bool,
    },
}

/// One autocomplete candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Text to insert (`$` included for dynamic variables).
    pub name: String,
    /// Lowercase name, for matching.
    lower: String,
    /// Kind, scope and description.
    pub kind: ItemKind,
    /// Value preview (masked for secrets, one line, truncated) or an example.
    pub preview: String,
}

impl Item {
    fn new(name: String, kind: ItemKind, preview: String) -> Self {
        Self {
            lower: name.to_lowercase(),
            name,
            kind,
            preview,
        }
    }
}

/// One line, at most [`PREVIEW_CHARS`] characters, with `…` when cut.
pub fn one_line_preview(value: &str) -> String {
    let mut out = String::new();
    for (n, c) in value.chars().enumerate() {
        if n == PREVIEW_CHARS {
            out.push('…');
            return out;
        }
        out.push(if c.is_control() { ' ' } else { c });
    }
    out
}

const SCOPES: [VarScope; 5] = [
    VarScope::Local,
    VarScope::Data,
    VarScope::Environment,
    VarScope::Collection,
    VarScope::Global,
];

/// Every variable visible in `ctx` (each name once, its winning scope first),
/// with masked previews, sorted by name.
pub fn variable_items(ctx: &VarContext) -> Vec<Item> {
    let sc = ctx.scopes();
    let maps = [
        &sc.local,
        &sc.data,
        &sc.environment,
        &sc.collection,
        &sc.globals,
    ];
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for (i, map) in maps.iter().enumerate() {
        for (name, value) in map.iter() {
            if !seen.insert(name.as_str()) {
                continue;
            }
            let shadowed: Vec<VarScope> = (i + 1..maps.len())
                .filter(|j| maps[*j].contains_key(name))
                .map(|j| SCOPES[j])
                .collect();
            let secret = ctx.is_secret(name);
            let preview = if secret {
                MASK.to_owned()
            } else if value.contains("{{") {
                one_line_preview(&ctx.interpolate_masked(value))
            } else {
                one_line_preview(value)
            };
            out.push(Item::new(
                name.clone(),
                ItemKind::Variable {
                    scope: SCOPES[i],
                    shadowed,
                    secret,
                },
                preview,
            ));
        }
    }
    out.sort_by(|a, b| a.lower.cmp(&b.lower).then_with(|| a.name.cmp(&b.name)));
    out
}

/// One-line description of a dynamic variable (without the `$`).
pub fn describe_dynamic(name: &str) -> String {
    let fixed = match name {
        "guid" | "randomUUID" => Some("Random UUID v4"),
        "timestamp" => Some("Current Unix time in seconds"),
        "isoTimestamp" => Some("Current time, ISO 8601 (UTC)"),
        "runId" => Some("Identifier of this run"),
        "randomIP" => Some("Random IPv4 address"),
        "randomIPV6" => Some("Random IPv6 address"),
        "randomMACAddress" => Some("Random MAC address"),
        "randomInt" => Some("Random integer, 0 to 1000"),
        "randomHexColor" => Some("Random hex color"),
        _ => None,
    };
    if let Some(f) = fixed {
        return f.to_owned();
    }
    // `randomFirstName` -> "Random first name".
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if i == 0 {
            out.extend(c.to_uppercase());
        } else if c.is_uppercase() {
            out.push(' ');
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The `$dynamic` candidates, with an example value each (drawn once per process).
pub fn dynamic_items() -> &'static [Item] {
    static ITEMS: OnceLock<Vec<Item>> = OnceLock::new();
    ITEMS.get_or_init(|| {
        DYNAMIC_VARS
            .iter()
            .map(|d| {
                let example = rigel_engine::vars::dynamic_var(d).unwrap_or_default();
                Item::new(
                    format!("${d}"),
                    ItemKind::Dynamic {
                        description: describe_dynamic(d),
                    },
                    one_line_preview(&example),
                )
            })
            .collect()
    })
}

/// Filters offered after `|`: `(name, takes arguments, description)`.
const FILTERS: &[(&str, bool, &str)] = &[
    ("tojson", false, "Value as JSON (quotes strings)"),
    ("default", true, "Fallback when undefined: default(\"x\")"),
    ("urlencode", false, "Percent-encode for a URL"),
    ("upper", false, "UPPER CASE"),
    ("lower", false, "lower case"),
    ("trim", false, "Strip surrounding whitespace"),
    ("length", false, "Length of a string or list"),
    ("base64", false, "Base64-encode"),
    ("sha256", false, "SHA-256 hex digest"),
    ("format", true, "printf or now()|format(\"%Y-%m-%d\")"),
    ("replace", true, "replace(\"a\", \"b\")"),
    ("int", false, "Convert to an integer"),
    ("string", false, "Convert to a string"),
    ("first", false, "First item"),
    ("last", false, "Last item"),
    ("join", true, "Join a list: join(\",\")"),
];

/// The filter candidates.
pub fn filter_items() -> &'static [Item] {
    static ITEMS: OnceLock<Vec<Item>> = OnceLock::new();
    ITEMS.get_or_init(|| {
        FILTERS
            .iter()
            .map(|(name, args, description)| {
                Item::new(
                    (*name).to_owned(),
                    ItemKind::Filter {
                        description,
                        args: *args,
                    },
                    String::new(),
                )
            })
            .collect()
    })
}

/// Match quality of `name` (lowercase `lower`) for lowercase query `q`:
/// lower is better, `None` is no match. Exact, prefix, word start, substring,
/// then subsequence (fuzzy).
pub fn match_tier(name: &str, lower: &str, q: &str) -> Option<u8> {
    if q.is_empty() {
        return Some(0);
    }
    if lower == q {
        return Some(0);
    }
    if lower.starts_with(q) {
        return Some(1);
    }
    if lower.contains(q) {
        // A word start: after `_ - . $`, or a camelCase hump.
        let at_word = lower.match_indices(q).any(|(j, _)| {
            let prev = lower[..j].chars().next_back();
            matches!(prev, Some('_' | '-' | '.' | '$'))
                || name
                    .get(j..)
                    .and_then(|s| s.chars().next())
                    .is_some_and(char::is_uppercase)
        });
        return Some(if at_word { 2 } else { 3 });
    }
    let mut it = lower.chars();
    q.chars()
        .all(|qc| it.by_ref().any(|c| c == qc))
        .then_some(4)
}

/// Rank `items` against `query` (case-insensitive, fuzzy): indices of the
/// matches, best tier first, then shorter names, then the list's own order.
pub fn rank(items: &[Item], query: &str) -> Vec<usize> {
    rank_upto(items, query, u8::MAX)
}

/// [`rank`] keeping only matches of tier `max` or better (3: no fuzzy).
fn rank_upto(items: &[Item], query: &str, max: u8) -> Vec<usize> {
    let q = query.to_lowercase();
    let mut hits: Vec<(u8, usize, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            match_tier(&it.name, &it.lower, &q)
                .filter(|t| *t <= max)
                .map(|t| (t, it.name.len(), i))
        })
        .collect();
    if !q.is_empty() {
        hits.sort_unstable();
    }
    hits.into_iter().map(|h| h.2).collect()
}

/// One popup entry: an index into the variable list or a built-in list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// Index into the variables passed to [`candidates`].
    Var(usize),
    /// Index into [`dynamic_items`].
    Dynamic(usize),
    /// Index into [`filter_items`].
    Filter(usize),
}

impl Hit {
    /// The item this entry stands for.
    pub fn item(self, vars: &[Item]) -> Option<&Item> {
        match self {
            Hit::Var(i) => vars.get(i),
            Hit::Dynamic(i) => dynamic_items().get(i),
            Hit::Filter(i) => filter_items().get(i),
        }
    }
}

/// The popup's entries for `ctx`: variables, then `$dynamic` ones (only those
/// when the query starts with `$`), or filters after `|`.
pub fn candidates(vars: &[Item], ctx: &BraceCtx) -> Vec<Hit> {
    let q = ctx.query.as_str();
    match ctx.kind {
        QueryKind::Filter => rank(filter_items(), q)
            .into_iter()
            .map(Hit::Filter)
            .collect(),
        QueryKind::Name => {
            if q.starts_with('$') {
                return rank(dynamic_items(), q)
                    .into_iter()
                    .map(Hit::Dynamic)
                    .collect();
            }
            // Under the user's variables, only clear matches: a fuzzy `api`
            // would list half the `$random…` names.
            let dynamic = rank_upto(dynamic_items(), q, 3)
                .into_iter()
                .map(Hit::Dynamic);
            let mut out: Vec<Hit> = rank(vars, q).into_iter().map(Hit::Var).collect();
            out.extend(dynamic);
            out
        }
    }
}

/// A name the user typed that no scope defines: offer to create it. `None`
/// for empty, `$dynamic`, filter queries and names that exist.
pub fn missing_name(vars: &[Item], ctx: &BraceCtx) -> Option<String> {
    let q = ctx.query.trim();
    if ctx.kind != QueryKind::Name || q.is_empty() || q.starts_with('$') {
        return None;
    }
    (!vars.iter().any(|v| v.name == q)).then(|| q.to_owned())
}

/// A text edit: replace `range` with `text`, then put the caret at `caret`
/// (a byte offset into the edited text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    /// Byte range of the original text to replace.
    pub range: Range<usize>,
    /// Replacement.
    pub text: String,
    /// Caret after the edit (byte offset in the new text).
    pub caret: usize,
}

/// The edit that inserts `item` at `ctx` in `text`: replaces the word under
/// the caret and closes the braces when no `}}` follows (never doubling
/// them). The caret ends after `}}`, or inside `()` for filters with arguments.
pub fn accept(text: &str, ctx: &BraceCtx, item: &Item) -> Edit {
    let args = matches!(item.kind, ItemKind::Filter { args: true, .. });
    let name = if args {
        format!("{}()", item.name)
    } else {
        item.name.clone()
    };
    accept_text(text, ctx, &name, args)
}

/// [`accept`] for a plain name (the "create variable" entry).
pub fn accept_name(text: &str, ctx: &BraceCtx, name: &str) -> Edit {
    accept_text(text, ctx, name, false)
}

fn accept_text(text: &str, ctx: &BraceCtx, name: &str, caret_in_parens: bool) -> Edit {
    let start = ctx.token.start;
    let (end, close) = match ctx.close_end {
        Some(e) => (e, text[ctx.token.end..e].to_owned()),
        None => {
            // Mirror `{{ name` with `name }}`.
            let spaced = text[ctx.open + 2..].starts_with(' ');
            (ctx.token.end, if spaced { " }}" } else { "}}" }.to_owned())
        }
    };
    let new = format!("{name}{close}");
    let caret = if caret_in_parens {
        start + name.len() - 1
    } else {
        start + new.len()
    };
    Edit {
        range: start..end,
        text: new,
        caret,
    }
}

/// Apply `edit` to `text` (for tests and callers that hold the whole text).
pub fn apply(text: &str, edit: &Edit) -> String {
    let mut s = String::with_capacity(text.len() + edit.text.len());
    s.push_str(&text[..edit.range.start]);
    s.push_str(&edit.text);
    s.push_str(&text[edit.range.end..]);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::Variable;
    use rigel_script::VariableScopes;

    fn ctx_at(text: &str) -> Option<BraceCtx> {
        let caret = text.find('^').expect("caret marker");
        let clean = text.replacen('^', "", 1);
        brace_context(&clean, caret)
    }

    fn q(text: &str) -> Option<(QueryKind, String)> {
        ctx_at(text).map(|c| (c.kind, c.query))
    }

    #[test]
    fn caret_inside_and_outside_braces() {
        assert_eq!(q("{{^"), Some((QueryKind::Name, "".into())));
        assert_eq!(q("{{ba^"), Some((QueryKind::Name, "ba".into())));
        assert_eq!(q("{{ ba^"), Some((QueryKind::Name, "ba".into())));
        assert_eq!(q("{{ba^se}}"), Some((QueryKind::Name, "ba".into())));
        assert_eq!(q("x^"), None);
        assert_eq!(q("{^"), None);
        assert_eq!(q("{{a}}^"), None, "after a closed span");
        assert_eq!(q("{{a}} b^"), None);
        assert_eq!(q("^{{a}}"), None, "before the braces");
        assert_eq!(q("{{ 1 + ^"), None, "an expression is not a name");
        assert_eq!(q("{{ {\"a\": ^"), None);
    }

    #[test]
    fn multiple_spans_and_nesting() {
        assert_eq!(q("{{a}}/x/{{b^"), Some((QueryKind::Name, "b".into())));
        assert_eq!(q("{{a}}/{{b^}}/{{c}}"), Some((QueryKind::Name, "b".into())));
        // The innermost open `{{` is completed.
        assert_eq!(q("{{a {{b^"), Some((QueryKind::Name, "b".into())));
        // JSON: `{` then `{{`.
        assert_eq!(q("{\"k\": {{^"), Some((QueryKind::Name, "".into())));
        // Triple brace: the last `{{` opens.
        assert_eq!(q("{{{^"), Some((QueryKind::Name, "".into())));
    }

    #[test]
    fn backslash_does_not_escape() {
        // The engine interpolates `\{{x}}` too, so the popup offers names there.
        assert_eq!(q("\\{{na^"), Some((QueryKind::Name, "na".into())));
    }

    #[test]
    fn dynamic_and_filter_queries() {
        assert_eq!(q("{{$^"), Some((QueryKind::Name, "$".into())));
        assert_eq!(q("{{$ran^"), Some((QueryKind::Name, "$ran".into())));
        assert_eq!(q("{{id|to^"), Some((QueryKind::Filter, "to".into())));
        assert_eq!(q("{{ id | ^"), Some((QueryKind::Filter, "".into())));
        assert_eq!(q("{{|up^"), None, "a filter needs a value before `|`");
        assert_eq!(
            q("{{ a|default(1) |^"),
            Some((QueryKind::Filter, "".into()))
        );
    }

    #[test]
    fn token_and_closing_braces() {
        let c = ctx_at("{{ba^se }} x").unwrap();
        assert_eq!(c.token, 2..6);
        assert_eq!(c.close_end, Some(9));
        let c = ctx_at("{{ba^ x").unwrap();
        assert_eq!(c.close_end, None);
    }

    #[test]
    fn just_opened_only_right_after_the_braces() {
        assert!(just_opened("{{", 2));
        assert!(just_opened("a {{", 4));
        assert!(!just_opened("{{a", 3));
        assert!(!just_opened("{", 1));
        assert!(!just_opened("{{a}}{{", 3));
    }

    fn item(name: &str) -> Item {
        Item::new(
            name.to_owned(),
            ItemKind::Variable {
                scope: VarScope::Environment,
                shadowed: vec![],
                secret: false,
            },
            String::new(),
        )
    }

    fn names(items: &[Item], ix: Vec<usize>) -> Vec<&str> {
        ix.into_iter().map(|i| items[i].name.as_str()).collect()
    }

    fn hit_names(vars: &[Item], hits: Vec<Hit>) -> Vec<&str> {
        hits.into_iter()
            .map(|h| h.item(vars).unwrap().name.as_str())
            .collect()
    }

    #[test]
    fn ranking_prefers_exact_prefix_word_substring_then_fuzzy() {
        let items: Vec<Item> = ["api_base", "base_url", "bar", "basic", "xbayz", "Base"]
            .into_iter()
            .map(item)
            .collect();
        assert_eq!(
            names(&items, rank(&items, "ba")),
            ["bar", "Base", "basic", "base_url", "api_base", "xbayz"]
        );
        assert_eq!(
            names(&items, rank(&items, "BASE")),
            ["Base", "base_url", "api_base"]
        );
        // Fuzzy subsequence, case-insensitive.
        assert_eq!(names(&items, rank(&items, "bsu")), ["base_url"]);
        // camelCase hump counts as a word start.
        let camel: Vec<Item> = ["xuserid", "authUser"].into_iter().map(item).collect();
        assert_eq!(names(&camel, rank(&camel, "user")), ["authUser", "xuserid"]);
        // Empty query keeps the list's order.
        assert_eq!(rank(&items, "").len(), items.len());
    }

    #[test]
    fn candidates_list_variables_then_dynamic_and_filters() {
        let vars: Vec<Item> = ["base_url", "token"].into_iter().map(item).collect();
        let c = ctx_at("{{^").unwrap();
        let all = hit_names(&vars, candidates(&vars, &c));
        assert_eq!(all[0], "base_url");
        assert_eq!(all[1], "token");
        assert!(all[2].starts_with('$'));
        assert_eq!(all.len(), 2 + DYNAMIC_VARS.len());

        let c = ctx_at("{{$gu^").unwrap();
        let d = hit_names(&vars, candidates(&vars, &c));
        assert_eq!(d[0], "$guid");
        assert!(d.iter().all(|n| n.starts_with('$')));

        // Under variables, dynamic names need a substring match, not fuzzy.
        let c = ctx_at("{{tok^").unwrap();
        assert_eq!(hit_names(&vars, candidates(&vars, &c)), ["token"]);

        let c = ctx_at("{{ token|to^").unwrap();
        assert_eq!(hit_names(&vars, candidates(&vars, &c))[0], "tojson");
    }

    #[test]
    fn dynamic_items_have_descriptions_and_examples() {
        let d = dynamic_items();
        assert_eq!(d.len(), DYNAMIC_VARS.len());
        let first = d.iter().find(|i| i.name == "$randomFirstName").unwrap();
        assert!(
            matches!(&first.kind, ItemKind::Dynamic { description } if description == "Random first name")
        );
        assert!(!first.preview.is_empty());
        let guid = d.iter().find(|i| i.name == "$guid").unwrap();
        assert_eq!(guid.preview.len(), 36);
    }

    #[test]
    fn missing_names_offer_create() {
        let vars: Vec<Item> = ["base_url"].into_iter().map(item).collect();
        assert_eq!(
            missing_name(&vars, &ctx_at("{{bas^").unwrap()),
            Some("bas".into())
        );
        assert_eq!(missing_name(&vars, &ctx_at("{{base_url^").unwrap()), None);
        assert_eq!(missing_name(&vars, &ctx_at("{{^").unwrap()), None);
        assert_eq!(missing_name(&vars, &ctx_at("{{$x^").unwrap()), None);
        assert_eq!(missing_name(&vars, &ctx_at("{{a|b^").unwrap()), None);
    }

    fn pick(text_with_caret: &str, name: &str) -> (String, usize) {
        let caret = text_with_caret.find('^').unwrap();
        let text = text_with_caret.replacen('^', "", 1);
        let c = brace_context(&text, caret).unwrap();
        let e = accept_name(&text, &c, name);
        (apply(&text, &e), e.caret)
    }

    #[test]
    fn insertion_closes_braces_once() {
        assert_eq!(pick("{{ba^", "base_url"), ("{{base_url}}".into(), 12));
        assert_eq!(pick("{{ba^}}", "base_url"), ("{{base_url}}".into(), 12));
        assert_eq!(
            pick("{{ba^se}}/x", "base_url"),
            ("{{base_url}}/x".into(), 12)
        );
        assert_eq!(pick("{{ba^ }}", "base_url"), ("{{base_url }}".into(), 13));
        assert_eq!(pick("{{ ba^", "base_url"), ("{{ base_url }}".into(), 14));
        assert_eq!(
            pick("{{^/users", "base_url"),
            ("{{base_url}}/users".into(), 12)
        );
        assert_eq!(pick("{{a}}/{{^", "$guid"), ("{{a}}/{{$guid}}".into(), 15));
        // Only the word under the caret is replaced.
        assert_eq!(pick("x {{t^ok y", "token"), ("x {{token}} y".into(), 11));
    }

    #[test]
    fn filters_with_arguments_put_the_caret_in_parens() {
        let text = "{{ page|def";
        let c = brace_context(text, text.len()).unwrap();
        let f = filter_items().iter().find(|i| i.name == "default").unwrap();
        let e = accept(text, &c, f);
        let out = apply(text, &e);
        assert_eq!(out, "{{ page|default() }}");
        assert_eq!(&out[..e.caret], "{{ page|default(");
        let t = filter_items().iter().find(|i| i.name == "tojson").unwrap();
        let e = accept("{{id|to}}", &brace_context("{{id|to}}", 7).unwrap(), t);
        assert_eq!(apply("{{id|to}}", &e), "{{id|tojson}}");
    }

    #[test]
    fn variable_items_mask_secrets_and_show_the_winner() {
        let mut ctx = VarContext::new(VariableScopes::default());
        ctx.add_variables(
            VarScope::Collection,
            &[Variable {
                key: "token".into(),
                value: "coll".into(),
                enabled: true,
                ..Default::default()
            }],
        );
        ctx.add_variables(
            VarScope::Environment,
            &[
                Variable {
                    key: "token".into(),
                    value: "s3cr3t".into(),
                    secret: true,
                    enabled: true,
                    ..Default::default()
                },
                Variable {
                    key: "long".into(),
                    value: "x".repeat(100),
                    enabled: true,
                    ..Default::default()
                },
                Variable {
                    key: "url".into(),
                    value: "{{token}}/a".into(),
                    enabled: true,
                    ..Default::default()
                },
            ],
        );
        let items = variable_items(&ctx);
        assert_eq!(names(&items, vec![0, 1, 2]), ["long", "token", "url"]);
        let tok = &items[1];
        assert_eq!(tok.preview, MASK);
        assert_eq!(
            tok.kind,
            ItemKind::Variable {
                scope: VarScope::Environment,
                shadowed: vec![VarScope::Collection],
                secret: true
            }
        );
        assert_eq!(items[0].preview.chars().count(), PREVIEW_CHARS + 1);
        assert!(items[0].preview.ends_with('…'));
        // A value referencing a secret never reveals it.
        assert_eq!(items[2].preview, format!("{MASK}/a"));
    }

    #[test]
    fn previews_are_one_line() {
        assert_eq!(one_line_preview("a\nb\tc"), "a b c");
    }

    #[test]
    fn a_thousand_variables_rank_fast() {
        let mut sc = VariableScopes::default();
        for i in 0..1000 {
            sc.environment
                .insert(format!("var_{i:04}"), format!("value {i}"));
        }
        let ctx = VarContext::new(sc);
        let t = std::time::Instant::now();
        let items = variable_items(&ctx);
        let c = brace_context("{{var_000", 9).unwrap();
        for _ in 0..100 {
            let _ = candidates(&items, &c);
        }
        assert_eq!(candidates(&items, &c)[0], Hit::Var(0));
        // Generous bound for slow CI; typically well under 50 ms total.
        assert!(t.elapsed().as_millis() < 2000, "{:?}", t.elapsed());
    }
}
