//! Hardened XML parsing, exclusive canonicalization and XML-DSig verification for SAML.
//!
//! Design (every rule closes a known SAML attack class):
//! * DTDs, entity declarations, comments and processing instructions are **rejected**
//!   (XXE, entity expansion, comment-splitting of `NameID`);
//! * `ID` attributes must be unique in the document (signature wrapping by ID clash);
//! * a `Signature` is only valid as a direct child of the element it references
//!   (enveloped), with one `Reference`, and only the enveloped-signature and exclusive
//!   c14n transforms; the caller then consumes data **from the same parsed tree** that was
//!   verified, so what is verified is what is used;
//! * keys come only from configuration, never from `KeyInfo` in the message;
//! * SHA-1 based signatures and digests are refused.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use aws_lc_rs::signature as lc;
use base64::Engine;
use quick_xml::Reader;
use quick_xml::events::Event;
use sha2::{Digest, Sha256, Sha384, Sha512};
use subtle::ConstantTimeEq;

/// XML Signature namespace.
pub const NS_DS: &str = "http://www.w3.org/2000/09/xmldsig#";
const NS_XML: &str = "http://www.w3.org/XML/1998/namespace";
const ALG_EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const ALG_ENVELOPED: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
const MAX_BYTES: usize = 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_ELEMENTS: usize = 20_000;

/// Why a document was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct DsigError(pub String);

fn err<T>(m: &str) -> Result<T, DsigError> {
    Err(DsigError(m.to_string()))
}

/// One attribute (namespace declarations are kept apart).
#[derive(Debug, Clone)]
pub struct Attr {
    ns: String,
    prefix: String,
    /// Local name.
    pub local: String,
    /// Normalized value.
    pub value: String,
}

/// A child node.
#[derive(Debug, Clone)]
pub enum Child {
    /// Element (arena index).
    Elem(usize),
    /// Character data.
    Text(String),
}

/// An element in the arena.
#[derive(Debug, Clone)]
pub struct Elem {
    /// Namespace URI (empty = none).
    pub ns: String,
    prefix: String,
    /// Local name.
    pub local: String,
    /// Attributes without `xmlns` declarations.
    pub attrs: Vec<Attr>,
    decls: Vec<(String, String)>,
    /// Child nodes in document order.
    pub children: Vec<Child>,
    /// Parent element.
    pub parent: Option<usize>,
}

/// A parsed document: arena of elements, root at index 0.
#[derive(Debug)]
pub struct Doc {
    /// All elements; index 0 is the root.
    pub elems: Vec<Elem>,
    ids: HashMap<String, usize>,
}

fn resolve_ns(elems: &[Elem], mut at: Option<usize>, prefix: &str) -> Option<String> {
    if prefix == "xml" {
        return Some(NS_XML.to_string());
    }
    while let Some(i) = at {
        if let Some((_, u)) = elems[i].decls.iter().find(|(p, _)| p == prefix) {
            return Some(u.clone());
        }
        at = elems[i].parent;
    }
    if prefix.is_empty() {
        Some(String::new())
    } else {
        None
    }
}

fn split_qname(q: &str) -> (&str, &str) {
    match q.split_once(':') {
        Some((p, l)) => (p, l),
        None => ("", q),
    }
}

impl Doc {
    /// Parse `xml` with all hardening rules applied.
    pub fn parse(xml: &str) -> Result<Doc, DsigError> {
        if xml.len() > MAX_BYTES {
            return err("document too large");
        }
        // XML line-end normalization.
        let norm = xml.replace("\r\n", "\n").replace('\r', "\n");
        let mut rd = Reader::from_str(&norm);
        let mut elems: Vec<Elem> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        let mut done_root = false;
        let mut text = String::new();
        loop {
            let ev = rd
                .read_event()
                .map_err(|e| DsigError(format!("xml: {e}")))?;
            match ev {
                Event::Start(_) | Event::Empty(_) => {
                    let empty = matches!(ev, Event::Empty(_));
                    let (Event::Start(e) | Event::Empty(e)) = &ev else {
                        return err("unreachable");
                    };
                    flush_text(&mut text, &mut elems, &stack)?;
                    if stack.is_empty() && done_root {
                        return err("multiple roots");
                    }
                    if stack.len() >= MAX_DEPTH || elems.len() >= MAX_ELEMENTS {
                        return err("document too deep or large");
                    }
                    let qn = std::str::from_utf8(e.name().as_ref())
                        .map_err(|_| DsigError("bad name".into()))?
                        .to_string();
                    let mut decls = Vec::new();
                    let mut raw_attrs: Vec<(String, String)> = Vec::new();
                    for a in e.attributes() {
                        let a = a.map_err(|e| DsigError(format!("attribute: {e}")))?;
                        let k = std::str::from_utf8(a.key.as_ref())
                            .map_err(|_| DsigError("bad attribute".into()))?
                            .to_string();
                        let v = a
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map_err(|e| DsigError(format!("attribute value: {e}")))?
                            .into_owned();
                        if k == "xmlns" {
                            decls.push((String::new(), v));
                        } else if let Some(p) = k.strip_prefix("xmlns:") {
                            if p == "xmlns" || p == "xml" || v.is_empty() {
                                return err("illegal namespace declaration");
                            }
                            decls.push((p.to_string(), v));
                        } else {
                            raw_attrs.push((k, v));
                        }
                    }
                    let idx = elems.len();
                    let parent = stack.last().copied();
                    let (pfx, local) = split_qname(&qn);
                    elems.push(Elem {
                        ns: String::new(),
                        prefix: pfx.to_string(),
                        local: local.to_string(),
                        attrs: vec![],
                        decls,
                        children: vec![],
                        parent,
                    });
                    let ns = resolve_ns(&elems, Some(idx), pfx)
                        .ok_or_else(|| DsigError("unbound element prefix".into()))?;
                    elems[idx].ns = ns;
                    let mut attrs = Vec::new();
                    for (k, v) in raw_attrs {
                        let (p, l) = split_qname(&k);
                        let ns = if p.is_empty() {
                            String::new()
                        } else {
                            resolve_ns(&elems, Some(idx), p)
                                .ok_or_else(|| DsigError("unbound attribute prefix".into()))?
                        };
                        if attrs.iter().any(|x: &Attr| x.ns == ns && x.local == l) {
                            return err("duplicate attribute");
                        }
                        attrs.push(Attr {
                            ns,
                            prefix: p.to_string(),
                            local: l.to_string(),
                            value: v,
                        });
                    }
                    elems[idx].attrs = attrs;
                    if let Some(p) = parent {
                        elems[p].children.push(Child::Elem(idx));
                    }
                    if empty {
                        if stack.is_empty() {
                            done_root = true;
                        }
                    } else {
                        stack.push(idx);
                    }
                }
                Event::End(_) => {
                    flush_text(&mut text, &mut elems, &stack)?;
                    stack.pop();
                    if stack.is_empty() {
                        done_root = true;
                    }
                }
                Event::Text(t) => {
                    let s = t.decode().map_err(|e| DsigError(format!("text: {e}")))?;
                    if stack.is_empty() {
                        if !s.trim().is_empty() {
                            return err("text outside root");
                        }
                    } else {
                        text.push_str(&s);
                    }
                }
                Event::CData(c) => {
                    if stack.is_empty() {
                        return err("cdata outside root");
                    }
                    let s = c.decode().map_err(|e| DsigError(format!("cdata: {e}")))?;
                    text.push_str(&s);
                }
                Event::GeneralRef(r) => {
                    if stack.is_empty() {
                        return err("reference outside root");
                    }
                    if let Some(c) = r
                        .resolve_char_ref()
                        .map_err(|e| DsigError(format!("char ref: {e}")))?
                    {
                        text.push(c);
                    } else {
                        let name = r.decode().map_err(|e| DsigError(format!("ref: {e}")))?;
                        text.push(match name.as_ref() {
                            "lt" => '<',
                            "gt" => '>',
                            "amp" => '&',
                            "quot" => '"',
                            "apos" => '\'',
                            _ => return err("undefined entity"),
                        });
                    }
                }
                Event::Comment(_) => return err("comments are not allowed"),
                Event::PI(_) => return err("processing instructions are not allowed"),
                Event::DocType(_) => return err("DTD is not allowed"),
                Event::Decl(_) => {}
                Event::Eof => break,
            }
        }
        if !stack.is_empty() || elems.is_empty() {
            return err("unterminated document");
        }
        let mut ids = HashMap::new();
        for (i, e) in elems.iter().enumerate() {
            for a in &e.attrs {
                if a.ns.is_empty() && a.local == "ID" && ids.insert(a.value.clone(), i).is_some() {
                    return err("duplicate ID");
                }
            }
        }
        Ok(Doc { elems, ids })
    }

    /// Element lookup by `ID`.
    pub fn by_id(&self, id: &str) -> Option<usize> {
        self.ids.get(id).copied()
    }

    /// Direct child elements with the given namespace and local name.
    pub fn kids(&self, at: usize, ns: &str, local: &str) -> Vec<usize> {
        self.elems[at]
            .children
            .iter()
            .filter_map(|c| match c {
                Child::Elem(i) if self.elems[*i].ns == ns && self.elems[*i].local == local => {
                    Some(*i)
                }
                _ => None,
            })
            .collect()
    }

    /// All direct child elements.
    pub fn child_elems(&self, at: usize) -> Vec<usize> {
        self.elems[at]
            .children
            .iter()
            .filter_map(|c| match c {
                Child::Elem(i) => Some(*i),
                Child::Text(_) => None,
            })
            .collect()
    }

    /// All elements (anywhere) with the given namespace and local name.
    pub fn all(&self, ns: &str, local: &str) -> Vec<usize> {
        (0..self.elems.len())
            .filter(|&i| self.elems[i].ns == ns && self.elems[i].local == local)
            .collect()
    }

    /// Value of a no-namespace attribute.
    pub fn attr(&self, at: usize, name: &str) -> Option<&str> {
        self.elems[at]
            .attrs
            .iter()
            .find(|a| a.ns.is_empty() && a.local == name)
            .map(|a| a.value.as_str())
    }

    /// Text content of an element that has only text (no child elements).
    pub fn text_only(&self, at: usize) -> Option<String> {
        let mut s = String::new();
        for c in &self.elems[at].children {
            match c {
                Child::Text(t) => s.push_str(t),
                Child::Elem(_) => return None,
            }
        }
        Some(s)
    }

    /// Whether `anc` is `at` or one of its ancestors.
    pub fn is_within(&self, at: usize, anc: usize) -> bool {
        let mut cur = Some(at);
        while let Some(i) = cur {
            if i == anc {
                return true;
            }
            cur = self.elems[i].parent;
        }
        false
    }
}

fn flush_text(text: &mut String, elems: &mut [Elem], stack: &[usize]) -> Result<(), DsigError> {
    if text.is_empty() {
        return Ok(());
    }
    let Some(&top) = stack.last() else {
        text.clear();
        return Ok(());
    };
    elems[top].children.push(Child::Text(std::mem::take(text)));
    Ok(())
}

// ------------------------------------------------------------------ c14n

fn esc_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

fn esc_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

impl Doc {
    /// Exclusive canonical XML 1.0 (without comments) of the subtree at `at`, omitting
    /// the element `skip` (the enveloped signature) and honouring `inclusive` prefixes.
    pub fn exc_c14n(
        &self,
        at: usize,
        skip: Option<usize>,
        inclusive: &[String],
    ) -> Result<String, DsigError> {
        let mut out = String::new();
        self.c14n_rec(at, skip, inclusive, &BTreeMap::new(), &mut out)?;
        Ok(out)
    }

    fn c14n_rec(
        &self,
        at: usize,
        skip: Option<usize>,
        inclusive: &[String],
        rendered: &BTreeMap<String, String>,
        out: &mut String,
    ) -> Result<(), DsigError> {
        let e = &self.elems[at];
        let mut used: BTreeSet<String> = BTreeSet::new();
        used.insert(e.prefix.clone());
        for a in &e.attrs {
            if !a.prefix.is_empty() && a.prefix != "xml" {
                used.insert(a.prefix.clone());
            }
        }
        for p in inclusive {
            let p = if p == "#default" { "" } else { p.as_str() };
            used.insert(p.to_string());
        }
        let mut rendered = rendered.clone();
        let mut decl_out = String::new();
        for p in &used {
            if p == "xml" {
                continue;
            }
            let Some(uri) = resolve_ns(&self.elems, Some(at), p) else {
                // An inclusive prefix that is not in scope is ignored.
                if inclusive.iter().any(|x| x == p) {
                    continue;
                }
                return err("unbound prefix");
            };
            let cur = rendered.get(p).cloned().unwrap_or_default();
            if uri != cur {
                if p.is_empty() {
                    decl_out.push_str(" xmlns=\"");
                } else {
                    decl_out.push_str(" xmlns:");
                    decl_out.push_str(p);
                    decl_out.push_str("=\"");
                }
                esc_attr(&uri, &mut decl_out);
                decl_out.push('"');
                rendered.insert(p.clone(), uri);
            }
        }
        out.push('<');
        if !e.prefix.is_empty() {
            out.push_str(&e.prefix);
            out.push(':');
        }
        out.push_str(&e.local);
        out.push_str(&decl_out);
        let mut attrs: Vec<&Attr> = e.attrs.iter().collect();
        attrs.sort_by(|a, b| (&a.ns, &a.local).cmp(&(&b.ns, &b.local)));
        for a in attrs {
            out.push(' ');
            if !a.prefix.is_empty() {
                out.push_str(&a.prefix);
                out.push(':');
            }
            out.push_str(&a.local);
            out.push_str("=\"");
            esc_attr(&a.value, out);
            out.push('"');
        }
        out.push('>');
        for c in &e.children {
            match c {
                Child::Text(t) => esc_text(t, out),
                Child::Elem(i) => {
                    if Some(*i) != skip {
                        self.c14n_rec(*i, skip, inclusive, &rendered, out)?;
                    }
                }
            }
        }
        out.push_str("</");
        if !e.prefix.is_empty() {
            out.push_str(&e.prefix);
            out.push(':');
        }
        out.push_str(&e.local);
        out.push('>');
        Ok(())
    }
}

// ------------------------------------------------------------------ keys

/// A configured IdP signing key.
#[derive(Debug, Clone)]
pub struct TrustedKey {
    kind: KeyKind,
    public: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyKind {
    Rsa,
    P256,
    P384,
}

impl TrustedKey {
    /// Extract the public key of a DER X.509 certificate (RSA, P-256 or P-384).
    pub fn from_cert_der(der: &[u8]) -> Result<TrustedKey, DsigError> {
        use x509_parser::prelude::*;
        let (_, cert) = X509Certificate::from_der(der)
            .map_err(|_| DsigError("certificate is not valid X.509 DER".into()))?;
        let spki = cert.public_key();
        let oid = spki.algorithm.algorithm.to_id_string();
        let public = spki.subject_public_key.data.to_vec();
        let kind = match oid.as_str() {
            "1.2.840.113549.1.1.1" => KeyKind::Rsa,
            "1.2.840.10045.2.1" => {
                let curve = spki
                    .algorithm
                    .parameters
                    .as_ref()
                    .and_then(|p| p.as_oid().ok())
                    .map(|o| o.to_id_string());
                match curve.as_deref() {
                    Some("1.2.840.10045.3.1.7") => KeyKind::P256,
                    Some("1.3.132.0.34") => KeyKind::P384,
                    _ => return err("unsupported EC curve"),
                }
            }
            _ => return err("unsupported key type"),
        };
        Ok(TrustedKey { kind, public })
    }

    /// Decode a PEM or bare-base64 certificate.
    pub fn from_cert_text(text: &str) -> Result<TrustedKey, DsigError> {
        let der = cert_der(text)?;
        Self::from_cert_der(&der)
    }
}

/// DER bytes from a PEM block or bare base64.
pub fn cert_der(text: &str) -> Result<Vec<u8>, DsigError> {
    let b64: String = text
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .flat_map(|l| l.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| DsigError("certificate is not valid base64".into()))
}

fn verify_sig(key: &TrustedKey, alg_uri: &str, msg: &[u8], sig: &[u8]) -> Result<(), DsigError> {
    const B: &str = "http://www.w3.org/2001/04/xmldsig-more#";
    let alg: &'static dyn lc::VerificationAlgorithm = match (key.kind, alg_uri.strip_prefix(B)) {
        (KeyKind::Rsa, Some("rsa-sha256")) => &lc::RSA_PKCS1_2048_8192_SHA256,
        (KeyKind::Rsa, Some("rsa-sha384")) => &lc::RSA_PKCS1_2048_8192_SHA384,
        (KeyKind::Rsa, Some("rsa-sha512")) => &lc::RSA_PKCS1_2048_8192_SHA512,
        (KeyKind::P256, Some("ecdsa-sha256")) => &lc::ECDSA_P256_SHA256_FIXED,
        (KeyKind::P384, Some("ecdsa-sha384")) => &lc::ECDSA_P384_SHA384_FIXED,
        _ => return err("signature algorithm not allowed for this key"),
    };
    lc::UnparsedPublicKey::new(alg, &key.public)
        .verify(msg, sig)
        .map_err(|_| DsigError("signature verification failed".into()))
}

fn digest(uri: &str, data: &[u8]) -> Result<Vec<u8>, DsigError> {
    Ok(match uri {
        "http://www.w3.org/2001/04/xmlenc#sha256" => Sha256::digest(data).to_vec(),
        "http://www.w3.org/2001/04/xmldsig-more#sha384" => Sha384::digest(data).to_vec(),
        "http://www.w3.org/2001/04/xmlenc#sha512" => Sha512::digest(data).to_vec(),
        _ => return err("digest algorithm not allowed"),
    })
}

fn b64(s: &str) -> Result<Vec<u8>, DsigError> {
    let t: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(t)
        .map_err(|_| DsigError("bad base64".into()))
}

fn one(doc: &Doc, at: usize, local: &str) -> Result<usize, DsigError> {
    let v = doc.kids(at, NS_DS, local);
    if v.len() == 1 {
        Ok(v[0])
    } else {
        err("malformed signature structure")
    }
}

fn prefix_list(doc: &Doc, method: usize) -> Result<Vec<String>, DsigError> {
    let mut out = vec![];
    for k in doc.child_elems(method) {
        let e = &doc.elems[k];
        if e.ns == "http://www.w3.org/2001/10/xml-exc-c14n#" && e.local == "InclusiveNamespaces" {
            let pl = doc.attr(k, "PrefixList").unwrap_or("");
            out.extend(pl.split_whitespace().map(str::to_string));
        } else {
            return err("unexpected element in algorithm");
        }
    }
    Ok(out)
}

/// Verify every `ds:Signature` in `doc` against `keys`. Returns the elements that are
/// covered by a valid signature. Any invalid signature rejects the whole document.
pub fn verify_all(doc: &Doc, keys: &[TrustedKey]) -> Result<Vec<usize>, DsigError> {
    let mut covered = Vec::new();
    for sig in doc.all(NS_DS, "Signature") {
        covered.push(verify_one(doc, sig, keys)?);
    }
    Ok(covered)
}

fn verify_one(doc: &Doc, sig: usize, keys: &[TrustedKey]) -> Result<usize, DsigError> {
    let Some(parent) = doc.elems[sig].parent else {
        return err("signature cannot be the root");
    };
    let signed_info = one(doc, sig, "SignedInfo")?;
    let sig_value = one(doc, sig, "SignatureValue")?;
    // Only <SignedInfo>, <SignatureValue>, optional <KeyInfo> and <Object>-free.
    for k in doc.child_elems(sig) {
        let e = &doc.elems[k];
        if e.ns != NS_DS
            || !matches!(
                e.local.as_str(),
                "SignedInfo" | "SignatureValue" | "KeyInfo"
            )
        {
            return err("unexpected element in Signature");
        }
    }
    let cm = one(doc, signed_info, "CanonicalizationMethod")?;
    if doc.attr(cm, "Algorithm") != Some(ALG_EXC_C14N) {
        return err("only exclusive c14n without comments is supported");
    }
    let si_prefixes = prefix_list(doc, cm)?;
    let sm = one(doc, signed_info, "SignatureMethod")?;
    let sm_alg = doc
        .attr(sm, "Algorithm")
        .ok_or_else(|| DsigError("missing SignatureMethod".into()))?
        .to_string();
    let refs = doc.kids(signed_info, NS_DS, "Reference");
    if refs.len() != 1 || doc.child_elems(signed_info).len() != 3 {
        return err("exactly one Reference is required");
    }
    let r = refs[0];
    let uri = doc
        .attr(r, "URI")
        .and_then(|u| u.strip_prefix('#'))
        .ok_or_else(|| DsigError("Reference must be a same-document #ID".into()))?;
    let target = doc
        .by_id(uri)
        .ok_or_else(|| DsigError("Reference target not found".into()))?;
    // Enveloped only: the signed element is the Signature's parent, nothing else.
    if target != parent {
        return err("signature does not cover its parent element");
    }
    // Transforms: enveloped-signature, then exclusive c14n (nothing else).
    let tf = one(doc, r, "Transforms")?;
    let mut enveloped = false;
    let mut c14n_prefixes: Vec<String> = vec![];
    let mut saw_c14n = false;
    for t in doc.kids(tf, NS_DS, "Transform") {
        match doc.attr(t, "Algorithm") {
            Some(ALG_ENVELOPED) if !enveloped && !saw_c14n => enveloped = true,
            Some(ALG_EXC_C14N) if !saw_c14n => {
                saw_c14n = true;
                c14n_prefixes = prefix_list(doc, t)?;
            }
            _ => return err("transform not allowed"),
        }
    }
    if !enveloped || doc.child_elems(tf).len() > 2 {
        return err("enveloped-signature transform required");
    }
    let dm = one(doc, r, "DigestMethod")?;
    let dv = one(doc, r, "DigestValue")?;
    let expect = b64(&doc.text_only(dv).unwrap_or_default())?;
    let canon = doc.exc_c14n(target, Some(sig), &c14n_prefixes)?;
    let got = digest(doc.attr(dm, "Algorithm").unwrap_or(""), canon.as_bytes())?;
    if got.len() != expect.len() || !bool::from(got.ct_eq(&expect)) {
        return err("digest mismatch");
    }
    let si_canon = doc.exc_c14n(signed_info, None, &si_prefixes)?;
    let sig_bytes = b64(&doc.text_only(sig_value).unwrap_or_default())?;
    let mut last = DsigError("no trusted key configured".into());
    for k in keys {
        match verify_sig(k, &sm_alg, si_canon.as_bytes(), &sig_bytes) {
            Ok(()) => return Ok(target),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_dtd_comment_pi() {
        assert!(Doc::parse("<!DOCTYPE a [<!ENTITY x \"y\">]><a>&x;</a>").is_err());
        assert!(Doc::parse("<a>x<!-- c -->y</a>").is_err());
        assert!(Doc::parse("<a><?pi x?></a>").is_err());
        assert!(Doc::parse("<a/><b/>").is_err());
        assert!(Doc::parse("<a ID=\"1\"><b ID=\"1\"/></a>").is_err());
        assert!(Doc::parse("<a xmlns:p=\"u\"><p:b p:x=\"1\" p:x=\"2\"/></a>").is_err());
    }

    /// W3C Exclusive XML Canonicalization 1.0, section 3 example (without PrefixList).
    #[test]
    fn exc_c14n_w3c_example() {
        let doc = Doc::parse(
            "<n0:local xmlns:n0=\"foo:bar\" xmlns:n3=\"ftp://example.org\">\
             <n1:elem2 xmlns:n1=\"http://example.net\" xml:lang=\"en-ie\">\
             <n3:stuff xmlns:n3=\"ftp://example.org\"/></n1:elem2></n0:local>",
        )
        .unwrap();
        let e2 = doc.all("http://example.net", "elem2")[0];
        assert_eq!(
            doc.exc_c14n(e2, None, &[]).unwrap(),
            "<n1:elem2 xmlns:n1=\"http://example.net\" xml:lang=\"en-ie\">\
             <n3:stuff xmlns:n3=\"ftp://example.org\"></n3:stuff></n1:elem2>"
        );
    }

    /// W3C example with InclusiveNamespaces PrefixList="#default xsi" is out of scope;
    /// check attribute ordering, escaping and default-namespace handling instead.
    #[test]
    fn exc_c14n_ordering_and_escapes() {
        let doc = Doc::parse(
            "<a xmlns=\"u\" xmlns:z=\"zz\" z:b=\"2\" b=\"x&#xA;&amp;&lt;\">t&gt;<c xmlns=\"\"/>&#13;</a>",
        )
        .unwrap();
        assert_eq!(
            doc.exc_c14n(0, None, &[]).unwrap(),
            "<a xmlns=\"u\" xmlns:z=\"zz\" b=\"x&#xA;&amp;&lt;\" z:b=\"2\">t&gt;<c xmlns=\"\"></c>&#xD;</a>"
        );
    }
}
