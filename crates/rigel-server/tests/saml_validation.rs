//! SAML response validation against IdP-signed fixtures. Pure: no database, no network.
//! Every rejection path of the validator has a test; the happy paths prove the fixtures
//! are accepted, so a rejection is never an artifact of a broken fixture.

mod saml_fixture;

use chrono::Utc;
use rigel_server::identity::saml::{Expect, Validated, validate_response};
use rigel_server::identity::xmldsig::TrustedKey;
use saml_fixture::*;

fn check(xml: &str, key: &IdpKey) -> Result<Validated, String> {
    let keys = [TrustedKey::from_cert_text(&key.cert_pem).unwrap()];
    validate_response(
        xml,
        &Expect {
            idp_entity_id: IDP,
            sp_entity_id: SP,
            acs_url: ACS,
            keys: &keys,
            now: Utc::now(),
        },
    )
    .map_err(|e| e.0)
}

fn rejected(xml: &str, key: &IdpKey, why: &str) {
    match check(xml, key) {
        Ok(_) => panic!("accepted a response that must be rejected ({why})"),
        Err(e) => eprintln!("rejected ({why}): {e}"),
    }
}

#[test]
fn accepts_valid_assertions() {
    for key in [ec_key(), rsa_key()] {
        let mut p = P::new("alice@corp.test");
        p.attrs = vec![
            ("email".into(), vec!["alice@corp.test".into()]),
            ("groups".into(), vec!["eng".into(), "ops".into()]),
        ];
        let v = check(&response(&key, &p), &key).unwrap();
        assert_eq!(v.name_id, "alice@corp.test");
        assert_eq!(v.attrs["groups"], ["eng", "ops"]);
        assert_eq!(v.in_response_to, None);

        // Signature on the Response instead of the Assertion.
        p.signed = Signed::Response;
        p.in_response_to = Some("_req1".into());
        let v = check(&response(&key, &p), &key).unwrap();
        assert_eq!(v.in_response_to.as_deref(), Some("_req1"));
    }
}

#[test]
fn rejects_unsigned() {
    let key = ec_key();
    let mut p = P::new("alice@corp.test");
    p.signed = Signed::Nothing;
    rejected(&response(&key, &p), &key, "unsigned");
}

#[test]
fn rejects_wrong_key_and_tampering() {
    let key = ec_key();
    let other = ec_key();
    let p = P::new("alice@corp.test");
    rejected(&response(&other, &p), &key, "signed by a different key");
    // A key of another type cannot verify either.
    rejected(&response(&rsa_key(), &p), &key, "rsa signature vs ec key");

    let good = response(&key, &p);
    rejected(
        &good.replace("alice@corp.test", "root@corp.test"),
        &key,
        "NameID changed after signing",
    );
    rejected(
        &good.replace(&p.audience, "http://other.test/sp"),
        &key,
        "audience changed after signing",
    );
    // A forged signature value.
    let forged = good.replacen("<ds:SignatureValue>", "<ds:SignatureValue>AAAA", 1);
    rejected(&forged, &key, "garbled signature value");
    let mut p2 = P::new("alice@corp.test");
    p2.signed = Signed::Response;
    let resp = response(&key, &p2);
    rejected(
        &resp.replace("alice@corp.test", "root@corp.test"),
        &key,
        "assertion swapped inside a signed response",
    );
}

#[test]
fn rejects_weak_algorithms() {
    let key = ec_key();
    let mut p = P::new("alice@corp.test");
    p.sig_alg_override = Some("http://www.w3.org/2000/09/xmldsig#rsa-sha1".into());
    rejected(&response(&key, &p), &key, "sha1 signature method");
}

#[test]
fn rejects_wrong_audience_recipient_issuer_destination() {
    let key = ec_key();
    let mut p = P::new("alice@corp.test");
    p.audience = "http://other.test/sp".into();
    rejected(&response(&key, &p), &key, "wrong audience");

    let mut p = P::new("alice@corp.test");
    p.recipient = "http://evil.test/acs".into();
    rejected(&response(&key, &p), &key, "wrong recipient");

    let mut p = P::new("alice@corp.test");
    p.issuer = "https://evil-idp.test".into();
    rejected(&response(&key, &p), &key, "wrong issuer");

    let mut p = P::new("alice@corp.test");
    p.destination = "http://evil.test/acs".into();
    rejected(&response(&key, &p), &key, "wrong destination");
}

#[test]
fn rejects_expired_and_not_yet_valid() {
    let key = ec_key();
    let mut p = P::new("alice@corp.test");
    p.not_on_or_after = ts(-3600);
    p.sc_not_on_or_after = ts(-3600);
    rejected(&response(&key, &p), &key, "conditions expired");

    let mut p = P::new("alice@corp.test");
    p.sc_not_on_or_after = ts(-3600);
    rejected(&response(&key, &p), &key, "confirmation expired");

    let mut p = P::new("alice@corp.test");
    p.not_before = ts(3600);
    rejected(&response(&key, &p), &key, "not yet valid");

    let mut p = P::new("alice@corp.test");
    p.issue_instant = ts(3600);
    rejected(&response(&key, &p), &key, "issued in the future");

    // Inside the clock skew it is still accepted.
    let mut p = P::new("alice@corp.test");
    p.not_on_or_after = ts(-30);
    p.sc_not_on_or_after = ts(-30);
    assert!(check(&response(&key, &p), &key).is_ok());
}

#[test]
fn rejects_comment_injection_in_nameid() {
    let key = ec_key();
    let p = P::new("alice@corp.test");
    let good = response(&key, &p);
    // Exclusive c14n *without comments* drops the comment, so the digest still matches the
    // signed text; a parser that reads only the first text node would see another user.
    let attack = good.replace("alice@corp.test", "alice@corp.test<!---->.evil.test");
    assert!(attack.contains("<!---->"));
    rejected(&attack, &key, "comment inside NameID");
    let attack2 = good.replace(
        "<saml:NameID>alice@corp.test</saml:NameID>",
        "<saml:NameID>admin<!---->@corp.test</saml:NameID>",
    );
    rejected(&attack2, &key, "comment splitting NameID");
}

#[test]
fn rejects_dtd_and_entities() {
    let key = ec_key();
    let p = P::new("alice@corp.test");
    let good = response(&key, &p);
    let xxe = format!(
        "<!DOCTYPE r [<!ENTITY x SYSTEM \"file:///etc/passwd\">]>{}",
        good.replace("alice@corp.test", "&x;")
    );
    rejected(&xxe, &key, "external entity");
    let bomb = format!("<!DOCTYPE r [<!ENTITY a \"aaaa\"><!ENTITY b \"&a;&a;&a;&a;\">]>{good}");
    rejected(&bomb, &key, "entity expansion");
}

#[test]
fn rejects_signature_wrapping() {
    let key = ec_key();
    let legit = P::new("alice@corp.test");
    let signed = response(&key, &legit);

    // 1. An unsigned evil assertion in front of the signed one.
    let mut evil = P::new("root@corp.test");
    evil.signed = Signed::Nothing;
    let evil_a = assertion_canon(&evil);
    let wrapped = signed.replacen("<samlp:Status>", &format!("{evil_a}<samlp:Status>"), 1);
    rejected(&wrapped, &key, "two assertions (evil first)");

    // 2. The signed assertion hidden under Extensions, an evil one consumed in its place.
    let legit_a = {
        let start = signed.find("<saml:Assertion").unwrap();
        let end = signed.find("</saml:Assertion>").unwrap() + "</saml:Assertion>".len();
        signed[start..end].to_string()
    };
    let hidden = signed.replace(
        &legit_a,
        &format!("<samlp:Extensions>{legit_a}</samlp:Extensions>{evil_a}"),
    );
    rejected(&hidden, &key, "signed assertion moved into Extensions");

    // 3. The signature moved into the evil assertion, still pointing at the legit ID.
    let sig = {
        let s = legit_a.find("<ds:Signature").unwrap();
        let e = legit_a.find("</ds:Signature>").unwrap() + "</ds:Signature>".len();
        legit_a[s..e].to_string()
    };
    let evil_with_sig = insert_after_issuer(&evil_a, &sig);
    let unsigned_legit = legit_a.replace(&sig, "");
    let moved = signed.replace(
        &legit_a,
        &format!("{evil_with_sig}<samlp:Extensions>{unsigned_legit}</samlp:Extensions>"),
    );
    rejected(&moved, &key, "signature moved to a different assertion");

    // 4. Evil assertion reuses the signed assertion's ID.
    let mut evil_same_id = P::new("root@corp.test");
    evil_same_id.assertion_id = legit.assertion_id.clone();
    evil_same_id.signed = Signed::Nothing;
    let dup = signed.replacen(
        "<samlp:Status>",
        &format!("{}<samlp:Status>", assertion_canon(&evil_same_id)),
        1,
    );
    rejected(&dup, &key, "duplicate ID");

    // 5. A valid Signature of an unrelated element (a copy of the response header) placed
    //    next to an unsigned assertion must not make that assertion trusted.
    let mut only_resp = P::new("alice@corp.test");
    only_resp.signed = Signed::Nothing;
    let unsigned = response(&key, &only_resp);
    let fake_sig = signature_for(
        &key,
        &only_resp,
        &only_resp.response_id,
        "<samlp:Response>irrelevant</samlp:Response>",
    );
    let combined = unsigned.replacen("<samlp:Status>", &format!("{fake_sig}<samlp:Status>"), 1);
    rejected(&combined, &key, "signature not matching its parent");

    // 6. A signature inside the assertion that points at another element (the response).
    let retargeted = signed.replace(
        &format!("URI=\"#{}\"", legit.assertion_id),
        &format!("URI=\"#{}\"", legit.response_id),
    );
    let err = check(&retargeted, &key).unwrap_err();
    assert!(err.contains("does not cover its parent"), "{err}");
}

#[test]
fn rejects_encrypted_and_missing_pieces() {
    let key = ec_key();
    let p = P::new("alice@corp.test");
    let good = response(&key, &p);
    rejected(
        &good.replacen("<samlp:Status>", "<saml:EncryptedAssertion xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\"></saml:EncryptedAssertion><samlp:Status>", 1),
        &key,
        "encrypted assertion present",
    );
    rejected("not xml at all", &key, "garbage");
    rejected("<a/>", &key, "wrong root");
    let fail = good.replace(
        "urn:oasis:names:tc:SAML:2.0:status:Success",
        "urn:oasis:names:tc:SAML:2.0:status:Responder",
    );
    rejected(&fail, &key, "failure status");
}
