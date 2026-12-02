//! SOAP helpers: a small XML tree, SOAP 1.1/1.2 response and Fault parsing,
//! and WS-Security `UsernameToken` headers (OASIS WSS 1.0).
//!
//! Everything here is pure (strings in, values out) so scripts, tests and the
//! WSDL importer can share it. The XML tree is namespace-agnostic: lookups use
//! local names, and element prefixes are kept only for re-serialisation.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;
use serde_json::{Map, Value};
use sha1::{Digest, Sha1};
use thiserror::Error;

/// Maximum element nesting accepted by [`parse_xml`].
const MAX_DEPTH: usize = 256;

/// SOAP envelope namespace for 1.1.
pub const NS_SOAP11: &str = "http://schemas.xmlsoap.org/soap/envelope/";
/// SOAP envelope namespace for 1.2.
pub const NS_SOAP12: &str = "http://www.w3.org/2003/05/soap-envelope";
/// WS-Security 1.0 secext namespace.
pub const NS_WSSE: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd";
/// WS-Security utility namespace.
pub const NS_WSU: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd";
/// UsernameToken profile `PasswordText` type URI.
pub const PASSWORD_TEXT: &str = "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordText";
/// UsernameToken profile `PasswordDigest` type URI.
pub const PASSWORD_DIGEST: &str = "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordDigest";
/// Base64 encoding type URI for the nonce.
pub const ENCODING_BASE64: &str = "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary";

/// Errors from SOAP/XML parsing.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SoapError {
    /// The text is not well-formed XML.
    #[error("invalid XML: {0}")]
    Xml(String),
    /// The XML is not a SOAP envelope.
    #[error("not a SOAP envelope: {0}")]
    NotSoap(String),
}

/// One XML element (a minimal namespace-agnostic tree).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Xml {
    /// Qualified name as written, e.g. `soap:Envelope`.
    pub name: String,
    /// Attributes in document order (qualified names, unescaped values).
    pub attrs: Vec<(String, String)>,
    /// Child elements in document order.
    pub children: Vec<Xml>,
    /// Concatenated character data directly inside this element.
    pub text: String,
}

impl Xml {
    /// Element name without its prefix.
    pub fn local(&self) -> &str {
        local_name(&self.name)
    }

    /// Prefix of the element name (empty when unprefixed).
    pub fn prefix(&self) -> &str {
        self.name.rsplit_once(':').map_or("", |(p, _)| p)
    }

    /// Value of the attribute whose local name is `name`.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| local_name(k) == name)
            .map(|(_, v)| v.as_str())
    }

    /// Namespace URI bound to `prefix` (`""` = default) by this element.
    pub fn xmlns(&self, prefix: &str) -> Option<&str> {
        let want = if prefix.is_empty() {
            "xmlns".to_owned()
        } else {
            format!("xmlns:{prefix}")
        };
        self.attrs
            .iter()
            .find(|(k, _)| *k == want)
            .map(|(_, v)| v.as_str())
    }

    /// First child with local name `name`.
    pub fn child(&self, name: &str) -> Option<&Xml> {
        self.children.iter().find(|c| c.local() == name)
    }

    /// All children with local name `name`.
    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Xml> + 'a {
        self.children.iter().filter(move |c| c.local() == name)
    }

    /// Trimmed character data.
    pub fn text_trim(&self) -> &str {
        self.text.trim()
    }
}

fn local_name(q: &str) -> &str {
    q.rsplit_once(':').map_or(q, |(_, l)| l)
}

fn start_element(e: &BytesStart<'_>) -> Result<Xml, SoapError> {
    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let mut attrs = Vec::new();
    for a in e.attributes() {
        let a = a.map_err(|e| SoapError::Xml(e.to_string()))?;
        let key = String::from_utf8_lossy(a.key.as_ref()).into_owned();
        let val = a
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map_err(|e| SoapError::Xml(e.to_string()))?
            .into_owned();
        attrs.push((key, val));
    }
    Ok(Xml {
        name,
        attrs,
        children: vec![],
        text: String::new(),
    })
}

/// Parse `input` into an [`Xml`] tree (root element). DTDs are never processed.
pub fn parse_xml(input: &str) -> Result<Xml, SoapError> {
    let mut reader = Reader::from_str(input);
    let mut stack: Vec<Xml> = Vec::new();
    let mut root: Option<Xml> = None;
    loop {
        let ev = reader
            .read_event()
            .map_err(|e| SoapError::Xml(e.to_string()))?;
        match ev {
            Event::Start(e) => {
                if stack.len() >= MAX_DEPTH {
                    return Err(SoapError::Xml("document is nested too deeply".into()));
                }
                stack.push(start_element(&e)?);
            }
            Event::Empty(e) => {
                let el = start_element(&e)?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(el),
                    None => root = root.or(Some(el)),
                }
            }
            Event::End(_) => {
                let Some(el) = stack.pop() else {
                    return Err(SoapError::Xml("unbalanced end tag".into()));
                };
                match stack.last_mut() {
                    Some(parent) => parent.children.push(el),
                    None => root = root.or(Some(el)),
                }
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    let s = t.decode().map_err(|e| SoapError::Xml(e.to_string()))?;
                    top.text.push_str(&s);
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    let s = t.decode().map_err(|e| SoapError::Xml(e.to_string()))?;
                    top.text.push_str(&s);
                }
            }
            Event::GeneralRef(r) => {
                if let Some(top) = stack.last_mut() {
                    if let Ok(Some(c)) = r.resolve_char_ref() {
                        top.text.push(c);
                    } else {
                        match &*r {
                            b"lt" => top.text.push('<'),
                            b"gt" => top.text.push('>'),
                            b"amp" => top.text.push('&'),
                            b"quot" => top.text.push('"'),
                            b"apos" => top.text.push('\''),
                            _ => {}
                        }
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err(SoapError::Xml("unexpected end of document".into()));
    }
    root.ok_or_else(|| SoapError::Xml("empty document".into()))
}

/// Convert an element to JSON: leaf text becomes a string; otherwise an object
/// with `@attr` entries (namespace declarations omitted), `#text`, and child
/// elements by local name (repeated names become arrays).
pub fn xml_to_json(el: &Xml) -> Value {
    let attrs: Vec<_> = el
        .attrs
        .iter()
        .filter(|(k, _)| k != "xmlns" && !k.starts_with("xmlns:"))
        .collect();
    if attrs.is_empty() && el.children.is_empty() {
        return Value::String(el.text_trim().to_owned());
    }
    let mut m = Map::new();
    for (k, v) in attrs {
        m.insert(format!("@{}", local_name(k)), Value::String(v.clone()));
    }
    if !el.text_trim().is_empty() {
        m.insert("#text".into(), Value::String(el.text_trim().to_owned()));
    }
    for c in &el.children {
        let v = xml_to_json(c);
        match m.get_mut(c.local()) {
            Some(Value::Array(a)) => a.push(v),
            Some(existing) => {
                let first = existing.take();
                *existing = Value::Array(vec![first, v]);
            }
            None => {
                m.insert(c.local().to_owned(), v);
            }
        }
    }
    Value::Object(m)
}

/// SOAP protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoapVersion {
    /// SOAP 1.1.
    V11,
    /// SOAP 1.2.
    V12,
}

/// A SOAP Fault (1.1 `faultcode/faultstring/detail`, 1.2 `Code/Reason/Detail`).
#[derive(Debug, Clone, PartialEq)]
pub struct SoapFault {
    /// Fault code (1.2: `Code/Value`).
    pub faultcode: String,
    /// Human-readable reason (1.2: first `Reason/Text`).
    pub faultstring: String,
    /// Fault actor (1.1) or role (1.2), if any.
    pub faultactor: Option<String>,
    /// Detail payload as JSON, if any.
    pub detail: Option<Value>,
}

impl SoapFault {
    /// `{faultcode, faultstring, faultactor, detail}` as JSON.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "faultcode": self.faultcode,
            "faultstring": self.faultstring,
            "faultactor": self.faultactor,
            "detail": self.detail,
        })
    }
}

/// A parsed SOAP response.
#[derive(Debug, Clone, PartialEq)]
pub struct SoapResponse {
    /// Envelope version.
    pub version: SoapVersion,
    /// The fault, when the body carries one.
    pub fault: Option<SoapFault>,
    /// Header blocks as JSON (`null` when absent).
    pub header: Value,
    /// Body contents as JSON (children of `Body` keyed by local name).
    pub body: Value,
}

impl SoapResponse {
    /// `{fault, body}` as JSON (what `pm.response.soap()` returns).
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "fault": self.fault.as_ref().map(SoapFault::to_json),
            "body": self.body,
        })
    }
}

fn fault_from(version: SoapVersion, f: &Xml) -> SoapFault {
    let t = |x: Option<&Xml>| x.map_or(String::new(), |c| c.text_trim().to_owned());
    match version {
        SoapVersion::V11 => SoapFault {
            faultcode: t(f.child("faultcode")),
            faultstring: t(f.child("faultstring")),
            faultactor: f.child("faultactor").map(|c| c.text_trim().to_owned()),
            detail: f.child("detail").map(xml_to_json),
        },
        SoapVersion::V12 => SoapFault {
            faultcode: t(f.child("Code").and_then(|c| c.child("Value"))),
            faultstring: t(f.child("Reason").and_then(|r| r.child("Text"))),
            faultactor: f.child("Role").map(|c| c.text_trim().to_owned()),
            detail: f.child("Detail").map(xml_to_json),
        },
    }
}

/// Parse a SOAP 1.1 or 1.2 response envelope, extracting any Fault.
pub fn parse_response(text: &str) -> Result<SoapResponse, SoapError> {
    let root = parse_xml(text)?;
    if root.local() != "Envelope" {
        return Err(SoapError::NotSoap(format!(
            "root element is `{}`, expected Envelope",
            root.name
        )));
    }
    let version = match root.xmlns(root.prefix()) {
        Some(NS_SOAP11) => SoapVersion::V11,
        Some(NS_SOAP12) => SoapVersion::V12,
        other => {
            return Err(SoapError::NotSoap(format!(
                "unknown envelope namespace {}",
                other.unwrap_or("(none)")
            )));
        }
    };
    let body = root
        .child("Body")
        .ok_or_else(|| SoapError::NotSoap("missing Body".into()))?;
    let fault = body.child("Fault").map(|f| fault_from(version, f));
    Ok(SoapResponse {
        version,
        fault,
        header: root.child("Header").map_or(Value::Null, xml_to_json),
        body: xml_to_json(body),
    })
}

/// Escape text for XML element content and attribute values.
pub fn xml_escape(s: &str) -> String {
    quick_xml::escape::escape(s).into_owned()
}

/// WS-Security `PasswordDigest`: `Base64(SHA-1(nonce + created + password))`.
pub fn password_digest(nonce: &[u8], created: &str, password: &str) -> String {
    let mut h = Sha1::new();
    h.update(nonce);
    h.update(created.as_bytes());
    h.update(password.as_bytes());
    STANDARD.encode(h.finalize())
}

/// How the password appears in a `UsernameToken`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordKind {
    /// Plain `PasswordText`.
    Text,
    /// `PasswordDigest` with nonce and created.
    Digest,
}

/// Build a `<wsse:Security>` header block holding a `UsernameToken`.
///
/// For [`PasswordKind::Digest`] the `nonce` bytes and `created` timestamp are
/// part of the digest and emitted in the token. For `Text`, `nonce` and
/// `created` are included only when given.
pub fn username_token_header(
    username: &str,
    password: &str,
    kind: PasswordKind,
    nonce: Option<&[u8]>,
    created: Option<&str>,
) -> String {
    let mut s = format!(
        "<wsse:Security xmlns:wsse=\"{NS_WSSE}\" xmlns:wsu=\"{NS_WSU}\"><wsse:UsernameToken><wsse:Username>{}</wsse:Username>",
        xml_escape(username)
    );
    match kind {
        PasswordKind::Text => s.push_str(&format!(
            "<wsse:Password Type=\"{PASSWORD_TEXT}\">{}</wsse:Password>",
            xml_escape(password)
        )),
        PasswordKind::Digest => {
            let digest = password_digest(nonce.unwrap_or(&[]), created.unwrap_or(""), password);
            s.push_str(&format!(
                "<wsse:Password Type=\"{PASSWORD_DIGEST}\">{digest}</wsse:Password>"
            ));
        }
    }
    if let Some(n) = nonce {
        s.push_str(&format!(
            "<wsse:Nonce EncodingType=\"{ENCODING_BASE64}\">{}</wsse:Nonce>",
            STANDARD.encode(n)
        ));
    }
    if let Some(c) = created {
        s.push_str(&format!("<wsu:Created>{}</wsu:Created>", xml_escape(c)));
    }
    s.push_str("</wsse:UsernameToken></wsse:Security>");
    s
}

/// Like [`username_token_header`] with a fresh random nonce and the current
/// UTC time as `created`, the normal way to sign a live request.
pub fn username_token_now(username: &str, password: &str, kind: PasswordKind) -> String {
    let nonce = uuid::Uuid::new_v4();
    let created = utc_now();
    username_token_header(
        username,
        password,
        kind,
        Some(nonce.as_bytes()),
        Some(&created),
    )
}

/// Insert `header_block` into the envelope's `Header` (created if missing).
/// Returns `None` when `envelope` has no recognisable `Envelope`/`Body`.
pub fn insert_header_block(envelope: &str, header_block: &str) -> Option<String> {
    let root = parse_xml(envelope).ok()?;
    if root.local() != "Envelope" {
        return None;
    }
    let p = root.prefix();
    let tag = |n: &str| {
        if p.is_empty() {
            n.to_owned()
        } else {
            format!("{p}:{n}")
        }
    };
    if root.child("Header").is_some() {
        let at = envelope.find(&format!("<{}", tag("Header")))?;
        let gt = envelope[at..].find('>')? + at;
        if envelope[..gt].ends_with('/') {
            let head = &envelope[..gt - 1];
            return Some(format!(
                "{head}>{header_block}</{}>{}",
                tag("Header"),
                &envelope[gt + 1..]
            ));
        }
        let mut out = String::with_capacity(envelope.len() + header_block.len());
        out.push_str(&envelope[..=gt]);
        out.push_str(header_block);
        out.push_str(&envelope[gt + 1..]);
        Some(out)
    } else {
        let at = envelope.find(&format!("<{}", tag("Body")))?;
        Some(format!(
            "{}<{h}>{header_block}</{h}>{}",
            &envelope[..at],
            &envelope[at..],
            h = tag("Header")
        ))
    }
}

fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAULT11: &str = r#"<?xml version="1.0"?>
<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/"><soap:Body>
<soap:Fault><faultcode>soap:Server</faultcode><faultstring>Boom &amp; bust</faultstring>
<detail><err:Code xmlns:err="urn:e">42</err:Code></detail></soap:Fault></soap:Body></soap:Envelope>"#;

    const FAULT12: &str = r#"<env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope"><env:Body>
<env:Fault><env:Code><env:Value>env:Sender</env:Value></env:Code>
<env:Reason><env:Text xml:lang="en">Bad input</env:Text></env:Reason>
<env:Detail><m:Max xmlns:m="urn:m">10</m:Max></env:Detail></env:Fault></env:Body></env:Envelope>"#;

    #[test]
    fn fault_11() {
        let r = parse_response(FAULT11).unwrap();
        assert_eq!(r.version, SoapVersion::V11);
        let f = r.fault.unwrap();
        assert_eq!(f.faultcode, "soap:Server");
        assert_eq!(f.faultstring, "Boom & bust");
        assert_eq!(f.detail.unwrap()["Code"], "42");
    }

    #[test]
    fn fault_12() {
        let r = parse_response(FAULT12).unwrap();
        assert_eq!(r.version, SoapVersion::V12);
        let f = r.fault.unwrap();
        assert_eq!(f.faultcode, "env:Sender");
        assert_eq!(f.faultstring, "Bad input");
        assert_eq!(f.detail.unwrap()["Max"], "10");
    }

    #[test]
    fn success_body() {
        let r = parse_response(
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body>
<AddResponse xmlns="http://tempuri.org/"><AddResult>5</AddResult></AddResponse></s:Body></s:Envelope>"#,
        )
        .unwrap();
        assert!(r.fault.is_none());
        assert_eq!(r.body["AddResponse"]["AddResult"], "5");
        assert_eq!(r.to_json()["fault"], Value::Null);
    }

    #[test]
    fn rejects_non_soap() {
        assert!(matches!(parse_response("<a/>"), Err(SoapError::NotSoap(_))));
        assert!(matches!(parse_response("<a>"), Err(SoapError::Xml(_))));
    }

    #[test]
    fn repeated_children_become_arrays() {
        let x = parse_xml("<a><b>1</b><b>2</b><c x=\"y\"/></a>").unwrap();
        let j = xml_to_json(&x);
        assert_eq!(j["b"], serde_json::json!(["1", "2"]));
        assert_eq!(j["c"]["@x"], "y");
    }

    // Inputs from the OASIS UsernameToken Profile 1.0 example (section 3.1); the
    // expected digest is SHA-1(nonce bytes + created + password) computed
    // independently with Python hashlib (the spec prints an illustrative value).
    #[test]
    fn digest_oasis_example() {
        let nonce = STANDARD.decode("WScqanjCEAC4mQoBE07sAQ==").unwrap();
        assert_eq!(
            password_digest(&nonce, "2003-07-16T01:24:32Z", "taadtaadpstcsm"),
            "AtYMdWClJo7PIuTpqmhmEEoEZyc="
        );
    }

    #[test]
    fn header_and_insert() {
        let nonce = STANDARD.decode("WScqanjCEAC4mQoBE07sAQ==").unwrap();
        let h = username_token_header(
            "NNK",
            "taadtaadpstcsm",
            PasswordKind::Digest,
            Some(&nonce),
            Some("2003-07-16T01:24:32Z"),
        );
        assert!(h.contains("AtYMdWClJo7PIuTpqmhmEEoEZyc="));
        assert!(h.contains("<wsu:Created>2003-07-16T01:24:32Z</wsu:Created>"));
        let env = "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body/></s:Envelope>";
        let out = insert_header_block(env, &h).unwrap();
        let root = parse_xml(&out).unwrap();
        assert!(
            root.child("Header")
                .unwrap()
                .child("Security")
                .unwrap()
                .child("UsernameToken")
                .is_some()
        );
        let again = insert_header_block(&out, "<x/>").unwrap();
        assert!(
            parse_xml(&again)
                .unwrap()
                .child("Header")
                .unwrap()
                .child("x")
                .is_some()
        );
        assert!(username_token_now("u", "p", PasswordKind::Text).contains("PasswordText"));
    }
}
