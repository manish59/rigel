//! WSDL importer (1.1 and basic 2.0): one SOAP request per operation, with a
//! sample envelope generated from the XSD types.
//!
//! Layout: `Service / Port` folders (WSDL 2.0: `Service / Endpoint`). Only
//! local schema files are followed (`xsd:import`/`xsd:include`), confined to
//! the directory of the imported file; URLs are never fetched.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rigel_engine::soap::{NS_SOAP11, NS_SOAP12, Xml, parse_xml, xml_escape};
use rigel_model::{Body, KeyValue, Request};

use crate::tree::{Sandbox, number_items, place, warn};
use crate::{ImportError, Imported, Importer, empty_collection};

/// Importer for WSDL 1.1 and 2.0 service descriptions.
pub struct WsdlImporter;

const NS_WSDL11_SOAP: &str = "http://schemas.xmlsoap.org/wsdl/soap/";
const NS_WSDL11_SOAP12: &str = "http://schemas.xmlsoap.org/wsdl/soap12/";
const NS_WSDL11_HTTP: &str = "http://schemas.xmlsoap.org/wsdl/http/";
const NS_WSDL2_SOAP: &str = "http://www.w3.org/ns/wsdl/soap";

const MAX_SCHEMA_FILES: usize = 32;
const MAX_SCHEMA_DEPTH: usize = 8;
const MAX_TYPE_DEPTH: usize = 8;

fn invalid(message: impl Into<String>) -> ImportError {
    ImportError::Invalid {
        format: "wsdl",
        message: message.into(),
    }
}

impl Importer for WsdlImporter {
    fn id(&self) -> &'static str {
        "wsdl"
    }

    fn detect(&self, input: &str) -> bool {
        let head: String = input.chars().take(8192).collect();
        let t = head.trim_start();
        if !t.starts_with('<') {
            return false;
        }
        (head.contains("definitions") && head.contains("schemas.xmlsoap.org/wsdl"))
            || (head.contains("<description") || head.contains(":description"))
                && head.contains("www.w3.org/ns/wsdl")
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        self.import_with_base(input, None)
    }
}

impl WsdlImporter {
    /// Import `input`; local `xsd:import`/`include` resolve inside `base_dir`.
    pub fn import_with_base(
        &self,
        input: &str,
        base_dir: Option<&Path>,
    ) -> Result<Imported, ImportError> {
        let root = parse_xml(input).map_err(|e| invalid(e.to_string()))?;
        let mut warnings = Vec::new();
        let sandbox = Sandbox::new(base_dir);
        let dir = base_dir.and_then(|d| d.canonicalize().ok());
        let schemas = load_schemas(&root, &sandbox, dir.as_deref(), &mut warnings);
        let mut gen_ = Gen::new(&schemas);
        let mut items = Vec::new();
        let name;
        match root.local() {
            "definitions" => {
                name = root.attr("name").unwrap_or("WSDL service").to_owned();
                convert11(&root, &mut gen_, &mut items, &mut warnings);
            }
            "description" => {
                name = root
                    .child("service")
                    .and_then(|s| s.attr("name"))
                    .unwrap_or("WSDL service")
                    .to_owned();
                convert20(&root, &mut gen_, &mut items, &mut warnings);
            }
            other => return Err(invalid(format!("root element is `{other}`, not a WSDL"))),
        }
        for w in gen_.warnings {
            warn(&mut warnings, w);
        }
        if items.is_empty() {
            return Err(invalid("no SOAP operations found"));
        }
        number_items(&mut items);
        let mut c = empty_collection(name);
        c.root.items = items;
        Ok(Imported {
            variables: Vec::new(),
            collection: c,
            warnings,
        })
    }

    /// Read and import a WSDL file; schema files resolve next to it.
    pub fn import_file(&self, path: &Path) -> Result<Imported, ImportError> {
        let text = std::fs::read_to_string(path).map_err(|e| invalid(e.to_string()))?;
        self.import_with_base(&text, path.parent())
    }
}

// ---------------------------------------------------------------------------
// Schema loading
// ---------------------------------------------------------------------------

/// Gather every inline `<types>` schema plus local imports/includes.
fn load_schemas(
    root: &Xml,
    sb: &Sandbox,
    dir: Option<&Path>,
    warnings: &mut Vec<String>,
) -> Vec<Xml> {
    let mut out = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for t in root.children_named("types") {
        for s in t.children_named("schema") {
            collect(s, sb, dir, 0, &mut out, &mut seen, warnings);
        }
    }
    for imp in root.children_named("import") {
        if imp.attr("location").is_some() {
            warn(
                warnings,
                "wsdl:import is not followed; operations defined in imported WSDL files are missing",
            );
        }
    }
    out
}

fn collect(
    schema: &Xml,
    sb: &Sandbox,
    dir: Option<&Path>,
    depth: usize,
    out: &mut Vec<Xml>,
    seen: &mut HashSet<PathBuf>,
    warnings: &mut Vec<String>,
) {
    out.push(schema.clone());
    for r in schema
        .children
        .iter()
        .filter(|c| matches!(c.local(), "import" | "include" | "redefine"))
    {
        let Some(loc) = r.attr("schemaLocation") else {
            continue;
        };
        if depth >= MAX_SCHEMA_DEPTH || seen.len() >= MAX_SCHEMA_FILES {
            warn(
                warnings,
                format!("too many nested schema files; `{loc}` skipped"),
            );
            continue;
        }
        let from = dir.unwrap_or_else(|| Path::new("."));
        let path = match sb.resolve(from, loc) {
            Ok(p) => p,
            Err(e) => {
                warn(warnings, e);
                continue;
            }
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let parsed = sb
            .read(&path)
            .and_then(|t| parse_xml(&t).map_err(|e| e.to_string()));
        match parsed {
            Ok(s) if s.local() == "schema" => {
                let parent = path.parent().map(Path::to_path_buf);
                collect(&s, sb, parent.as_deref(), depth + 1, out, seen, warnings);
            }
            Ok(_) => warn(warnings, format!("`{loc}` is not an XSD schema; skipped")),
            Err(e) => warn(warnings, format!("could not read schema `{loc}`: {e}")),
        }
    }
}

// ---------------------------------------------------------------------------
// Sample generation from XSD
// ---------------------------------------------------------------------------

struct SchemaInfo {
    tns: String,
    qualified: bool,
}

enum Content {
    Empty,
    Text(String),
    Children(String),
}

struct Gen<'a> {
    elements: HashMap<&'a str, (&'a Xml, usize)>,
    complex: HashMap<&'a str, (&'a Xml, usize)>,
    simple: HashMap<&'a str, (&'a Xml, usize)>,
    info: Vec<SchemaInfo>,
    prefixes: Vec<(String, String)>,
    warnings: Vec<String>,
}

fn local(q: &str) -> &str {
    q.rsplit_once(':').map_or(q, |(_, l)| l)
}

fn occurs_zero(el: &Xml) -> bool {
    el.attr("minOccurs") == Some("0")
}

impl<'a> Gen<'a> {
    fn new(schemas: &'a [Xml]) -> Self {
        let mut g = Gen {
            elements: HashMap::new(),
            complex: HashMap::new(),
            simple: HashMap::new(),
            info: vec![],
            prefixes: vec![],
            warnings: vec![],
        };
        for (i, s) in schemas.iter().enumerate() {
            g.info.push(SchemaInfo {
                tns: s.attr("targetNamespace").unwrap_or("").to_owned(),
                qualified: s.attr("elementFormDefault") == Some("qualified"),
            });
            for c in &s.children {
                let Some(n) = c.attr("name") else { continue };
                match c.local() {
                    "element" => g.elements.entry(n).or_insert((c, i)),
                    "complexType" => g.complex.entry(n).or_insert((c, i)),
                    "simpleType" => g.simple.entry(n).or_insert((c, i)),
                    _ => continue,
                };
            }
        }
        g
    }

    fn warn(&mut self, m: impl Into<String>) {
        warn(&mut self.warnings, m);
    }

    /// Prefix bound to namespace `ns` (allocated on first use); `""` for none.
    fn prefix(&mut self, ns: &str) -> String {
        if ns.is_empty() {
            return String::new();
        }
        if let Some((_, p)) = self.prefixes.iter().find(|(n, _)| n == ns) {
            return p.clone();
        }
        let p = format!("ns{}", self.prefixes.len() + 1);
        self.prefixes.push((ns.to_owned(), p.clone()));
        p
    }

    fn tag(&mut self, name: &str, ns: &str) -> String {
        let p = self.prefix(ns);
        if p.is_empty() {
            name.to_owned()
        } else {
            format!("{p}:{name}")
        }
    }

    /// Emit one `<element>` declaration (global when `global`), indented.
    fn element(
        &mut self,
        out: &mut String,
        el: &'a Xml,
        sidx: usize,
        global: bool,
        indent: usize,
        stack: &mut Vec<String>,
    ) {
        if let Some(r) = el.attr("ref") {
            match self.elements.get(local(r)).copied() {
                Some((g, gi)) => {
                    if occurs_zero(el) {
                        out.push_str(&format!("{}<!--Optional:-->\n", "  ".repeat(indent)));
                    }
                    self.element(out, g, gi, true, indent, stack);
                }
                None => self.warn(format!("element reference `{r}` is not defined")),
            }
            return;
        }
        let Some(name) = el.attr("name") else { return };
        let pad = "  ".repeat(indent);
        if occurs_zero(el) && !global {
            out.push_str(&format!("{pad}<!--Optional:-->\n"));
        }
        let qualified = global
            || el.attr("form") == Some("qualified")
            || (el.attr("form").is_none() && self.info[sidx].qualified);
        let ns = if qualified {
            self.info[sidx].tns.clone()
        } else {
            String::new()
        };
        let tag = self.tag(name, &ns);
        let mut attrs = String::new();
        let content = if let Some(t) = el.attr("type") {
            self.type_content(t, sidx, &mut attrs, indent + 1, stack)
        } else if let Some(ct) = el.child("complexType") {
            self.complex_content(ct, sidx, &mut attrs, indent + 1, stack)
        } else if let Some(st) = el.child("simpleType") {
            Content::Text(self.simple_sample(st, sidx))
        } else {
            Content::Text(
                el.attr("fixed")
                    .or(el.attr("default"))
                    .unwrap_or("string")
                    .to_owned(),
            )
        };
        match content {
            Content::Empty => out.push_str(&format!("{pad}<{tag}{attrs}/>\n")),
            Content::Text(t) => {
                out.push_str(&format!("{pad}<{tag}{attrs}>{}</{tag}>\n", xml_escape(&t)));
            }
            Content::Children(c) => {
                out.push_str(&format!("{pad}<{tag}{attrs}>\n{c}{pad}</{tag}>\n"));
            }
        }
    }

    fn type_content(
        &mut self,
        qname: &str,
        _sidx: usize,
        attrs: &mut String,
        indent: usize,
        stack: &mut Vec<String>,
    ) -> Content {
        let name = local(qname);
        if let Some((ct, ci)) = self.complex.get(name).copied() {
            if stack.iter().any(|s| s == name) || stack.len() >= MAX_TYPE_DEPTH {
                self.warn(format!(
                    "type `{name}` is recursive or deeply nested; sample truncated"
                ));
                return Content::Children(format!(
                    "{}<!--{name}: recursive, truncated-->\n",
                    "  ".repeat(indent)
                ));
            }
            stack.push(name.to_owned());
            let c = self.complex_content(ct, ci, attrs, indent, stack);
            stack.pop();
            return c;
        }
        if let Some((st, si)) = self.simple.get(name).copied() {
            return Content::Text(self.simple_sample(st, si));
        }
        let known = builtin(name);
        if known.is_none() && !qname.contains(':') {
            self.warn(format!(
                "type `{qname}` is not defined; using a string sample"
            ));
        }
        Content::Text(known.unwrap_or("string").to_owned())
    }

    fn simple_sample(&mut self, st: &'a Xml, sidx: usize) -> String {
        if let Some(r) = st.child("restriction") {
            if let Some(e) = r.child("enumeration").and_then(|e| e.attr("value")) {
                return e.to_owned();
            }
            if let Some(b) = r.attr("base") {
                return match self.type_content(b, sidx, &mut String::new(), 0, &mut vec![]) {
                    Content::Text(t) => t,
                    _ => "string".into(),
                };
            }
        }
        if st.child("list").is_some() || st.child("union").is_some() {
            self.warn("xsd:list/xsd:union simple types are sampled as a plain string");
        }
        "string".into()
    }

    fn complex_content(
        &mut self,
        ct: &'a Xml,
        sidx: usize,
        attrs: &mut String,
        indent: usize,
        stack: &mut Vec<String>,
    ) -> Content {
        let mut children = String::new();
        let mut text: Option<String> = None;
        for c in &ct.children {
            match c.local() {
                "sequence" | "all" | "choice" => {
                    self.particles(c, sidx, &mut children, indent, stack);
                }
                "complexContent" | "simpleContent" => {
                    let Some(ext) = c.child("extension").or_else(|| c.child("restriction")) else {
                        continue;
                    };
                    let is_ext = ext.local() == "extension";
                    if is_ext && let Some(b) = ext.attr("base") {
                        match self.type_content(b, sidx, attrs, indent, stack) {
                            Content::Children(x) => children.push_str(&x),
                            Content::Text(t) => text = Some(t),
                            Content::Empty => {}
                        }
                    }
                    if c.local() == "simpleContent" && text.is_none() {
                        text = Some(match ext.attr("base") {
                            Some(b) => match self.type_content(b, sidx, attrs, indent, stack) {
                                Content::Text(t) => t,
                                _ => "string".into(),
                            },
                            None => "string".into(),
                        });
                    }
                    for x in &ext.children {
                        match x.local() {
                            "sequence" | "all" | "choice" => {
                                self.particles(x, sidx, &mut children, indent, stack);
                            }
                            "attribute" | "attributeGroup" | "anyAttribute" => {
                                self.attribute(x, sidx, attrs);
                            }
                            _ => {}
                        }
                    }
                }
                "attribute" | "attributeGroup" | "anyAttribute" => self.attribute(c, sidx, attrs),
                "group" => self.unsupported_group(c, &mut children, indent),
                _ => {}
            }
        }
        match (text, children.is_empty()) {
            (Some(t), true) => Content::Text(t),
            (_, false) => Content::Children(children),
            (None, true) => Content::Empty,
        }
    }

    fn unsupported_group(&mut self, c: &Xml, out: &mut String, indent: usize) {
        self.warn(format!(
            "xsd:group `{}` is not expanded",
            c.attr("ref").unwrap_or("?")
        ));
        out.push_str(&format!(
            "{}<!--xsd:group not expanded-->\n",
            "  ".repeat(indent)
        ));
    }

    fn attribute(&mut self, a: &'a Xml, sidx: usize, attrs: &mut String) {
        match a.local() {
            "attributeGroup" => self.warn("xsd:attributeGroup attributes are not expanded"),
            "anyAttribute" => self.warn("xsd:anyAttribute is not expanded"),
            _ => {
                if a.attr("use") == Some("prohibited") {
                    return;
                }
                let Some(name) = a.attr("name") else {
                    if a.attr("ref").is_some() {
                        self.warn("attribute references (xsd:attribute ref) are not expanded");
                    }
                    return;
                };
                let v = match a.attr("fixed").or(a.attr("default")) {
                    Some(v) => v.to_owned(),
                    None => match a.attr("type") {
                        Some(t) => {
                            match self.type_content(t, sidx, &mut String::new(), 0, &mut vec![]) {
                                Content::Text(t) => t,
                                _ => "string".into(),
                            }
                        }
                        None => a
                            .child("simpleType")
                            .map_or("string".into(), |s| self.simple_sample(s, sidx)),
                    },
                };
                attrs.push_str(&format!(" {name}=\"{}\"", xml_escape(&v)));
            }
        }
    }

    fn particles(
        &mut self,
        node: &'a Xml,
        sidx: usize,
        out: &mut String,
        indent: usize,
        stack: &mut Vec<String>,
    ) {
        let is_choice = node.local() == "choice";
        if is_choice {
            out.push_str(&format!(
                "{}<!--You have a CHOICE of the next {} items at this level-->\n",
                "  ".repeat(indent),
                node.children.len()
            ));
        }
        for c in &node.children {
            match c.local() {
                "element" => self.element(out, c, sidx, false, indent, stack),
                "sequence" | "all" | "choice" => self.particles(c, sidx, out, indent, stack),
                "any" => {
                    self.warn("xsd:any wildcard elements cannot be sampled");
                    out.push_str(&format!("{}<!--xsd:any-->\n", "  ".repeat(indent)));
                }
                "group" => self.unsupported_group(c, out, indent),
                _ => {}
            }
            if is_choice && c.local() == "element" {
                break;
            }
        }
    }
}

fn builtin(name: &str) -> Option<&'static str> {
    Some(match name {
        "string" | "normalizedString" | "token" | "anyURI" | "language" | "Name" | "NCName"
        | "ID" | "IDREF" | "NMTOKEN" | "QName" | "anyType" | "anySimpleType" => "string",
        "int" | "integer" | "long" | "short" | "byte" | "unsignedInt" | "unsignedLong"
        | "unsignedShort" | "unsignedByte" | "nonNegativeInteger" | "nonPositiveInteger"
        | "negativeInteger" => "0",
        "positiveInteger" => "1",
        "decimal" | "float" | "double" => "0.0",
        "boolean" => "false",
        "dateTime" => "2024-01-01T00:00:00Z",
        "date" => "2024-01-01",
        "time" => "00:00:00",
        "duration" => "P1D",
        "base64Binary" => "AA==",
        "hexBinary" => "00",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Request building
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ver {
    V11,
    V12,
}

fn envelope(ver: Ver, g: &Gen<'_>, body: &str) -> String {
    let ns = if ver == Ver::V11 {
        NS_SOAP11
    } else {
        NS_SOAP12
    };
    let mut decls = format!(" xmlns:soapenv=\"{ns}\"");
    for (n, p) in &g.prefixes {
        decls.push_str(&format!(" xmlns:{p}=\"{}\"", xml_escape(n)));
    }
    format!(
        "<soapenv:Envelope{decls}>\n  <soapenv:Header/>\n  <soapenv:Body>\n{body}  </soapenv:Body>\n</soapenv:Envelope>\n"
    )
}

fn build_request(
    name: &str,
    url: &str,
    ver: Ver,
    action: Option<&str>,
    env: String,
    docs: Option<String>,
) -> Request {
    let mut r = Request::new(name, "POST", url);
    match ver {
        Ver::V11 => {
            r.headers
                .push(KeyValue::new("Content-Type", "text/xml; charset=utf-8"));
            r.headers.push(KeyValue::new(
                "SOAPAction",
                format!("\"{}\"", action.unwrap_or("")),
            ));
        }
        Ver::V12 => {
            let mut ct = "application/soap+xml; charset=utf-8".to_owned();
            if let Some(a) = action.filter(|a| !a.is_empty()) {
                ct.push_str(&format!("; action=\"{a}\""));
            }
            r.headers.push(KeyValue::new("Content-Type", ct));
        }
    }
    r.body = Body::Raw {
        text: env,
        content_type: None,
    };
    r.docs = docs.filter(|d| !d.is_empty());
    r
}

fn doc_of(el: &Xml) -> Option<String> {
    el.child("documentation")
        .map(|d| d.text_trim().to_owned())
        .filter(|d| !d.is_empty())
}

// ---------------------------------------------------------------------------
// WSDL 1.1
// ---------------------------------------------------------------------------

fn ns_of<'x>(root: &'x Xml, el: &'x Xml) -> Option<&'x str> {
    el.xmlns(el.prefix()).or_else(|| root.xmlns(el.prefix()))
}

fn soap_ver(root: &Xml, el: &Xml) -> Option<Option<Ver>> {
    match ns_of(root, el) {
        Some(NS_WSDL11_SOAP) => Some(Some(Ver::V11)),
        Some(NS_WSDL11_SOAP12) => Some(Some(Ver::V12)),
        Some(NS_WSDL11_HTTP) => Some(None),
        _ if el.prefix().contains("12") => Some(Some(Ver::V12)),
        _ if el.prefix().starts_with("soap") => Some(Some(Ver::V11)),
        _ => None,
    }
}

fn convert11(
    root: &Xml,
    g: &mut Gen<'_>,
    items: &mut Vec<rigel_model::Item>,
    warnings: &mut Vec<String>,
) {
    let tns = root.attr("targetNamespace").unwrap_or("").to_owned();
    let find = |kind: &'static str, q: &str| {
        root.children_named(kind)
            .find(|e| e.attr("name") == Some(local(q)))
    };
    for service in root.children_named("service") {
        let sname = service.attr("name").unwrap_or("Service").to_owned();
        for port in service.children_named("port") {
            let pname = port.attr("name").unwrap_or("Port").to_owned();
            let Some(binding) = port.attr("binding").and_then(|b| find("binding", b)) else {
                warn(
                    warnings,
                    format!("port `{pname}`: binding not found; skipped"),
                );
                continue;
            };
            let sb = binding
                .children
                .iter()
                .find(|c| c.local() == "binding")
                .and_then(|c| soap_ver(root, c));
            let ver = match sb {
                Some(Some(v)) => v,
                Some(None) => {
                    warn(
                        warnings,
                        format!(
                            "port `{pname}`: HTTP (non-SOAP) bindings are not supported; skipped"
                        ),
                    );
                    continue;
                }
                None => {
                    warn(
                        warnings,
                        format!(
                            "port `{pname}`: binding `{}` is not a SOAP binding; skipped",
                            binding.attr("name").unwrap_or("?")
                        ),
                    );
                    continue;
                }
            };
            let default_style = binding
                .children
                .iter()
                .find(|c| c.local() == "binding")
                .and_then(|c| c.attr("style"))
                .unwrap_or("document");
            let url = port
                .child("address")
                .and_then(|a| a.attr("location"))
                .unwrap_or("")
                .to_owned();
            if url.is_empty() {
                warn(
                    warnings,
                    format!("port `{pname}` has no address; the URL is empty"),
                );
            }
            let Some(port_type) = binding.attr("type").and_then(|t| find("portType", t)) else {
                warn(
                    warnings,
                    format!("port `{pname}`: portType not found; skipped"),
                );
                continue;
            };
            for bop in binding.children_named("operation") {
                let oname = bop.attr("name").unwrap_or("Operation");
                let Some(pop) = port_type
                    .children_named("operation")
                    .find(|o| o.attr("name") == Some(oname))
                else {
                    warn(
                        warnings,
                        format!("operation `{oname}`: not found in portType; skipped"),
                    );
                    continue;
                };
                let Some(msg) = pop
                    .child("input")
                    .and_then(|i| i.attr("message"))
                    .and_then(|m| find("message", m))
                else {
                    warn(
                        warnings,
                        format!(
                            "operation `{oname}` has no input message (notification/solicit-response); skipped"
                        ),
                    );
                    continue;
                };
                let sop = bop.children.iter().find(|c| c.local() == "operation");
                let action = sop.and_then(|s| s.attr("soapAction"));
                let style = sop.and_then(|s| s.attr("style")).unwrap_or(default_style);
                let input = bop.child("input");
                let sbody = input.and_then(|i| i.children.iter().find(|c| c.local() == "body"));
                if input.is_some_and(|i| i.children.iter().any(|c| c.local() == "header")) {
                    warn(
                        warnings,
                        format!(
                            "operation `{oname}`: soap:header parts are not included in the sample"
                        ),
                    );
                }
                if input.is_some_and(|i| i.children.iter().any(|c| c.local() == "multipartRelated"))
                {
                    warn(
                        warnings,
                        format!("operation `{oname}`: MIME attachments are not supported"),
                    );
                }
                let use_ = sbody.and_then(|b| b.attr("use")).unwrap_or("literal");
                if use_ == "encoded" {
                    warn(
                        warnings,
                        format!(
                            "operation `{oname}`: SOAP encoding (use=\"encoded\") is not supported; the sample is literal"
                        ),
                    );
                }
                let mut body = String::new();
                let mut stack = Vec::new();
                if style == "rpc" {
                    let ns = sbody
                        .and_then(|b| b.attr("namespace"))
                        .unwrap_or(&tns)
                        .to_owned();
                    let tag = g.tag(oname, &ns);
                    let mut inner = String::new();
                    for part in msg.children_named("part") {
                        let pn = part.attr("name").unwrap_or("part");
                        if let Some(t) = part.attr("type") {
                            let mut attrs = String::new();
                            match g.type_content(t, 0, &mut attrs, 3, &mut stack) {
                                Content::Text(x) => inner.push_str(&format!(
                                    "      <{pn}{attrs}>{}</{pn}>\n",
                                    xml_escape(&x)
                                )),
                                Content::Children(c) => inner
                                    .push_str(&format!("      <{pn}{attrs}>\n{c}      </{pn}>\n")),
                                Content::Empty => {
                                    inner.push_str(&format!("      <{pn}{attrs}/>\n"))
                                }
                            }
                        } else if let Some(e) = part.attr("element") {
                            part_element(g, e, &mut inner, 3, &mut stack, warnings);
                        }
                    }
                    body.push_str(&format!("    <{tag}>\n{inner}    </{tag}>\n"));
                } else {
                    for part in msg.children_named("part") {
                        if let Some(e) = part.attr("element") {
                            part_element(g, e, &mut body, 2, &mut stack, warnings);
                        } else if let Some(t) = part.attr("type") {
                            let pn = part.attr("name").unwrap_or("part");
                            let mut attrs = String::new();
                            let c = g.type_content(t, 0, &mut attrs, 3, &mut stack);
                            let inner = match c {
                                Content::Text(x) => xml_escape(&x),
                                Content::Children(c) => format!("\n{c}    "),
                                Content::Empty => String::new(),
                            };
                            body.push_str(&format!("    <{pn}{attrs}>{inner}</{pn}>\n"));
                        }
                    }
                }
                let env = envelope(ver, g, &body);
                let req = build_request(oname, &url, ver, action, env, doc_of(pop));
                place(items, &[sname.clone(), pname.clone()], req);
            }
        }
    }
    if root.children_named("service").next().is_none() {
        warn(
            warnings,
            "the WSDL has no <service>; no endpoint URL to generate requests for",
        );
    }
}

fn part_element(
    g: &mut Gen<'_>,
    e: &str,
    out: &mut String,
    indent: usize,
    stack: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    match g.elements.get(local(e)).copied() {
        Some((el, si)) => g.element(out, el, si, true, indent, stack),
        None => {
            warn(
                warnings,
                format!("element `{e}` is not defined in the schemas; body left empty"),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// WSDL 2.0 (basic)
// ---------------------------------------------------------------------------

fn convert20(
    root: &Xml,
    g: &mut Gen<'_>,
    items: &mut Vec<rigel_model::Item>,
    warnings: &mut Vec<String>,
) {
    let find = |kind: &'static str, q: &str| {
        root.children_named(kind)
            .find(|e| e.attr("name") == Some(local(q)))
    };
    for service in root.children_named("service") {
        let sname = service.attr("name").unwrap_or("Service").to_owned();
        for ep in service.children_named("endpoint") {
            let ename = ep.attr("name").unwrap_or("Endpoint").to_owned();
            let Some(binding) = ep.attr("binding").and_then(|b| find("binding", b)) else {
                warn(
                    warnings,
                    format!("endpoint `{ename}`: binding not found; skipped"),
                );
                continue;
            };
            if binding.attr("type") != Some(NS_WSDL2_SOAP) {
                warn(
                    warnings,
                    format!("endpoint `{ename}`: only SOAP bindings are supported; skipped"),
                );
                continue;
            }
            let ver = if binding.attr("version") == Some("1.1") {
                Ver::V11
            } else {
                Ver::V12
            };
            let url = ep.attr("address").unwrap_or("").to_owned();
            let iface_name = binding
                .attr("interface")
                .or_else(|| service.attr("interface"));
            let Some(iface) = iface_name.and_then(|i| find("interface", i)) else {
                warn(
                    warnings,
                    format!("endpoint `{ename}`: interface not found; skipped"),
                );
                continue;
            };
            for op in iface.children_named("operation") {
                let oname = op.attr("name").unwrap_or("Operation");
                let action = binding
                    .children_named("operation")
                    .find(|b| b.attr("ref").map(local) == Some(oname))
                    .and_then(|b| b.attr("action"));
                let mut body = String::new();
                match op.child("input").and_then(|i| i.attr("element")) {
                    Some("#none") | None => {}
                    Some(e @ ("#any" | "#other")) => {
                        warn(
                            warnings,
                            format!("operation `{oname}`: input element `{e}` has no sample"),
                        );
                    }
                    Some(e) => part_element(g, e, &mut body, 2, &mut Vec::new(), warnings),
                }
                let env = envelope(ver, g, &body);
                let req = build_request(oname, &url, ver, action, env, doc_of(op));
                place(items, &[sname.clone(), ename.clone()], req);
            }
        }
    }
    if root.children_named("service").next().is_none() {
        warn(
            warnings,
            "the WSDL has no <service>; no endpoint URL to generate requests for",
        );
    }
}
