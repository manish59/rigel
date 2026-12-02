//! Fixture IdP for SAML tests: keys generated at test time (rcgen) and assertions signed
//! with aws-lc-rs. Documents are written directly in exclusive-c14n form, so the digests
//! and signatures here do not depend on the code under test.
#![allow(dead_code)]

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _, RSA_PKCS1_SHA256, RsaKeyPair,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use sha2::{Digest, Sha256};

pub const NS_SAML: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
pub const NS_SAMLP: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
pub const NS_DS: &str = "http://www.w3.org/2000/09/xmldsig#";
pub const IDP: &str = "https://idp.test/entity";
pub const SP: &str = "http://rigel.test/api/v1/saml/acme/metadata";
pub const ACS: &str = "http://rigel.test/api/v1/saml/acme/acs";

/// An IdP signing key plus its self-signed certificate.
pub struct IdpKey {
    pub cert_pem: String,
    pkcs8: Vec<u8>,
    rsa: bool,
}

pub fn ec_key() -> IdpKey {
    let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let cert = rcgen::CertificateParams::new(vec!["idp.test".into()])
        .unwrap()
        .self_signed(&kp)
        .unwrap();
    IdpKey {
        cert_pem: cert.pem(),
        pkcs8: kp.serialize_der(),
        rsa: false,
    }
}

pub fn rsa_key() -> IdpKey {
    let rsa = RsaKeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
    let der =
        <RsaKeyPair as aws_lc_rs::encoding::AsDer<aws_lc_rs::encoding::Pkcs8V1Der>>::as_der(&rsa)
            .unwrap();
    let kp = rcgen::KeyPair::try_from(der.as_ref()).unwrap();
    let cert = rcgen::CertificateParams::new(vec!["idp.test".into()])
        .unwrap()
        .self_signed(&kp)
        .unwrap();
    IdpKey {
        cert_pem: cert.pem(),
        pkcs8: kp.serialize_der(),
        rsa: true,
    }
}

impl IdpKey {
    fn sign(&self, msg: &[u8]) -> Vec<u8> {
        let rng = SystemRandom::new();
        if self.rsa {
            let kp = RsaKeyPair::from_pkcs8(&self.pkcs8).unwrap();
            let mut sig = vec![0u8; kp.public_modulus_len()];
            kp.sign(&RSA_PKCS1_SHA256, &rng, msg, &mut sig).unwrap();
            sig
        } else {
            let kp =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &self.pkcs8).unwrap();
            let _ = kp.public_key();
            kp.sign(&rng, msg).unwrap().as_ref().to_vec()
        }
    }
    fn alg(&self) -> &'static str {
        if self.rsa {
            "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256"
        } else {
            "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256"
        }
    }
}

/// Which element carries the signature.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Signed {
    Assertion,
    Response,
    Nothing,
}

/// Knobs for one fixture response.
#[derive(Clone)]
pub struct P {
    pub response_id: String,
    pub assertion_id: String,
    pub issuer: String,
    pub audience: String,
    pub recipient: String,
    pub destination: String,
    pub name_id: String,
    pub in_response_to: Option<String>,
    pub issue_instant: String,
    pub not_before: String,
    pub not_on_or_after: String,
    pub sc_not_on_or_after: String,
    pub attrs: Vec<(String, Vec<String>)>,
    pub signed: Signed,
    pub sig_alg_override: Option<String>,
}

pub fn ts(offset_secs: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(offset_secs))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

impl P {
    pub fn new(name_id: &str) -> P {
        let n = hex::encode(rand::random::<[u8; 8]>());
        P {
            response_id: format!("_r{n}"),
            assertion_id: format!("_a{n}"),
            issuer: IDP.into(),
            audience: SP.into(),
            recipient: ACS.into(),
            destination: ACS.into(),
            name_id: name_id.into(),
            in_response_to: None,
            issue_instant: ts(-5),
            not_before: ts(-60),
            not_on_or_after: ts(300),
            sc_not_on_or_after: ts(300),
            attrs: vec![],
            signed: Signed::Assertion,
            sig_alg_override: None,
        }
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

/// The assertion in canonical form, without a signature.
pub fn assertion_canon(p: &P) -> String {
    let mut attrs = String::new();
    if !p.attrs.is_empty() {
        attrs.push_str("<saml:AttributeStatement>");
        for (n, vs) in &p.attrs {
            attrs.push_str(&format!("<saml:Attribute Name=\"{}\">", esc(n)));
            for v in vs {
                attrs.push_str(&format!(
                    "<saml:AttributeValue>{}</saml:AttributeValue>",
                    esc(v)
                ));
            }
            attrs.push_str("</saml:Attribute>");
        }
        attrs.push_str("</saml:AttributeStatement>");
    }
    let irt = p
        .in_response_to
        .as_ref()
        .map_or(String::new(), |i| format!("InResponseTo=\"{i}\" "));
    format!(
        "<saml:Assertion xmlns:saml=\"{NS_SAML}\" ID=\"{id}\" IssueInstant=\"{ii}\" Version=\"2.0\">\
<saml:Issuer>{iss}</saml:Issuer>\
<saml:Subject><saml:NameID>{nid}</saml:NameID>\
<saml:SubjectConfirmation Method=\"urn:oasis:names:tc:SAML:2.0:cm:bearer\">\
<saml:SubjectConfirmationData {irt}NotOnOrAfter=\"{sc}\" Recipient=\"{rcp}\"></saml:SubjectConfirmationData>\
</saml:SubjectConfirmation></saml:Subject>\
<saml:Conditions NotBefore=\"{nb}\" NotOnOrAfter=\"{na}\"><saml:AudienceRestriction>\
<saml:Audience>{aud}</saml:Audience></saml:AudienceRestriction></saml:Conditions>{attrs}</saml:Assertion>",
        id = p.assertion_id,
        ii = p.issue_instant,
        iss = p.issuer,
        nid = p.name_id,
        sc = p.sc_not_on_or_after,
        rcp = p.recipient,
        nb = p.not_before,
        na = p.not_on_or_after,
        aud = p.audience,
    )
}

/// A `Signature` element for the element whose canonical text (signature removed) is `canon`.
pub fn signature_for(key: &IdpKey, p: &P, id: &str, canon: &str) -> String {
    let digest = B64.encode(Sha256::digest(canon.as_bytes()));
    let alg = p
        .sig_alg_override
        .clone()
        .unwrap_or_else(|| key.alg().into());
    let signed_info = format!(
        "<ds:SignedInfo xmlns:ds=\"{NS_DS}\">\
<ds:CanonicalizationMethod Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"></ds:CanonicalizationMethod>\
<ds:SignatureMethod Algorithm=\"{alg}\"></ds:SignatureMethod>\
<ds:Reference URI=\"#{id}\"><ds:Transforms>\
<ds:Transform Algorithm=\"http://www.w3.org/2000/09/xmldsig#enveloped-signature\"></ds:Transform>\
<ds:Transform Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"></ds:Transform></ds:Transforms>\
<ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"></ds:DigestMethod>\
<ds:DigestValue>{digest}</ds:DigestValue></ds:Reference></ds:SignedInfo>"
    );
    let sig = B64.encode(key.sign(signed_info.as_bytes()));
    // The SignedInfo is written in the context-free canonical form; inside the Signature
    // element the ds namespace is declared on the Signature, so SignedInfo drops its own
    // declaration on the wire but canonicalizes back to the text signed above.
    let wire_si = signed_info.replacen(&format!(" xmlns:ds=\"{NS_DS}\""), "", 1);
    format!(
        "<ds:Signature xmlns:ds=\"{NS_DS}\">{wire_si}<ds:SignatureValue>{sig}</ds:SignatureValue></ds:Signature>"
    )
}

/// Insert `sig` right after the first `</saml:Issuer>`.
pub fn insert_after_issuer(xml: &str, sig: &str) -> String {
    xml.replacen("</saml:Issuer>", &format!("</saml:Issuer>{sig}"), 1)
}

/// The full response document.
pub fn response(key: &IdpKey, p: &P) -> String {
    let a_canon = assertion_canon(p);
    let assertion = if p.signed == Signed::Assertion {
        insert_after_issuer(&a_canon, &signature_for(key, p, &p.assertion_id, &a_canon))
    } else {
        a_canon.clone()
    };
    let irt = p
        .in_response_to
        .as_ref()
        .map_or(String::new(), |i| format!(" InResponseTo=\"{i}\""));
    let head = format!(
        "<samlp:Response xmlns:samlp=\"{NS_SAMLP}\" Destination=\"{dest}\" ID=\"{rid}\"{irt} IssueInstant=\"{ii}\" Version=\"2.0\">\
<saml:Issuer xmlns:saml=\"{NS_SAML}\">{iss}</saml:Issuer>",
        dest = p.destination,
        rid = p.response_id,
        ii = p.issue_instant,
        iss = p.issuer,
    );
    let status = format!(
        "<samlp:Status><samlp:StatusCode Value=\"urn:oasis:names:tc:SAML:2.0:status:Success\"></samlp:StatusCode></samlp:Status>"
    );
    if p.signed == Signed::Response {
        // Canonical form of the unsigned response (all saml elements declare their own prefix).
        let canon = format!("{head}{status}{a_canon}</samlp:Response>");
        let sig = signature_for(key, p, &p.response_id, &canon);
        format!("{}{sig}{status}{a_canon}</samlp:Response>", head)
    } else {
        format!("{head}{status}{assertion}</samlp:Response>")
    }
}

pub fn b64(xml: &str) -> String {
    B64.encode(xml.as_bytes())
}
