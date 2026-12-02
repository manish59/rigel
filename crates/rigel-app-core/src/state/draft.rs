//! [`RequestDraft`]: an editable request with URL/params sync, body mode
//! switching, bulk edit and dirty tracking against the saved request.

use std::cell::Cell;
use std::collections::BTreeSet;

use rigel_model::{Auth, Body, KeyValue, Request};
use rigel_script::VariableScopes;
use serde::{Deserialize, Serialize};

use super::body::{self, BodyMode, BodyStore, RawLanguage};
use super::bulk;
use super::encoding::normalize_wire;
use super::headers::{self, AutoHeader};
use super::params;

/// Editing state that is not part of the saved `Request` but must survive
/// tab snapshots and session restore.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftExtras {
    /// Values of `:name` path variables (the model has no slot for them).
    #[serde(default)]
    pub path_vars: Vec<KeyValue>,
    /// Content of inactive body modes.
    #[serde(default)]
    pub body_store: BodyStore,
    /// Lowercased auto-header names the user turned off.
    #[serde(default)]
    pub disabled_auto_headers: BTreeSet<String>,
    /// `#fragment` typed in the URL field (never stored in the request).
    #[serde(default)]
    pub fragment: Option<String>,
}

/// Which key-value table an operation targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table {
    /// Query params (wire-encoded, synced with the URL).
    Params,
    /// Request headers.
    Headers,
    /// Form-urlencoded body fields (decoded values).
    Form,
}

/// An editable request.
#[derive(Debug, Clone)]
pub struct RequestDraft {
    request: Request,
    saved: Request,
    url_text: String,
    extras: DraftExtras,
    rev: u64,
    dirty_cache: Cell<Option<(u64, bool)>>,
}

impl RequestDraft {
    /// Start editing `saved` (the on-disk request, or a blank for scratch tabs).
    pub fn new(saved: Request) -> Self {
        let request = saved.clone();
        Self::from_parts(saved, request, DraftExtras::default())
    }

    /// Rebuild a draft from a baseline, current content and extras.
    pub fn from_parts(saved: Request, request: Request, mut extras: DraftExtras) -> Self {
        let url_text =
            params::compose_url(&request.url, &request.params, extras.fragment.as_deref());
        extras.path_vars = params::sync_path_vars(&request.url, &extras.path_vars);
        Self {
            request,
            saved,
            url_text,
            extras,
            rev: 0,
            dirty_cache: Cell::new(None),
        }
    }

    /// Split into baseline, current request and extras (for tab snapshots).
    pub fn into_parts(self) -> (Request, Request, DraftExtras) {
        (self.saved, self.request, self.extras)
    }

    /// The current request (url without query; params wire-encoded).
    pub fn request(&self) -> &Request {
        &self.request
    }

    /// The baseline this draft is compared against.
    pub fn saved(&self) -> &Request {
        &self.saved
    }

    /// The URL as shown in the URL field (base plus enabled params).
    pub fn url_text(&self) -> &str {
        &self.url_text
    }

    /// Path-variables table.
    pub fn path_vars(&self) -> &[KeyValue] {
        &self.extras.path_vars
    }

    /// Editing state beyond the request, for snapshots.
    pub fn extras(&self) -> &DraftExtras {
        &self.extras
    }

    /// Edit counter; changes on every mutation.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    fn bump(&mut self) {
        self.rev += 1;
    }

    /// True if the request differs from the baseline. Cached per revision, so
    /// repeated calls cost nothing between edits.
    pub fn is_dirty(&self) -> bool {
        if let Some((rev, d)) = self.dirty_cache.get()
            && rev == self.rev
        {
            return d;
        }
        let d = self.request != self.saved;
        self.dirty_cache.set(Some((self.rev, d)));
        d
    }

    /// Make the current content the new baseline (after a save).
    pub fn mark_saved(&mut self) {
        self.saved = self.request.clone();
        self.bump();
    }

    /// Discard edits.
    pub fn revert(&mut self) {
        let saved = self.saved.clone();
        *self = Self::new(saved);
    }

    // ----- plain fields -----

    /// Set the request name.
    pub fn set_name(&mut self, name: impl Into<String>) {
        self.request.name = name.into();
        self.bump();
    }

    /// Set the HTTP method.
    pub fn set_method(&mut self, method: impl Into<String>) {
        self.request.method = method.into();
        self.bump();
    }

    /// Set the auth scheme.
    pub fn set_auth(&mut self, auth: Auth) {
        self.request.auth = auth;
        self.bump();
    }

    /// Set the documentation text.
    pub fn set_docs(&mut self, docs: Option<String>) {
        self.request.docs = docs;
        self.bump();
    }

    /// Edit fields other than url/params/body mode (scripts, settings, ...).
    /// Do not use it for `url` or `params`, which must stay in sync.
    pub fn edit_request(&mut self, f: impl FnOnce(&mut Request)) {
        f(&mut self.request);
        self.bump();
    }

    // ----- URL and params -----

    /// The user edited the URL field: update url, params and path variables.
    /// The URL text is kept exactly as typed.
    pub fn set_url_text(&mut self, text: &str) {
        let parts = params::split_url(text);
        let pairs = parts
            .query
            .as_deref()
            .map(params::parse_query)
            .unwrap_or_default();
        self.request.params = params::merge_params(&self.request.params, pairs);
        self.request.url = parts.base;
        self.extras.fragment = parts.fragment;
        self.extras.path_vars = params::sync_path_vars(&self.request.url, &self.extras.path_vars);
        self.url_text = text.to_owned();
        self.bump();
    }

    fn regen_url(&mut self) {
        self.url_text = params::compose_url(
            &self.request.url,
            &self.request.params,
            self.extras.fragment.as_deref(),
        );
    }

    /// Set the value of path variable `idx`.
    pub fn set_path_var(&mut self, idx: usize, value: impl Into<String>) {
        if let Some(v) = self.extras.path_vars.get_mut(idx) {
            v.value = value.into();
            self.bump();
        }
    }

    /// The URL with `:name` path variables substituted (still has `{{vars}}`).
    pub fn url_with_path_vars(&self) -> String {
        params::substitute_path_vars(&self.request.url, &self.extras.path_vars)
    }

    fn rows_mut(&mut self, table: Table) -> Option<&mut Vec<KeyValue>> {
        match table {
            Table::Params => Some(&mut self.request.params),
            Table::Headers => Some(&mut self.request.headers),
            Table::Form => match &mut self.request.body {
                Body::FormUrlencoded { fields } => Some(fields),
                _ => None,
            },
        }
    }

    /// Rows of a table (empty when the body is not form-urlencoded).
    pub fn rows(&self, table: Table) -> &[KeyValue] {
        match table {
            Table::Params => &self.request.params,
            Table::Headers => &self.request.headers,
            Table::Form => match &self.request.body {
                Body::FormUrlencoded { fields } => fields,
                _ => &[],
            },
        }
    }

    fn after_table_edit(&mut self, table: Table) {
        if table == Table::Params {
            self.regen_url();
        }
        self.bump();
    }

    /// Append a row. Returns its index (`None` if the table is unavailable).
    pub fn add_row(&mut self, table: Table, key: &str, value: &str) -> Option<usize> {
        let (k, v) = self.cell_text(table, key, value);
        let rows = self.rows_mut(table)?;
        rows.push(KeyValue::new(k, v));
        let idx = rows.len() - 1;
        self.after_table_edit(table);
        Some(idx)
    }

    fn cell_text(&self, table: Table, key: &str, value: &str) -> (String, String) {
        if table == Table::Params {
            (normalize_wire(key), normalize_wire(value))
        } else {
            (key.to_owned(), value.to_owned())
        }
    }

    /// Replace the key and value of row `idx`. Params cells are normalized to wire form.
    pub fn set_row(&mut self, table: Table, idx: usize, key: &str, value: &str) -> bool {
        let (k, v) = self.cell_text(table, key, value);
        let Some(row) = self.rows_mut(table).and_then(|r| r.get_mut(idx)) else {
            return false;
        };
        row.key = k;
        row.value = v;
        self.after_table_edit(table);
        true
    }

    /// Enable or disable row `idx`.
    pub fn set_row_enabled(&mut self, table: Table, idx: usize, enabled: bool) -> bool {
        let Some(row) = self.rows_mut(table).and_then(|r| r.get_mut(idx)) else {
            return false;
        };
        row.enabled = enabled;
        self.after_table_edit(table);
        true
    }

    /// Remove row `idx`.
    pub fn remove_row(&mut self, table: Table, idx: usize) -> bool {
        let Some(rows) = self.rows_mut(table) else {
            return false;
        };
        if idx >= rows.len() {
            return false;
        }
        rows.remove(idx);
        self.after_table_edit(table);
        true
    }

    /// Move row `from` so it ends up at index `to`.
    pub fn move_row(&mut self, table: Table, from: usize, to: usize) -> bool {
        let Some(rows) = self.rows_mut(table) else {
            return false;
        };
        if from >= rows.len() || to >= rows.len() {
            return false;
        }
        let row = rows.remove(from);
        rows.insert(to, row);
        self.after_table_edit(table);
        true
    }

    /// The bulk-edit text for a table.
    pub fn bulk_text(&self, table: Table) -> String {
        bulk::to_bulk(self.rows(table))
    }

    /// Replace a table from bulk-edit text. Params are normalized to wire form.
    pub fn apply_bulk(&mut self, table: Table, text: &str) -> bool {
        let old = self.rows(table).to_vec();
        let mut rows = bulk::from_bulk(text, &old);
        if table == Table::Params {
            for r in &mut rows {
                r.key = normalize_wire(&r.key);
                r.value = normalize_wire(&r.value);
            }
        }
        let Some(dst) = self.rows_mut(table) else {
            return false;
        };
        *dst = rows;
        self.after_table_edit(table);
        true
    }

    // ----- body -----

    /// Current body mode.
    pub fn body_mode(&self) -> BodyMode {
        BodyMode::of(&self.request.body)
    }

    /// Switch body mode; every mode's content is kept.
    pub fn switch_body_mode(&mut self, mode: BodyMode) {
        if self.body_mode() == mode {
            return;
        }
        body::switch_mode(&mut self.request.body, &mut self.extras.body_store, mode);
        self.bump();
    }

    /// Change the language of a raw body (keeps the text, updates Content-Type).
    pub fn set_raw_language(&mut self, lang: RawLanguage) {
        body::set_raw_language(&mut self.request.body, lang);
        self.bump();
    }

    /// Replace the raw/JSON body text. False if the body is not raw.
    pub fn set_body_text(&mut self, text: String) -> bool {
        match &mut self.request.body {
            Body::Raw { text: t, .. } | Body::Json { text: t } => *t = text,
            _ => return false,
        }
        self.bump();
        true
    }

    /// Replace the GraphQL query and variables. False if not in GraphQL mode.
    pub fn set_graphql(&mut self, query: String, variables: Option<String>) -> bool {
        match &mut self.request.body {
            Body::Graphql {
                query: q,
                variables: v,
            } => {
                *q = query;
                *v = variables;
            }
            _ => return false,
        }
        self.bump();
        true
    }

    // ----- headers preview -----

    /// Engine-generated headers (read-only preview). `auth` is the effective
    /// auth after inheritance; pass `None` to use the request's own auth.
    pub fn auto_headers(
        &self,
        auth: Option<&Auth>,
        vars: &VariableScopes,
        cookies: Option<&str>,
    ) -> Vec<AutoHeader> {
        let own = if self.request.auth.is_inherit() {
            &Auth::None
        } else {
            &self.request.auth
        };
        headers::auto_headers(&headers::PreviewInput {
            request: &self.request,
            auth: auth.unwrap_or(own),
            vars,
            cookies,
            disabled: &self.extras.disabled_auto_headers,
        })
    }

    /// Turn an auto header off (or back on). Overriding it instead means
    /// adding a header with the same name to the headers table.
    pub fn set_auto_header_disabled(&mut self, name: &str, disabled: bool) {
        let n = name.to_ascii_lowercase();
        if disabled {
            self.extras.disabled_auto_headers.insert(n);
        } else {
            self.extras.disabled_auto_headers.remove(&n);
        }
        self.bump();
    }
}
